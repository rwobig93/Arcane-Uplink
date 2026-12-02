//! Runtime-only throughput threshold the agent feeds into the network
//! collectors, and the hysteresis both engines apply to it.

use std::sync::Arc;

use tokio::sync::watch;
use uplink_proto::network::{BandwidthThreshold, ThresholdSource};

/// Fraction of the threshold an app must fall below before it counts as
/// below again, so a flapping app does not re-fire.
const RELEASE_FRACTION: f64 = 0.9;

/// Slot in the engines' threshold tables reserved for the watch threshold;
/// user thresholds use their list index.
pub const WATCH_INDEX: usize = usize::MAX;

/// Shared handle to the current watch threshold (`None` = not watching).
/// Clones share one value; the user's persisted thresholds never see it.
#[derive(Debug, Clone)]
pub struct WatchThresholdFeed {
    tx: Arc<watch::Sender<Option<BandwidthThreshold>>>,
}

impl Default for WatchThresholdFeed {
    fn default() -> Self {
        Self {
            tx: Arc::new(watch::Sender::new(None)),
        }
    }
}

impl WatchThresholdFeed {
    pub fn publish(&self, threshold: Option<BandwidthThreshold>) {
        self.tx.send_if_modified(|current| {
            let changed = *current != threshold;
            if changed {
                *current = threshold;
            }
            changed
        });
    }

    pub fn current(&self) -> Option<BandwidthThreshold> {
        self.tx.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<Option<BandwidthThreshold>> {
        self.tx.subscribe()
    }
}

/// Whether `observed` counts as above `threshold`, given the previous
/// verdict. Rule thresholds compare exactly; watch thresholds stay above
/// until the rate drops below 90% of the threshold.
pub fn is_above(threshold: &BandwidthThreshold, observed: f64, was_above: bool) -> bool {
    let bps = threshold.bps as f64;
    if observed > bps {
        return true;
    }
    threshold.source == ThresholdSource::EventWatch
        && was_above
        && observed >= bps * RELEASE_FRACTION
}

#[cfg(test)]
mod tests {
    use uplink_proto::network::Direction;

    use super::*;

    fn threshold(source: ThresholdSource) -> BandwidthThreshold {
        BandwidthThreshold {
            app_identity_id: None,
            direction: Direction::Unknown,
            bps: 1_000,
            source,
        }
    }

    #[test]
    fn watch_threshold_releases_below_ninety_percent() {
        let watch = threshold(ThresholdSource::EventWatch);
        assert!(is_above(&watch, 1_001.0, false));
        assert!(!is_above(&watch, 1_000.0, false));
        assert!(is_above(&watch, 950.0, true));
        assert!(is_above(&watch, 900.0, true));
        assert!(!is_above(&watch, 899.0, true));
    }

    #[test]
    fn rule_threshold_compares_exactly() {
        let rule = threshold(ThresholdSource::Rule);
        assert!(!is_above(&rule, 950.0, true));
        assert!(!is_above(&rule, 1_000.0, true));
        assert!(is_above(&rule, 1_001.0, false));
    }

    #[test]
    fn feed_publishes_current_value() {
        let feed = WatchThresholdFeed::default();
        assert_eq!(feed.current(), None);
        let rx = feed.subscribe();
        feed.publish(Some(threshold(ThresholdSource::EventWatch)));
        assert!(rx.has_changed().unwrap());
        assert_eq!(feed.clone().current().map(|t| t.bps), Some(1_000));
        feed.publish(None);
        assert_eq!(feed.current(), None);
    }
}
