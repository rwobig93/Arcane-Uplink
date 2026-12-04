//! The live view kept through hiccups.
//!
//! A degraded or error message keeps the last live view, marked stale, instead of blanking the
//! page. A switch between the agent and the in-process fallback whose first frames are empty
//! keeps it too: a fresh fallback collector's first tick is valid but empty, so its empty view is
//! only believed after a short grace period.

use uplink_host::ipc::RouteMode;
use uplink_proto::network::LiveView;

/// Empty frames a newly switched-to source may publish before its empty view is believed.
pub const SOURCE_FLIP_GRACE_TICKS: u32 = 2;

#[derive(Debug, Clone)]
struct Settled {
    view: LiveView,
    source: RouteMode,
    received_ms: u64,
}

#[derive(Debug, Clone, Copy)]
struct Pending {
    source: RouteMode,
    frames: u32,
    last_ts: i64,
}

#[derive(Debug, Default)]
pub struct LiveFeed {
    settled: Option<Settled>,
    pending: Option<Pending>,
    held: bool,
    degraded: Option<String>,
    error: Option<String>,
}

fn is_empty(view: &LiveView) -> bool {
    view.apps.is_empty() && view.flows.is_empty()
}

impl LiveFeed {
    /// A fresh frame from `source`.
    pub fn on_event(&mut self, source: RouteMode, view: LiveView, received_ms: u64) {
        self.degraded = None;
        self.error = None;

        let hold = match &self.settled {
            Some(settled) => {
                source != settled.source && is_empty(&view) && !is_empty(&settled.view)
            }
            None => false,
        };
        if !hold {
            self.settle(source, view, received_ms);
            return;
        }

        let same_source = self.pending.is_some_and(|p| p.source == source);
        let same_frame = self
            .pending
            .is_some_and(|p| p.source == source && p.last_ts == view.ts_unix_ms);
        let previous = self.pending.map_or(0, |p| p.frames);
        let frames = if same_source {
            previous + u32::from(!same_frame)
        } else {
            1
        };
        if frames > SOURCE_FLIP_GRACE_TICKS {
            self.settle(source, view, received_ms);
            return;
        }
        self.pending = Some(Pending {
            source,
            frames,
            last_ts: view.ts_unix_ms,
        });
        self.held = true;
    }

    fn settle(&mut self, source: RouteMode, view: LiveView, received_ms: u64) {
        self.settled = Some(Settled {
            view,
            source,
            received_ms,
        });
        self.pending = None;
        self.held = false;
    }

    pub fn on_degraded(&mut self, reason: String) {
        self.degraded = Some(reason);
        self.error = None;
    }

    pub fn on_error(&mut self, message: String) {
        self.error = Some(message);
        self.degraded = None;
    }

    /// The view to show: the latest fresh one, or the last good one while stale.
    pub fn view(&self) -> Option<&LiveView> {
        self.settled.as_ref().map(|s| &s.view)
    }

    #[cfg(test)]
    pub fn source(&self) -> Option<RouteMode> {
        self.settled.as_ref().map(|s| s.source)
    }

    /// When the shown view was received.
    pub fn received_ms(&self) -> Option<u64> {
        self.settled.as_ref().map(|s| s.received_ms)
    }

    /// The shown view is a retained one rather than what the current route just served.
    pub fn is_stale(&self) -> bool {
        self.settled.is_some() && (self.held || self.degraded.is_some() || self.error.is_some())
    }

