//! Linux (and other Unix) directory enumeration for the walker:
//! `read_dir` plus `fstatat` without following links.

use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use super::model::FileFlags;
use super::walker::{DirEnumerator, ListError, RawEntry, RawKind, RawListing, RootFacts};

/// Entries between cancel checks.
const CANCEL_STRIDE: usize = 256;

pub struct LinuxEnumerator {
    mount_points: Vec<PathBuf>,
    elevated: bool,
}

impl LinuxEnumerator {
    /// Reads the mount table once so the walker never crosses into another
    /// mount, even one the caller did not list.
    pub fn new() -> Self {
        let mount_points = std::fs::read_to_string("/proc/self/mountinfo")
            .map(|text| {
                crate::volumes::MountEntry::parse_all(&text)
                    .into_iter()
                    .map(|entry| PathBuf::from(entry.mount_point))
                    .collect()
            })
            .unwrap_or_default();
        Self {
            mount_points,
            elevated: rustix::process::geteuid().is_root(),
        }
    }
}

impl Default for LinuxEnumerator {
    fn default() -> Self {
        Self::new()
    }
}

fn list_error(error: &std::io::Error) -> ListError {
    match error.kind() {
        std::io::ErrorKind::PermissionDenied => ListError::Denied,
        std::io::ErrorKind::NotFound => ListError::NotFound,
        _ => ListError::Other(error.to_string()),
    }
}

impl DirEnumerator for LinuxEnumerator {
    fn open_root(&self, root: &Path) -> Result<RootFacts, ListError> {
        let metadata = std::fs::symlink_metadata(root).map_err(|e| list_error(&e))?;
        if !metadata.is_dir() {
            return Err(ListError::Other("not a folder".into()));
        }
        Ok(RootFacts {
            device: Some(metadata.dev()),
            dedupe_ids: true,
        })
    }

    fn list(&self, dir: &Path, cancel: &AtomicBool, out: &mut RawListing) -> Result<(), ListError> {
        let reader = std::fs::read_dir(dir).map_err(|e| list_error(&e))?;
        // A single entry that cannot be read does not stop the listing; the
        // first such error marks the folder partial.
        let mut first_error = None;
        for (index, item) in reader.enumerate() {
            if index % CANCEL_STRIDE == 0 && cancel.load(Ordering::Relaxed) {
                return Err(ListError::Cancelled);
            }
            let item = match item {
                Ok(item) => item,
                Err(error) => return Err(list_error(&error)),
            };
            let name = item.file_name();
            let file_type = match item.file_type() {
                Ok(kind) => kind,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    first_error.get_or_insert_with(|| list_error(&error));
                    continue;
                }
            };
            if file_type.is_symlink() {
                out.push(
                    name.as_bytes(),
                    RawEntry::file(0, 0).with_kind(RawKind::FileLink),
                );
                continue;
            }
            let metadata = match item.metadata() {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    first_error.get_or_insert_with(|| list_error(&error));
                    continue;
                }
            };
            let mut entry = if metadata.is_dir() {
                RawEntry::dir()
            } else {
                let alloc = metadata.blocks().saturating_mul(512);
                let mut entry = RawEntry::file(alloc, metadata.len());
                if alloc < metadata.len() {
                    entry.flags.insert(FileFlags::SPARSE);
                }
                if name.as_bytes().first() == Some(&b'.') {
                    entry.flags.insert(FileFlags::HIDDEN);
                }
                if metadata.nlink() > 1 {
                    entry.identity =
                        Some((u128::from(metadata.dev()) << 64) | u128::from(metadata.ino()));
                }
                entry
            };
            entry.device = Some(metadata.dev());
            out.push(name.as_bytes(), entry);
        }
        first_error.map_or(Ok(()), Err)
    }

    fn default_mount_points(&self) -> Vec<PathBuf> {
        self.mount_points.clone()
    }

    fn elevated(&self) -> bool {
        self.elevated
    }

    fn suggested_threads(&self, root: &Path) -> usize {
        let parallel = std::thread::available_parallelism().map_or(4, |n| n.get());
        match rotational(root) {
            Some(true) => 2,
            Some(false) => parallel.min(8),
            None => 4,
        }
    }
}

/// `/sys/dev/block/<maj:min>/queue/rotational`, walking up from a
/// partition to its disk.
fn rotational(root: &Path) -> Option<bool> {
    let metadata = std::fs::metadata(root).ok()?;
    let dev = metadata.dev();
    let (major, minor) = (rustix::fs::major(dev), rustix::fs::minor(dev));
    let mut dir = std::fs::canonicalize(format!("/sys/dev/block/{major}:{minor}")).ok()?;
    for _ in 0..4 {
        if let Ok(text) = std::fs::read_to_string(dir.join("queue/rotational")) {
            return Some(text.trim() == "1");
        }
        if !dir.pop() {
            break;
        }
    }
    None
}

/// Idle I/O class and nice 10 for the calling thread.
pub(crate) fn lower_thread_priority() {
    #[cfg(target_os = "linux")]
    {
        const IOPRIO_WHO_PROCESS: libc::c_int = 1;
        const IOPRIO_CLASS_IDLE: libc::c_int = 3;
        const IOPRIO_CLASS_SHIFT: libc::c_int = 13;
        // SAFETY: plain syscalls on the calling thread's id.
        unsafe {
            let tid = libc::syscall(libc::SYS_gettid) as libc::c_int;
            libc::syscall(
                libc::SYS_ioprio_set,
                IOPRIO_WHO_PROCESS,
                tid,
                IOPRIO_CLASS_IDLE << IOPRIO_CLASS_SHIFT,
            );
            libc::setpriority(libc::PRIO_PROCESS, tid as libc::id_t, 10);
        }
    }
}

/// Whether this process runs as root.
pub(crate) fn is_elevated() -> bool {
    rustix::process::geteuid().is_root()
}
