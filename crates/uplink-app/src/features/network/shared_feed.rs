//! The Network screen's live feed, shared with the network map widget.
//!
//! The screen owns the one live subscription and writes every frame here through the
//! `LiveFeed` retention rules; the map widget reads the same feed, so both show the same
//! flows with the same stale marking. Every handle is a clone of one feed. Writers and readers
//! all run on the UI thread, so the lock is never contended; guards never outlive a call.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use uplink_host::ipc::RouteMode;
use uplink_proto::network::LiveView;

use super::retained::LiveFeed;

#[derive(Debug, Default)]
struct Shared {
    feed: RwLock<LiveFeed>,
    /// Bumped once per write, so readers can tell whether anything changed since they looked.
    version: AtomicU64,
}

#[derive(Debug, Clone, Default)]
pub struct SharedLiveFeed {
    shared: Arc<Shared>,
}

impl SharedLiveFeed {
    pub fn on_event(&self, source: RouteMode, view: impl Into<Arc<LiveView>>, received_ms: u64) {
        self.write().on_event(source, view, received_ms);
        self.bump();
    }

    pub fn on_degraded(&self, reason: String) {
        self.write().on_degraded(reason);
        self.bump();
    }

    pub fn on_error(&self, message: String) {
        self.write().on_error(message);
        self.bump();
    }

    /// Changes with every write.
    pub fn version(&self) -> u64 {
        self.shared.version.load(Ordering::Acquire)
    }

    /// What the feed shows now.
    pub fn snapshot(&self) -> LiveSnapshot {
        let feed = self.read();
        LiveSnapshot {
            view: feed.shared_view(),
            fresh_ms: feed.fresh_ms(),
            stale: feed.is_stale(),
            problem: feed.problem().map(str::to_owned),
        }
    }

    fn bump(&self) {
        self.shared.version.fetch_add(1, Ordering::AcqRel);
    }

    fn read(&self) -> RwLockReadGuard<'_, LiveFeed> {
        self.shared
            .feed
            .read()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> RwLockWriteGuard<'_, LiveFeed> {
        self.shared
            .feed
            .write()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// A read-only copy of the shared feed's state; the view itself is shared, not copied.
#[derive(Debug, Clone, Default)]
pub struct LiveSnapshot {
    view: Option<Arc<LiveView>>,
    fresh_ms: Option<u64>,
    stale: bool,
    problem: Option<String>,
}

impl LiveSnapshot {
    /// The view to show: the latest fresh one, or the last good one while stale.
    pub fn view(&self) -> Option<&LiveView> {
        self.view.as_deref()
    }

    /// When the shown view last advanced.
    pub fn fresh_ms(&self) -> Option<u64> {
        self.fresh_ms
    }

    /// The shown view is a retained one rather than what the current route just served.
    pub fn is_stale(&self) -> bool {
        self.stale
    }

    /// Why nothing fresh is arriving, when known.
    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use uplink_proto::network::{
        AppRef, AppTraffic, CollectionMode, FlowStat, NetworkCapabilities,
    };

    use super::*;

    pub(crate) fn live_view(flows: Vec<FlowStat>, ts: i64) -> LiveView {
        LiveView {
            ts_unix_ms: ts,
            window_ms: 1000,
            apps: vec![AppTraffic {
                app: AppRef {
                    app_identity_id: "app".into(),
                    display_name: "App".into(),
                    exe_path: None,
                    pid: None,
                    services: vec![],
                    systemd_unit: None,
                    system_process: false,
                },
                tx_bps: Some(1.0),
                rx_bps: Some(1.0),
                bytes_sent: Some(1),
                bytes_recv: Some(1),
                active_flows: 1,
            }],
            flows,
            capabilities: NetworkCapabilities {
                mode: CollectionMode::Full,
                byte_counts_available: true,
                all_processes_visible: true,
                dns_names_available: true,
                service_attribution_available: true,
                events_lost: 0,
                degraded_reason: None,
                geoip: Default::default(),
            },
        }
    }

    #[test]
    fn every_clone_reads_the_frames_one_of_them_wrote() {
        let page = SharedLiveFeed::default();
        let widget = page.clone();
        assert!(widget.snapshot().view().is_none());
        page.on_event(RouteMode::Agent, live_view(vec![], 7), 10);
        let seen = widget.snapshot();
        assert_eq!(seen.view().map(|v| v.ts_unix_ms), Some(7));
        assert_eq!(seen.fresh_ms(), Some(10));
        assert!(
            Arc::ptr_eq(
                seen.view.as_ref().unwrap(),
                page.snapshot().view.as_ref().unwrap()
            ),
            "both read the one retained view"
        );
    }

    #[test]
    fn the_version_moves_once_per_write() {
        let feed = SharedLiveFeed::default();
        let reader = feed.clone();
        assert_eq!(reader.version(), 0);
        feed.on_event(RouteMode::Agent, live_view(vec![], 1), 10);
        assert_eq!(reader.version(), 1);
        feed.on_event(RouteMode::Agent, live_view(vec![], 2), 11);
        assert_eq!(reader.version(), 2);
        feed.on_degraded("starting".into());
        feed.on_error("boom".into());
        assert_eq!(reader.version(), 4);
        let _ = reader.snapshot();
        assert_eq!(reader.version(), 4, "reading changes nothing");
    }

    #[test]
    fn degraded_or_error_keeps_the_last_view_marked_stale() {
        let feed = SharedLiveFeed::default();
        let reader = feed.clone();
        feed.on_event(RouteMode::Agent, live_view(vec![], 3), 10);
        assert!(!reader.snapshot().is_stale());

        feed.on_degraded("no collector".into());
        let seen = reader.snapshot();
        assert!(seen.is_stale());
        assert_eq!(seen.problem(), Some("no collector"));
        assert_eq!(seen.view().map(|v| v.ts_unix_ms), Some(3));

        feed.on_error("boom".into());
        let seen = reader.snapshot();
        assert!(seen.is_stale());
        assert_eq!(seen.problem(), Some("boom"));
        assert_eq!(seen.view().map(|v| v.ts_unix_ms), Some(3));
    }
}
