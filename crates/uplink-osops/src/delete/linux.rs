//! Linux delete backend: `openat(O_NOFOLLOW)` relative to the parent
//! descriptor, `unlinkat` for removal, and no descent into another mount.

use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

use rustix::fs::{
    fstat, openat, statat, statx, unlinkat, AtFlags, Dir, FileType, Mode, OFlags, Stat, StatxFlags,
};
use rustix::io::Errno;

use super::{Backend, DirRemoveError, MountKey, OpFailure, Opened};
use crate::error::ErrorCode;
use crate::path::SafeRoot;

pub(crate) struct LinuxDir {
    fd: OwnedFd,
    /// The folder's name in its parent, for `unlinkat(AT_REMOVEDIR)`.
    name: Vec<u8>,
}

pub(crate) struct LinuxBackend<'r> {
    root: &'r SafeRoot,
    root_mount: Option<MountKey>,
}

impl<'r> LinuxBackend<'r> {
    pub(crate) fn new(root: &'r SafeRoot) -> Self {
        Self {
            root,
            root_mount: None,
        }
    }

    fn parent_fd<'a>(&'a self, parent: Option<&'a LinuxDir>) -> BorrowedFd<'a> {
        match parent {
            Some(dir) => dir.fd.as_fd(),
            None => self.root.parent.as_fd(),
        }
    }

    fn open_at(
        &mut self,
        parent: BorrowedFd<'_>,
        name: &[u8],
        expected: Option<(u64, u64)>,
    ) -> Result<Opened<LinuxDir, Vec<u8>>, OpFailure> {
        let stat = match statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => stat,
            Err(Errno::NOENT) => return Ok(Opened::Gone),
            Err(error) => return Err(failure(error)),
        };
        if expected.is_some_and(|id| id != (stat.st_dev, stat.st_ino)) {
            return Err(OpFailure::of(ErrorCode::TargetChanged));
        }
        if FileType::from_raw_mode(stat.st_mode) != FileType::Directory {
            return Ok(Opened::Leaf(name.to_vec(), allocated(&stat)));
        }
        let fd = match openat(
            parent,
            name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(Errno::NOENT) => return Ok(Opened::Gone),
            // Replaced by a link or a file after the stat.
            Err(Errno::NOTDIR | Errno::LOOP) => {
                return Err(OpFailure::of(ErrorCode::TargetChanged))
            }
            Err(error) => return Err(failure(error)),
        };
        let opened = fstat(&fd).map_err(failure)?;
        if (opened.st_dev, opened.st_ino) != (stat.st_dev, stat.st_ino) {
            return Err(OpFailure::of(ErrorCode::TargetChanged));
        }
        let mount = mount_key(&fd, &opened);
        match self.root_mount {
            None => self.root_mount = Some(mount),
            Some(root) if root.crosses_into(mount) => {
                return Err(OpFailure::new(
                    ErrorCode::Unsupported,
                    "This folder is where another drive or file system is mounted, so its contents were not deleted.",
                ));
            }
            Some(_) => {}
        }
        Ok(Opened::Dir(LinuxDir {
            fd,
            name: name.to_vec(),
        }))
    }
}

fn allocated(stat: &Stat) -> u64 {
    u64::try_from(stat.st_blocks).unwrap_or(0) * 512
}

fn mount_key(fd: &OwnedFd, stat: &Stat) -> MountKey {
    let mount_id = statx(fd, "", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID)
        .ok()
        .filter(|statx| statx.stx_mask & StatxFlags::MNT_ID.bits() != 0)
        .map(|statx| statx.stx_mnt_id);
    MountKey {
        dev: stat.st_dev,
        mount_id,
    }
}

fn failure(error: Errno) -> OpFailure {
    match error {
        Errno::NOENT => OpFailure::of(ErrorCode::NotFound),
        Errno::ACCESS | Errno::PERM => OpFailure::of(ErrorCode::AccessDenied),
        Errno::BUSY => OpFailure::of(ErrorCode::InUse),
        Errno::ROFS => OpFailure::new(
            ErrorCode::AccessDenied,
            "This item is on a read-only file system.",
        ),
        _ => OpFailure::of(ErrorCode::Internal),
    }
}

impl Backend for LinuxBackend<'_> {
    type Dir = LinuxDir;
    type Leaf = Vec<u8>;
    type Name = Vec<u8>;

    fn open_root(&mut self) -> Result<Opened<LinuxDir, Vec<u8>>, OpFailure> {
        let root = self.root;
        self.open_at(root.parent.as_fd(), &root.name, Some(root.id))
    }

    fn list(&mut self, dir: &LinuxDir) -> Result<Vec<Vec<u8>>, OpFailure> {
        let entries = Dir::read_from(&dir.fd).map_err(failure)?;
        let mut names = Vec::new();
        for entry in entries {
            let entry = entry.map_err(failure)?;
            let name = entry.file_name().to_bytes();
            if name != b"." && name != b".." {
                names.push(name.to_vec());
            }
        }
        Ok(names)
    }

    fn open_child(
        &mut self,
        dir: &LinuxDir,
        name: &Vec<u8>,
    ) -> Result<Opened<LinuxDir, Vec<u8>>, OpFailure> {
        self.open_at(dir.fd.as_fd(), name, None)
    }

    fn remove_leaf(&mut self, parent: Option<&LinuxDir>, leaf: &Vec<u8>) -> Result<(), OpFailure> {
        unlinkat(self.parent_fd(parent), leaf.as_slice(), AtFlags::empty()).map_err(failure)
    }

    fn remove_dir(
        &mut self,
        parent: Option<&LinuxDir>,
        dir: &LinuxDir,
    ) -> Result<(), DirRemoveError> {
        unlinkat(
            self.parent_fd(parent),
            dir.name.as_slice(),
            AtFlags::REMOVEDIR,
        )
        .map_err(|error| match error {
            Errno::NOTEMPTY | Errno::EXIST => DirRemoveError::NotEmpty,
            other => DirRemoveError::Failed(failure(other)),
        })
    }

    fn child_path(&self, dir_path: &str, name: &Vec<u8>) -> String {
        format!(
            "{}/{}",
            dir_path.trim_end_matches('/'),
            String::from_utf8_lossy(name)
        )
    }
}
