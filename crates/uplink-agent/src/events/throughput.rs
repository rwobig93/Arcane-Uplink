//! Feeds the event throughput threshold to the network collectors as a
//! runtime-only watch threshold (never stored in the network settings).

use uplink_collectors::network::throughput_watch::WatchThresholdFeed;
use uplink_proto::events::{EventKind, EventSettings, ThroughputDirection};
use uplink_proto::network::{BandwidthThreshold, Direction, ThresholdSource};

/// Publishes one `NetworkThroughput` threshold per enabled direction while
/// the kind is enabled, none while it is off.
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
        self.feed.publish(Self::thresholds(settings));
    }

    /// The handle the network collectors read from.
    pub fn handle(&self) -> WatchThresholdFeed {
        self.feed.clone()
    }

    fn thresholds(settings: &EventSettings) -> Vec<BandwidthThreshold> {
        if !settings.effective(&EventKind::NetworkThroughput).enabled {
            return Vec::new();
        }
        [
            (ThroughputDirection::Combined, Direction::Unknown),
            (ThroughputDirection::Inbound, Direction::Inbound),
            (ThroughputDirection::Outbound, Direction::Outbound),
        ]
        .into_iter()
        .filter(|(which, _)| settings.network_throughput.direction(*which).enabled)
        .map(|(which, direction)| BandwidthThreshold {
            app_identity_id: None,
            direction,
            bps: settings.network_throughput.bytes_per_sec(which),
            source: ThresholdSource::EventWatch,
        })
        .collect()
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
        assert!(handle.thresholds().is_empty());
    }

    #[test]
    fn the_feed_carries_one_threshold_per_enabled_direction() {
        let mut settings = settings(true, 5);
        settings.network_throughput.inbound = DirectionWatch::new(true, 20);
        settings.network_throughput.outbound = DirectionWatch::new(true, 30);
        let thresholds = ThroughputWatchFeed::new(&settings).handle().thresholds();
        let seen: Vec<_> = thresholds.iter().map(|t| (t.direction, t.bps)).collect();
        assert_eq!(
            seen,
            [
                (Direction::Unknown, 625_000),
                (Direction::Inbound, 2_500_000),
                (Direction::Outbound, 3_750_000),
            ]
        );
    }

    #[test]
    fn a_disabled_direction_yields_no_threshold() {
        let mut settings = settings(true, 5);
        settings.network_throughput.inbound.enabled = false;
        settings.network_throughput.outbound.enabled = false;
        let thresholds = ThroughputWatchFeed::new(&settings).handle().thresholds();
        assert_eq!(thresholds.len(), 1);
        assert_eq!(thresholds[0].direction, Direction::Unknown);

        settings.network_throughput.combined.enabled = false;
        assert!(ThroughputWatchFeed::new(&settings)
            .handle()
            .thresholds()
            .is_empty());
    }
}
