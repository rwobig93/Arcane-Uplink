//! What widget bodies render from: the host broadcast folded into one state per window.

use std::sync::Arc;

use uplink_host::ipc::RouteMode;
use uplink_host::widgets::seed::SeedSeries;
use uplink_host::widgets::WidgetFeed;
use uplink_proto::resources::ResourceSnapshot;

/// One decoded broadcast frame, shared by every window it reaches.
#[derive(Debug, Clone)]
pub enum FeedFrame {
    Snapshot {
        source: RouteMode,
        snapshot: Arc<ResourceSnapshot>,
    },
    Seed(Arc<Vec<SeedSeries>>),
    Degraded(String),
    Error(String),
}

impl FeedFrame {
    /// Decodes a host frame; a snapshot that does not parse becomes an error frame so the
    /// last good snapshot stays on screen with the problem shown.
    pub fn decode(feed: WidgetFeed) -> Self {
        match feed {
            WidgetFeed::Snapshot { source, snapshot } => {
                match serde_json::from_value::<ResourceSnapshot>(snapshot) {
                    Ok(snapshot) => Self::Snapshot {
                        source,
                        snapshot: Arc::new(snapshot),
                    },
                    Err(error) => Self::Error(format!("snapshot could not be read: {error}")),
                }
            }
            WidgetFeed::Seed { series } => Self::Seed(Arc::new(series)),
            WidgetFeed::Degraded { reason } => Self::Degraded(reason),
            WidgetFeed::Error { message } => Self::Error(message),
        }
    }
}

/// Folded feed. `snapshot` keeps the last good value while `problem` is set.
#[derive(Debug, Clone, Default)]
pub struct FeedState {
    pub snapshot: Option<Arc<ResourceSnapshot>>,
    pub source: Option<RouteMode>,
    pub problem: Option<String>,
    /// The host's one-shot history seed; `None` until one arrives (or when history is
    /// unavailable).
    pub seed: Option<Arc<Vec<SeedSeries>>>,
}

impl FeedState {
    /// Folds one live frame; degraded and error frames keep the last snapshot.
    pub fn reduce(&mut self, frame: &FeedFrame) {
        match frame {
            FeedFrame::Snapshot { source, snapshot } => {
                self.snapshot = Some(Arc::clone(snapshot));
                self.source = Some(*source);
                self.problem = None;
            }
            FeedFrame::Seed(series) => self.seed = Some(Arc::clone(series)),
            FeedFrame::Degraded(reason) => self.problem = Some(reason.clone()),
            FeedFrame::Error(message) => self.problem = Some(message.clone()),
        }
    }

    /// Folds one replayed frame (what a just-opened window missed). Replay races the live
    /// broadcast, so whatever the live feed already delivered wins.
    pub fn reduce_replay(&mut self, frame: &FeedFrame) {
        let missing = match frame {
            FeedFrame::Snapshot { .. } => self.snapshot.is_none(),
            FeedFrame::Seed(_) => self.seed.is_none(),
            FeedFrame::Degraded(_) | FeedFrame::Error(_) => self.problem.is_none(),
        };
        if missing {
            self.reduce(frame);
        }
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::resources::{ResourceMetric, SeriesKey};

    use super::super::fixtures::snapshot;
    use super::*;

    fn snapshot_frame(ts: i64, source: RouteMode) -> FeedFrame {
        let mut s = snapshot();
        s.ts_unix_ms = ts;
        FeedFrame::Snapshot {
            source,
            snapshot: Arc::new(s),
        }
    }

    fn seed() -> Arc<Vec<SeedSeries>> {
        Arc::new(vec![SeedSeries {
            key: SeriesKey::new(ResourceMetric::CpuTotalPct, None),
            ts: vec![1],
            values: vec![2.0],
        }])
    }

    fn ts(state: &FeedState) -> Option<i64> {
        state.snapshot.as_ref().map(|s| s.ts_unix_ms)
    }

    #[test]
    fn degraded_and_errors_keep_the_last_snapshot_and_recovery_clears_the_problem() {
        let mut state = FeedState::default();
        state.reduce(&snapshot_frame(1, RouteMode::Agent));
        state.reduce(&FeedFrame::Degraded("offline".into()));
        assert_eq!(ts(&state), Some(1));
        assert_eq!(state.source, Some(RouteMode::Agent));
        assert_eq!(state.problem.as_deref(), Some("offline"));
        assert!(state.seed.is_none());
        state.reduce(&FeedFrame::Error("boom".into()));
        assert_eq!(ts(&state), Some(1));
        assert_eq!(state.problem.as_deref(), Some("boom"));
        state.reduce(&snapshot_frame(2, RouteMode::Fallback));
        assert_eq!(state.problem, None);
    }

    #[test]
    fn the_seed_survives_later_snapshots() {
        let series = seed();
        let mut state = FeedState::default();
        state.reduce(&FeedFrame::Seed(Arc::clone(&series)));
        state.reduce(&snapshot_frame(1, RouteMode::Agent));
        assert!(Arc::ptr_eq(state.seed.as_ref().unwrap(), &series));
    }

    #[test]
    fn replay_fills_in_what_the_live_feed_has_not_delivered() {
        let series = seed();
        let mut state = FeedState::default();
        state.reduce_replay(&FeedFrame::Seed(Arc::clone(&series)));
        state.reduce_replay(&snapshot_frame(1, RouteMode::Agent));
        assert!(Arc::ptr_eq(state.seed.as_ref().unwrap(), &series));
        assert_eq!(ts(&state), Some(1));
    }

    #[test]
    fn replay_never_replaces_what_the_live_feed_already_delivered() {
        let series = seed();
        let mut state = FeedState::default();
        state.reduce(&FeedFrame::Seed(Arc::clone(&series)));
        state.reduce(&snapshot_frame(2, RouteMode::Agent));
        state.reduce_replay(&FeedFrame::Seed(Arc::new(Vec::new())));
        state.reduce_replay(&snapshot_frame(1, RouteMode::Agent));
        assert!(Arc::ptr_eq(state.seed.as_ref().unwrap(), &series));
        assert_eq!(ts(&state), Some(2));
    }

    #[test]
    fn decode_unwraps_snapshots_and_reports_unreadable_ones() {
        let value = serde_json::to_value(snapshot()).unwrap();
        let frame = FeedFrame::decode(WidgetFeed::Snapshot {
            source: RouteMode::Agent,
            snapshot: value,
        });
        assert!(matches!(frame, FeedFrame::Snapshot { .. }));
        let broken = FeedFrame::decode(WidgetFeed::Snapshot {
            source: RouteMode::Agent,
            snapshot: serde_json::json!({ "ts_unix_ms": "nope" }),
        });
        assert!(matches!(broken, FeedFrame::Error(_)));
    }
}
