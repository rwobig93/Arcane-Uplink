//! Linux: walk from `/` with `openat(O_PATH | O_NOFOLLOW)` one component at
//! a time, refusing symlinks; the final component is never followed.

use std::os::fd::OwnedFd;

use rustix::fs::{openat, statat, AtFlags, FileType, Mode, OFlags};
use rustix::io::Errno;

use super::{EntryKind, LocalPath, PathError};

/// A verified target: an `O_PATH` descriptor of its parent folder plus its
/// name, so later operations work relative to a folder that was reached
/// without following any link.
pub struct SafeRoot {
    pub(crate) parent: OwnedFd,
    pub(crate) name: Vec<u8>,
    /// `(st_dev, st_ino)` of the target when it was verified.
    pub(crate) id: (u64, u64),
    path: LocalPath,
    kind: EntryKind,
}

impl SafeRoot {
    pub fn open(path: &LocalPath) -> Result<Self, PathError> {
        let segments = path.segments();
        let Some((last, ancestors)) = segments.split_last() else {
            return Err(PathError::Root);
        };
        let walk = OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mut parent = rustix::fs::open("/", walk, Mode::empty()).map_err(open_error)?;
        let mut reached = String::new();
        for segment in ancestors {
            reached.push('/');
            reached.push_str(segment);
            parent = match openat(&parent, segment.as_str(), walk, Mode::empty()) {
                Ok(fd) => fd,
                Err(Errno::NOTDIR) | Err(Errno::LOOP) => {
                    let is_link = statat(&parent, segment.as_str(), AtFlags::SYMLINK_NOFOLLOW)
                        .is_ok_and(|stat| {
                            FileType::from_raw_mode(stat.st_mode) == FileType::Symlink
                        });
                    return Err(if is_link {
                        PathError::LinkInPath { at: reached }
                    } else {
                        PathError::NotADirectory { at: reached }
                    });
                }
                Err(error) => return Err(open_error(error)),
            };
        }
        let stat = statat(&parent, last.as_str(), AtFlags::SYMLINK_NOFOLLOW).map_err(open_error)?;
        let kind = match FileType::from_raw_mode(stat.st_mode) {
            FileType::Symlink => EntryKind::Link,
            FileType::Directory => EntryKind::Directory,
            _ => EntryKind::File,
        };
        Ok(Self {
            parent,
            name: last.as_bytes().to_vec(),
            id: (stat.st_dev, stat.st_ino),
            path: path.clone(),
            kind,
        })
    }

    pub fn path(&self) -> &LocalPath {
        &self.path
    }

    pub fn kind(&self) -> EntryKind {
        self.kind
    }
}

fn open_error(error: Errno) -> PathError {
    match error {
        Errno::NOENT => PathError::NotFound,
        Errno::ACCESS | Errno::PERM => PathError::AccessDenied,
        other => PathError::Os {
            code: i64::from(other.raw_os_error()),
        },
    }
}