    /// Why nothing fresh is arriving, when known.
    pub fn problem(&self) -> Option<&str> {
        self.degraded.as_deref().or(self.error.as_deref())
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::network::{AppRef, AppTraffic, CollectionMode, NetworkCapabilities};

    use super::*;

    fn view(app_count: usize, ts: i64) -> LiveView {
        LiveView {
            ts_unix_ms: ts,
            window_ms: 1000,
            apps: (0..app_count)
                .map(|i| AppTraffic {
                    app: AppRef {
                        app_identity_id: format!("app-{i}"),
                        display_name: format!("App {i}"),
                        exe_path: None,
                        pid: None,
                        services: vec![],
                        systemd_unit: None,
                    },
                    tx_bps: None,
                    rx_bps: None,
                    bytes_sent: None,
                    bytes_recv: None,
                    active_flows: 0,
                })
                .collect(),
            flows: vec![],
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

    fn app_count(feed: &LiveFeed) -> usize {
        feed.view().map_or(0, |v| v.apps.len())
    }

    #[test]
    fn holds_the_last_agent_view_through_the_fallbacks_empty_first_frames() {
        let mut feed = LiveFeed::default();
        feed.on_event(RouteMode::Agent, view(3, 1), 10);
        assert!(!feed.is_stale());
        for tick in 1..=i64::from(SOURCE_FLIP_GRACE_TICKS) {
            feed.on_event(RouteMode::Fallback, view(0, 1 + tick), 10 + tick as u64);
            assert!(feed.is_stale());
            assert_eq!(feed.source(), Some(RouteMode::Agent));
            assert_eq!(app_count(&feed), 3);
        }
    }

    #[test]
    fn switches_as_soon_as_the_new_source_publishes_a_non_empty_view() {
        let mut feed = LiveFeed::default();
        feed.on_event(RouteMode::Agent, view(3, 1), 10);
        feed.on_event(RouteMode::Fallback, view(0, 2), 11);
        feed.on_event(RouteMode::Fallback, view(2, 3), 12);
        assert!(!feed.is_stale());
        assert_eq!(feed.source(), Some(RouteMode::Fallback));
        assert_eq!(app_count(&feed), 2);
    }

    #[test]
    fn shows_a_genuinely_empty_view_once_the_grace_period_has_passed() {
        let mut feed = LiveFeed::default();
        feed.on_event(RouteMode::Agent, view(3, 1), 10);
        for tick in 1..=i64::from(SOURCE_FLIP_GRACE_TICKS) + 1 {
            feed.on_event(RouteMode::Fallback, view(0, 1 + tick), 10);
        }
        assert!(!feed.is_stale());
        assert_eq!(feed.source(), Some(RouteMode::Fallback));
        assert_eq!(app_count(&feed), 0);
    }

    #[test]
    fn shows_an_empty_view_from_the_same_source_immediately() {
        let mut feed = LiveFeed::default();
        feed.on_event(RouteMode::Agent, view(3, 1), 10);
        feed.on_event(RouteMode::Agent, view(0, 2), 11);
        assert!(!feed.is_stale());
        assert_eq!(app_count(&feed), 0);
    }

    #[test]
    fn keeps_the_held_view_through_a_degraded_message() {
        let mut feed = LiveFeed::default();
        feed.on_event(RouteMode::Agent, view(3, 1), 10);
        feed.on_event(RouteMode::Fallback, view(0, 2), 11);
        feed.on_degraded("collector starting".into());
        assert!(feed.is_stale());
        assert_eq!(feed.problem(), Some("collector starting"));
        assert_eq!(feed.source(), Some(RouteMode::Agent));
        assert_eq!(app_count(&feed), 3);
    }

    #[test]
    fn degraded_without_a_view_shows_nothing_and_is_not_stale() {
        let mut feed = LiveFeed::default();
        feed.on_degraded("no collector".into());
        assert!(feed.view().is_none());
        assert!(!feed.is_stale());
        assert_eq!(feed.problem(), Some("no collector"));
    }

    #[test]
    fn a_fresh_frame_clears_the_problem() {
        let mut feed = LiveFeed::default();
        feed.on_event(RouteMode::Agent, view(1, 1), 10);
        feed.on_error("boom".into());
        assert!(feed.is_stale());
        feed.on_event(RouteMode::Agent, view(1, 2), 12);
        assert!(!feed.is_stale());
        assert_eq!(feed.problem(), None);
    }
}
