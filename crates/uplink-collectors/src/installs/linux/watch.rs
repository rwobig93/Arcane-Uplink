//! Thin `notify` (inotify) wrapper: watches a set of paths and fires a
//! [`tokio::sync::Notify`] when one of them changes, so a `PackageSource` can
//! re-read from its persisted cursor instead of polling. Watching the parent
//! directory (rather than the exact file) survives log rotation, which
//! replaces the underlying inode. Reads (`Access`) never notify, otherwise a
//! reconcile that opens the log would wake itself again.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::Notify;

use crate::error::SourceError;

/// Decides which events of a watched directory concern the watched paths.
#[derive(Debug, Default)]
struct EventFilter {
    /// Watched directories; every change below them counts.
    dirs: Vec<PathBuf>,
    /// Watched file names; rotated copies (`dpkg.log.1`, `dpkg.log-2024`)
    /// share the name as a prefix.
    file_names: Vec<OsString>,
}

impl EventFilter {
    fn new(paths: &[PathBuf]) -> Self {
        let mut filter = Self::default();
        for path in paths {
            match path.file_name() {
                Some(name) if !path.is_dir() => filter.file_names.push(name.to_owned()),
                _ => filter.dirs.push(path.clone()),
            }
        }
        filter
    }

    fn accepts(&self, event: &Event) -> bool {
        if matches!(
            event.kind,
            EventKind::Access(_) | EventKind::Any | EventKind::Other
        ) {
            return false;
        }
        event.paths.iter().any(|path| {
            self.dirs.iter().any(|dir| path.starts_with(dir))
                || path.file_name().is_some_and(|name| {
                    self.file_names.iter().any(|watched| {
                        name.as_encoded_bytes()
                            .starts_with(watched.as_encoded_bytes())
                    })
                })
        })
    }
}

/// Owns a live inotify watch; dropping it stops watching.
pub struct FileWatcher {
    _watcher: RecommendedWatcher,
}

impl FileWatcher {
    /// Watches every existing path in `paths` (directories non-recursively,
    /// individual files by watching their parent directory) and calls
    /// `signal.notify_one()` when a watched path is created, modified or
    /// removed.
    pub fn watch(paths: &[PathBuf], signal: Arc<Notify>) -> Result<Self, SourceError> {
        let filter = EventFilter::new(paths);
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            if res.is_ok_and(|event| filter.accepts(&event)) {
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

    #[tokio::test]
    async fn opening_a_file_in_a_watched_directory_does_not_notify() {
        let dir = tempdir_named("open");
        let file = dir.join("dpkg.log");
        std::fs::write(&file, b"line\n").unwrap();
        let signal = Arc::new(Notify::new());
        let _watcher =
            FileWatcher::watch(std::slice::from_ref(&dir), signal.clone()).expect("watch");
        tokio::time::sleep(Duration::from_millis(50)).await;

        let _ = std::fs::read(&file).unwrap();

        let notified = tokio::time::timeout(Duration::from_millis(400), signal.notified()).await;
        assert!(notified.is_err(), "a read must not wake the watcher");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn filter_drops_access_and_unspecific_events() {
        let dir = PathBuf::from("/var/log");
        let filter = EventFilter::new(&[dir.join("dpkg.log")]);
        let event = |kind| Event::new(kind).add_path(dir.join("dpkg.log"));
        let open = EventKind::Access(notify::event::AccessKind::Open(
            notify::event::AccessMode::Any,
        ));
        assert!(!filter.accepts(&event(open)));
        assert!(!filter.accepts(&event(EventKind::Any)));
        assert!(!filter.accepts(&event(EventKind::Other)));
        assert!(filter.accepts(&event(EventKind::Create(notify::event::CreateKind::File))));
    }

    #[test]
    fn filter_matches_the_watched_file_and_its_rotations_only() {
        let dir = PathBuf::from("/var/log");
        let filter = EventFilter::new(&[dir.join("dpkg.log")]);
        let modify = |name: &str| {
            Event::new(EventKind::Modify(notify::event::ModifyKind::Data(
                notify::event::DataChange::Any,
            )))
            .add_path(dir.join(name))
        };
        assert!(filter.accepts(&modify("dpkg.log")));
        assert!(filter.accepts(&modify("dpkg.log.1")));
        assert!(!filter.accepts(&modify("syslog")));
        assert!(!filter.accepts(&modify("auth.log")));
    }

    fn tempdir() -> PathBuf {
        tempdir_named("watch")
    }

    fn tempdir_named(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "uplink-installs-linux-{label}-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
