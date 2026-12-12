//! [`PackageSource`]: one implementation per install backend.

use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::Notify;
use uplink_proto::installs::{InstallEvent, PackageRecord, PackageSourceKind, SourceStatus};

use crate::error::SourceError;

/// How a source discovers changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeStrategy {
    /// Only full inventories are available; changes come from diffing
    /// successive snapshots with [`super::InventoryDiff`] (registry, MSIX
    /// enumeration, snap/flatpak lists, rpm-ostree deployments).
    Snapshot,
    /// An append-only journal with exact timestamps is readable from a
    /// persisted cursor (dpkg/pacman/zypper logs, dnf history db, event log).
    Journal,
}

/// Events read from a journal plus the cursor to resume from next time.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct JournalBatch {
    pub events: Vec<InstallEvent>,
    /// Opaque, source-defined (byte offset, transaction id, record id).
    /// `None` leaves the persisted cursor unchanged.
    pub cursor: Option<String>,
}

/// One install backend. Implementations must be cheap to construct; all I/O
/// happens in the async methods (or `spawn_blocking` inside them).
#[async_trait]
pub trait PackageSource: Send + Sync {
    fn kind(&self) -> PackageSourceKind;

    /// Probes the running system. Sources reporting
    /// `SourceAvailability::Unavailable` are not registered.
    fn detect(&self) -> SourceStatus;

    /// Whether a `SourceAvailability::Degraded` status from [`Self::detect`]
    /// is a permanent limitation of this host or build (an unsupported
    /// format, a feature compiled out, a component this OS edition lacks)
    /// rather than a fault. Only called after `detect` reported `Degraded`.
    /// Collectors report such a source as `CollectorHealth::Unsupported`.
    fn degraded_by_design(&self) -> bool {
        false
    }

    fn strategy(&self) -> ChangeStrategy;

    /// Full current inventory for this source.
    async fn inventory(&self) -> Result<Vec<PackageRecord>, SourceError>;

    /// Reads journal entries after `cursor` (`None` = from the beginning,
    /// including rotated files). Only [`ChangeStrategy::Journal`] sources
    /// override this.
    async fn read_journal(&self, _cursor: Option<&str>) -> Result<JournalBatch, SourceError> {
        Err(SourceError::Unsupported)
    }

    /// Notified when the source has changed (registry watcher, inotify,
    /// D-Bus signal). `None` means the caller must poll. Watchers that are
    /// one-shot (e.g. `RegNotifyChangeKeyValue`) must re-arm before calling
    /// `notify_one`.
    fn change_signal(&self) -> Option<Arc<Notify>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_proto::installs::{PackageKey, SourceAvailability};

    struct Fixed;

    #[async_trait]
    impl PackageSource for Fixed {
        fn kind(&self) -> PackageSourceKind {
            PackageSourceKind::Pacman
        }
        fn detect(&self) -> SourceStatus {
            SourceStatus {
                source: self.kind(),
                availability: SourceAvailability::Available,
                live_changes: false,
            }
        }
        fn strategy(&self) -> ChangeStrategy {
            ChangeStrategy::Snapshot
        }
        async fn inventory(&self) -> Result<Vec<PackageRecord>, SourceError> {
            let kind = self.kind();
            Ok(vec![PackageRecord::new(
                PackageKey::source_name(&kind, "git"),
                "git",
                kind,
            )])
        }
    }

    #[tokio::test]
    async fn defaults_are_poll_and_unsupported_journal() {
        let source: Box<dyn PackageSource> = Box::new(Fixed);
        assert_eq!(source.inventory().await.unwrap().len(), 1);
        assert_eq!(
            source.read_journal(None).await,
            Err(SourceError::Unsupported)
        );
        assert!(source.change_signal().is_none());
        assert!(!source.degraded_by_design());
    }
}
