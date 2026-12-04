//! Feeds the event throughput threshold to the network collectors as a
//! runtime-only watch threshold (never stored in the network settings).

use uplink_collectors::network::throughput_watch::WatchThresholdFeed;
use uplink_proto::events::{EventKind, EventSettings};
use uplink_proto::network::{BandwidthThreshold, Direction, ThresholdSource};

/// Publishes the `NetworkThroughput` threshold: `Some` while the kind is
/// enabled, `None` while it is off.
#[derive(Debug, Clone, Default)]
pub struct ThroughputWatchFeed {
    feed: WatchThresholdFeed,
}

impl ThroughputWatchFeed {
    pub fn new(settings: &EventSettings) -> Self {
        let this = Self::default();
        this.apply(settings);
        this
    }

    /// Publishes the threshold `settings` call for.
    pub fn apply(&self, settings: &EventSettings) {
        self.feed.publish(Self::threshold(settings));
    }

    /// The handle the network collectors read from.
    pub fn handle(&self) -> WatchThresholdFeed {
        self.feed.clone()
    }

    fn threshold(settings: &EventSettings) -> Option<BandwidthThreshold> {
        settings
            .effective(&EventKind::NetworkThroughput)
            .enabled
            .then(|| BandwidthThreshold {
                app_identity_id: None,
                direction: Direction::Unknown,
                bps: settings.network_throughput.combined.bytes_per_sec(),
                source: ThresholdSource::EventWatch,
            })
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::events::{Criticality, DirectionWatch, KindSetting, ThroughputWatch};

    use super::*;

    fn settings(enabled: bool, threshold_mbps: u32) -> EventSettings {
        let mut settings = EventSettings {
            network_throughput: ThroughputWatch {
                combined: DirectionWatch::new(true, threshold_mbps),
                ..ThroughputWatch::default()
            },
            ..EventSettings::default()
        };
        settings.kinds.insert(
            EventKind::NetworkThroughput,
            KindSetting::new(enabled, Criticality::Event),
        );
        settings
    }

    #[test]
    fn publishes_the_combined_event_watch_threshold() {
        let feed = ThroughputWatchFeed::new(&settings(true, 5));
        let threshold = feed.handle().current().expect("enabled");
        assert_eq!(threshold.bps, 625_000);
        assert_eq!(threshold.direction, Direction::Unknown);
        assert_eq!(threshold.app_identity_id, None);
        assert_eq!(threshold.source, ThresholdSource::EventWatch);
    }

    #[test]
    fn a_settings_change_publishes_the_new_threshold_and_disabling_clears_it() {
        let feed = ThroughputWatchFeed::new(&settings(true, 5));
        let handle = feed.handle();
        feed.apply(&settings(true, 10));
        assert_eq!(handle.current().map(|t| t.bps), Some(1_250_000));
        feed.apply(&settings(false, 10));
        assert_eq!(handle.current(), None);
    }
}
