//! Thin `notify` (inotify) wrapper: watches a set of paths and fires a
//! [`tokio::sync::Notify`] on any filesystem event, so a `PackageSource` can
//! re-read from its persisted cursor instead of polling. Watching the parent
//! directory (rather than the exact file) survives log rotation, which
//! replaces the underlying inode.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::Notify;

use crate::error::SourceError;

/// Owns a live inotify watch; dropping it stops watching.
pub struct FileWatcher {
    _watcher: RecommendedWatcher,
}

impl FileWatcher {
    /// Watches every existing path in `paths` (directories non-recursively,
    /// individual files by watching their parent directory) and calls
    /// `signal.notify_one()` on any event.
    pub fn watch(paths: &[PathBuf], signal: Arc<Notify>) -> Result<Self, SourceError> {
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            if res.is_ok() {
                signal.notify_one();
            }
        })
        .map_err(|err| SourceError::Unavailable(format!("inotify watcher: {err}")))?;

        let mut watched_any = false;
        for path in paths {
            let watch_target: &Path = if path.is_dir() {
                path.as_path()
            } else {
                path.parent().unwrap_or(Path::new("/"))
            };
            if watch_target.exists()
                && watcher
                    .watch(watch_target, RecursiveMode::NonRecursive)
                    .is_ok()
            {
                watched_any = true;
            }
        }
        if !watched_any {
            return Err(SourceError::Unavailable(
                "none of the watched paths exist".into(),
            ));
        }
        Ok(Self { _watcher: watcher })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn firing_a_watched_directory_notifies() {
        let dir = tempdir();
        let signal = Arc::new(Notify::new());
        let _watcher =
            FileWatcher::watch(std::slice::from_ref(&dir), signal.clone()).expect("watch");

        // Give the watcher a moment to arm, then touch a file inside it.
        tokio::time::sleep(Duration::from_millis(50)).await;
        std::fs::write(dir.join("dpkg.log"), b"line\n").unwrap();

        tokio::time::timeout(Duration::from_secs(5), signal.notified())
            .await
            .expect("expected a notification after writing to the watched directory");

        std::fs::remove_dir_all(&dir).ok();
    }

    fn tempdir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "uplink-installs-linux-watch-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
