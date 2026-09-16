//! PackageKit backend: **trigger-only**, never inventory truth (PackageKit
//! is in maintenance mode and increasingly bypassed by desktop software
//! centers - e.g. GNOME Software talks to dnf5daemon directly). Watches
//! `org.freedesktop.PackageKit`'s `TransactionListChanged` signal over
//! D-Bus via `zbus` and uses it only to wake the engine so it re-reads the
//! real backends above (dpkg/dnf/pacman/...) immediately instead of waiting
//! for the next poll.
//!
//! `inventory()` always returns an empty list and `strategy()` is
//! [`ChangeStrategy::Snapshot`] (diffing two empty snapshots is a no-op), so
//! this source never itself contributes a [`PackageRecord`]/[`InstallEvent`]
//! - only `change_signal()`, fired via [`PackageKitSource::spawn_watch`].
//!
//! ## Verification status
//!
//! Per-`Transaction` object `Package`/`Finished` signals require watching a
//! dynamic object path handed out per in-flight transaction; this
//! implementation only subscribes to the daemon-level
//! `TransactionListChanged` signal (sufficient to trigger a rescan per the
//! plan's "trigger only" intent) and does not add a per-transaction
//! subscription. A live D-Bus system bus with `packagekitd` running is not
//! available in the container test matrix (`scripts/test-installs-linux.sh`
//! containers are minimal, unprivileged, and do not run a system D-Bus
//! daemon), so this backend is **UNVERIFIED against a live PackageKit** -
//! only [`should_rescan`] (the pure decision logic) has a unit test.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use futures_util::StreamExt;
use tokio::sync::Notify;
use uplink_proto::installs::{PackageRecord, PackageSourceKind, SourceAvailability, SourceStatus};
use zbus::Connection;

use crate::error::SourceError;
use crate::installs::common::source::{ChangeStrategy, PackageSource};

#[zbus::proxy(
    interface = "org.freedesktop.PackageKit",
    default_service = "org.freedesktop.PackageKit",
    default_path = "/org/freedesktop/PackageKit"
)]
trait PackageKitDaemon {
    #[zbus(signal)]
    fn transaction_list_changed(&self, transactions: Vec<String>) -> zbus::Result<()>;
}

pub struct PackageKitSource {
    signal: Arc<Notify>,
}

impl PackageKitSource {
    pub fn new() -> Self {
        Self {
            signal: Arc::new(Notify::new()),
        }
    }

    /// Connects to the D-Bus system bus and forwards
    /// `TransactionListChanged` into [`PackageSource::change_signal`].
    /// Must be called from an async context with an active Tokio runtime
    /// (the engine calls this once during collector start); the
    /// synchronous [`PackageSource`] constructors elsewhere in this module
    /// intentionally never do async I/O, so this is a separate step.
    pub async fn spawn_watch(&self) -> Result<(), SourceError> {
        let connection = Connection::system()
            .await
            .map_err(|err| SourceError::Unavailable(format!("D-Bus system bus: {err}")))?;
        let daemon = PackageKitDaemonProxy::new(&connection)
            .await
            .map_err(|err| SourceError::Unavailable(format!("PackageKit proxy: {err}")))?;
        let mut changes = daemon
            .receive_transaction_list_changed()
            .await
            .map_err(|err| SourceError::Unavailable(format!("PackageKit signal stream: {err}")))?;
        let signal = self.signal.clone();
        tokio::spawn(async move {
            while let Some(change) = changes.next().await {
                let transactions = change.args().map(|a| a.transactions).unwrap_or_default();
                if should_rescan(&transactions) {
                    signal.notify_one();
                }
            }
        });
        Ok(())
    }
}

impl Default for PackageKitSource {
    fn default() -> Self {
        Self::new()
    }
}

/// A non-empty in-flight transaction list means something is installing,
/// upgrading or removing packages right now - worth an immediate rescan of
/// the real backends once it settles.
fn should_rescan(transactions: &[String]) -> bool {
    !transactions.is_empty()
}

#[async_trait]
impl PackageSource for PackageKitSource {
    fn kind(&self) -> PackageSourceKind {
        PackageSourceKind::PackageKit
    }

    fn detect(&self) -> SourceStatus {
        let bus_present = Path::new("/run/dbus/system_bus_socket").exists();
        SourceStatus {
            source: self.kind(),
            availability: if bus_present {
                SourceAvailability::Degraded {
                    reason: "trigger-only: PackageKit is maintenance-mode and never used as \
                             inventory truth, only to prompt an immediate re-read of the real \
                             backend"
                        .into(),
                }
            } else {
                SourceAvailability::Unavailable {
                    reason: "D-Bus system bus socket not found".into(),
                }
            },
            live_changes: bus_present,
        }
    }

    fn strategy(&self) -> ChangeStrategy {
        ChangeStrategy::Snapshot
    }

    async fn inventory(&self) -> Result<Vec<PackageRecord>, SourceError> {
        Ok(Vec::new())
    }

    fn change_signal(&self) -> Option<Arc<Notify>> {
        Some(self.signal.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rescans_only_when_a_transaction_is_in_flight() {
        assert!(should_rescan(&[
            "/org/freedesktop/PackageKit/Transaction1".into()
        ]));
        assert!(!should_rescan(&[]));
    }

    #[tokio::test]
    async fn inventory_is_always_empty_trigger_only_is_never_truth() {
        let source = PackageKitSource::new();
        assert!(source.inventory().await.unwrap().is_empty());
    }
}
