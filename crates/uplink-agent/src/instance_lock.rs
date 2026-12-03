//! Advisory single-instance lock for the Linux service agent.

use std::fs::{File, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg};

pub const SERVICE_LOCK_PATH: &str = "/run/arcane-uplink/agent.lock";

/// Held for the life of the process; the kernel releases it on exit.
#[derive(Debug)]
pub struct InstanceLock {
    _lock: Flock<File>,
    path: PathBuf,
}

#[derive(Debug)]
pub enum LockError {
    /// Another process holds the lock.
    Held(PathBuf),
    Io(PathBuf, std::io::Error),
}

impl std::fmt::Display for LockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Held(path) => write!(
                f,
                "another uplink-agent service instance already holds {}",
                path.display()
            ),
            Self::Io(path, err) => write!(f, "cannot lock {}: {err}", path.display()),
        }
    }
}

impl std::error::Error for LockError {}

impl InstanceLock {
    pub fn acquire(path: &Path) -> Result<Self, LockError> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(path)
            .map_err(|err| LockError::Io(path.to_path_buf(), err))?;
        match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
            Ok(lock) => Ok(Self {
                _lock: lock,
                path: path.to_path_buf(),
            }),
            Err((_, Errno::EWOULDBLOCK)) => Err(LockError::Held(path.to_path_buf())),
            Err((_, errno)) => Err(LockError::Io(path.to_path_buf(), errno.into())),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_acquire_is_refused_until_first_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.lock");
        let first = InstanceLock::acquire(&path).unwrap();
        assert_eq!(first.path(), path);
        let err = InstanceLock::acquire(&path).unwrap_err();
        assert!(matches!(err, LockError::Held(_)));
        assert!(err.to_string().contains("already holds"));
        drop(first);
        InstanceLock::acquire(&path).unwrap();
    }

    #[test]
    fn missing_directory_is_an_io_error() {
        let dir = tempfile::tempdir().unwrap();
        let err = InstanceLock::acquire(&dir.path().join("absent/agent.lock")).unwrap_err();
        assert!(matches!(err, LockError::Io(..)));
    }
}
