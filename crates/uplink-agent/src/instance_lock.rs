//! Advisory single-instance lock files: one for the Linux service, one per
//! data folder on every OS.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::time::Instant;

/// How often a held lock is tried again while waiting for it.
const RETRY_EVERY: Duration = Duration::from_millis(100);

/// Held until dropped. The lock belongs to the open file, not to the file's
/// existence, so the file stays behind and the OS frees the lock of a process
/// that crashed.
#[derive(Debug)]
pub struct InstanceLock {
    _file: File,
}

#[derive(Debug)]
pub enum LockError {
    /// Another process, or another runtime of this one, holds the lock.
    Held(PathBuf),
    Io(PathBuf, std::io::Error),
}

impl std::fmt::Display for LockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Held(path) => write!(
                f,
                "another uplink-agent instance already holds {}",
                path.display()
            ),
            Self::Io(path, err) => write!(f, "cannot lock {}: {err}", path.display()),
        }
    }
}

impl std::error::Error for LockError {}

impl InstanceLock {
    pub fn acquire(path: &Path) -> Result<Self, LockError> {
        let mut options = OpenOptions::new();
        options.create(true).truncate(false).write(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = options
            .open(path)
            .map_err(|err| LockError::Io(path.to_path_buf(), err))?;
        match file.try_lock() {
            Ok(()) => Ok(Self { _file: file }),
            Err(TryLockError::WouldBlock) => Err(LockError::Held(path.to_path_buf())),
            Err(TryLockError::Error(err)) => Err(LockError::Io(path.to_path_buf(), err)),
        }
    }

    /// [`Self::acquire`], trying a held lock again until `wait` has passed.
    pub async fn acquire_within(path: &Path, wait: Duration) -> Result<Self, LockError> {
        let deadline = Instant::now() + wait;
        loop {
            match Self::acquire(path) {
                Err(LockError::Held(_)) if Instant::now() < deadline => {
                    tokio::time::sleep(RETRY_EVERY).await;
                }
                result => return result,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    use super::*;

    #[test]
    fn second_acquire_is_refused_until_first_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.lock");
        let first = InstanceLock::acquire(&path).unwrap();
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

    #[tokio::test]
    async fn a_lock_released_during_the_wait_is_taken() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.lock");
        let ending = InstanceLock::acquire(&path).unwrap();
        let release = tokio::spawn(async move {
            tokio::time::sleep(RETRY_EVERY * 2).await;
            drop(ending);
        });
        InstanceLock::acquire_within(&path, Duration::from_secs(30))
            .await
            .unwrap();
        release.await.unwrap();
    }

    #[tokio::test]
    async fn the_wait_for_a_held_lock_ends() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.lock");
        let _running = InstanceLock::acquire(&path).unwrap();
        let err = InstanceLock::acquire_within(&path, RETRY_EVERY)
            .await
            .unwrap_err();
        assert!(matches!(err, LockError::Held(_)));
    }

    const HOLDER_PATH: &str = "UPLINK_TEST_LOCK_HOLDER_PATH";
    const HOLDER_READY: &str = "lock held";

    /// The other process of the test below; does nothing in a normal run.
    #[test]
    fn holds_a_lock_until_killed() {
        let Some(path) = std::env::var_os(HOLDER_PATH) else {
            return;
        };
        let _lock = InstanceLock::acquire(Path::new(&path)).unwrap();
        println!("\n{HOLDER_READY}");
        std::thread::sleep(Duration::from_secs(60));
    }

    #[tokio::test]
    async fn a_killed_process_leaves_the_file_but_no_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.lock");
        let mut holder = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "instance_lock::tests::holds_a_lock_until_killed"])
            .arg("--nocapture")
            .env(HOLDER_PATH, &path)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let held = BufReader::new(holder.stdout.take().unwrap())
            .lines()
            .map_while(Result::ok)
            .any(|line| line == HOLDER_READY);
        let while_running = InstanceLock::acquire(&path);
        holder.kill().unwrap();
        holder.wait().unwrap();

        assert!(held);
        assert!(matches!(while_running, Err(LockError::Held(_))));
        assert!(path.exists());
        InstanceLock::acquire_within(&path, Duration::from_secs(5))
            .await
            .unwrap();
    }
}
