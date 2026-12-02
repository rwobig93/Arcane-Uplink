//! Collapses the many file-system notifications one edit produces into a
//! single change per path.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use uplink_proto::host_changes::{FileChangeKind, HostChange};
use uplink_proto::query::UnixMs;

use crate::host_changes::common::watch_list::native_case_insensitive;

/// How long one path's changes are gathered into one event.
pub const FILE_DEBOUNCE: Duration = Duration::from_secs(60);

#[derive(Debug)]
struct Held {
    path: String,
    change: FileChangeKind,
    first_ms: UnixMs,
}

/// Holds the changes to a path for `window` from the first one, then yields
/// one change for it. Time is passed in, never read.
#[derive(Debug)]
pub struct PathDebouncer {
    window_ms: UnixMs,
    pending: BTreeMap<String, Held>,
}

impl PathDebouncer {
    pub fn new(window: Duration) -> Self {
        Self {
            window_ms: UnixMs::try_from(window.as_millis()).unwrap_or(UnixMs::MAX),
            pending: BTreeMap::new(),
        }
    }

    pub fn push(&mut self, path: &Path, change: FileChangeKind, now_ms: UnixMs) {
        let text = path.to_string_lossy().into_owned();
        let key = if native_case_insensitive() {
            text.to_lowercase()
        } else {
            text.clone()
        };
        match self.pending.get_mut(&key) {
            Some(held) => {
                // Writing to a file that was created in the window is still
                // a creation.
                if !(held.change == FileChangeKind::Created && change == FileChangeKind::Modified) {
                    held.change = change;
                }
            }
            None => {
                self.pending.insert(
                    key,
                    Held {
                        path: text,
                        change,
                        first_ms: now_ms,
                    },
                );
            }
        }
    }

    /// The changes whose window has passed, oldest first.
    pub fn drain_ready(&mut self, now_ms: UnixMs) -> Vec<HostChange> {
        let ready: Vec<String> = self
            .pending
            .iter()
            .filter(|(_, held)| now_ms.saturating_sub(held.first_ms) >= self.window_ms)
            .map(|(key, _)| key.clone())
            .collect();
        let mut held: Vec<Held> = ready
            .into_iter()
            .filter_map(|key| self.pending.remove(&key))
            .collect();
        held.sort_by_key(|held| held.first_ms);
        held.into_iter()
            .map(|held| HostChange::FileChanged {
                path: held.path,
                change: held.change,
                ts_unix_ms: held.first_ms,
            })
            .collect()
    }

    /// Milliseconds until the next held change is ready, `None` if nothing
    /// is held.
    pub fn next_ready_in(&self, now_ms: UnixMs) -> Option<UnixMs> {
        self.pending
            .values()
            .map(|held| (held.first_ms + self.window_ms - now_ms).max(0))
            .min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn debouncer() -> PathDebouncer {
        PathDebouncer::new(Duration::from_secs(60))
    }

    #[test]
    fn a_burst_on_one_path_yields_one_change_after_the_window() {
        let mut debounce = debouncer();
        for step in 0..20 {
            debounce.push(
                Path::new("/etc/hosts"),
                FileChangeKind::Modified,
                step * 100,
            );
        }
        assert!(debounce.drain_ready(59_999).is_empty());
        assert_eq!(debounce.next_ready_in(10_000), Some(50_000));
        assert_eq!(
            debounce.drain_ready(60_000),
            vec![HostChange::FileChanged {
                path: "/etc/hosts".into(),
                change: FileChangeKind::Modified,
                ts_unix_ms: 0,
            }]
        );
        assert_eq!(debounce.next_ready_in(60_000), None);
    }

    #[test]
    fn the_latest_kind_wins_except_that_a_created_file_stays_created() {
        let mut debounce = debouncer();
        debounce.push(Path::new("/a"), FileChangeKind::Created, 0);
        debounce.push(Path::new("/a"), FileChangeKind::Modified, 1);
        debounce.push(Path::new("/b"), FileChangeKind::Modified, 0);
        debounce.push(Path::new("/b"), FileChangeKind::Removed, 1);
        let kinds: Vec<_> = debounce
            .drain_ready(60_000)
            .into_iter()
            .map(|change| match change {
                HostChange::FileChanged { path, change, .. } => (path, change),
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                ("/a".to_owned(), FileChangeKind::Created),
                ("/b".to_owned(), FileChangeKind::Removed)
            ]
        );
    }

    #[test]
    fn a_path_reports_again_in_its_next_window() {
        let mut debounce = debouncer();
        debounce.push(Path::new("/a"), FileChangeKind::Modified, 0);
        assert_eq!(debounce.drain_ready(60_000).len(), 1);
        debounce.push(Path::new("/a"), FileChangeKind::Modified, 70_000);
        assert!(debounce.drain_ready(100_000).is_empty());
        assert_eq!(debounce.drain_ready(130_000).len(), 1);
    }
}
