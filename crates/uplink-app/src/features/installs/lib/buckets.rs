use std::collections::BTreeMap;

use time::UtcOffset;
use uplink_proto::installs::{InstallEvent, InstallEventKind, ReliabilityEvent};
use uplink_proto::query::TimeRange;

use super::calendar::{floor_to, DAY_MS, HOUR_MS};

const HOURLY_THRESHOLD_MS: i64 = 48 * HOUR_MS;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BucketSize {
    Hour,
    Day,
}

impl BucketSize {
    pub const fn duration_ms(self) -> i64 {
        match self {
            Self::Hour => HOUR_MS,
            Self::Day => DAY_MS,
        }
    }
}

/// Hourly buckets for ranges of 48 hours or less, daily buckets beyond that.
pub fn bucket_size_for(start_ms: i64, end_ms: i64) -> BucketSize {
    if end_ms - start_ms <= HOURLY_THRESHOLD_MS {
        BucketSize::Hour
    } else {
        BucketSize::Day
    }
}

/// Start of the local hour or day containing `ts`.
pub fn bucket_start(ts: i64, size: BucketSize, offset: UtcOffset) -> i64 {
    floor_to(ts, size.duration_ms(), offset)
}

/// Start of the bucket after the one containing `ts`.
pub fn next_bucket_start(ts: i64, size: BucketSize, offset: UtcOffset) -> i64 {
    bucket_start(ts, size, offset) + size.duration_ms()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstallBucket {
    /// Inclusive bucket start in unix ms.
    pub start_unix_ms: i64,
    pub installed: u32,
    pub updated: u32,
    pub uninstalled: u32,
    pub failed: u32,
}

impl InstallBucket {
    fn empty(start_unix_ms: i64) -> Self {
        Self {
            start_unix_ms,
            installed: 0,
            updated: 0,
            uninstalled: 0,
            failed: 0,
        }
    }
}

/// Buckets install events across `[start_ms, end_ms]`, one bucket per interval even when empty so
/// the chart's x axis stays evenly spaced. Events outside the range are dropped.
pub fn bucket_install_events<'a>(
    events: impl IntoIterator<Item = &'a InstallEvent>,
    start_ms: i64,
    end_ms: i64,
    offset: UtcOffset,
) -> Vec<InstallBucket> {
    if end_ms < start_ms {
        return Vec::new();
    }
    let size = bucket_size_for(start_ms, end_ms);
    let mut buckets: BTreeMap<i64, InstallBucket> = BTreeMap::new();
    let last = bucket_start(end_ms, size, offset);
    let mut cursor = bucket_start(start_ms, size, offset);
    while cursor <= last {
        buckets.insert(cursor, InstallBucket::empty(cursor));
        cursor = next_bucket_start(cursor, size, offset);
    }
    for event in events {
        let Some(bucket) = buckets.get_mut(&bucket_start(event.ts_unix_ms, size, offset)) else {
            continue;
        };
        match event.kind {
            InstallEventKind::Installed => bucket.installed += 1,
            InstallEventKind::Uninstalled => bucket.uninstalled += 1,
            InstallEventKind::Updated { .. } => bucket.updated += 1,
            InstallEventKind::Failed { .. } => bucket.failed += 1,
        }
    }
    buckets.into_values().collect()
}

/// Reliability events per bucket, aligned with `buckets`.
pub fn count_reliability<'a>(
    buckets: &[InstallBucket],
    events: impl IntoIterator<Item = &'a ReliabilityEvent>,
    size: BucketSize,
    offset: UtcOffset,
) -> Vec<u32> {
    let mut counts = vec![0; buckets.len()];
    for event in events {
        let start = bucket_start(event.ts_unix_ms, size, offset);
        if let Ok(index) = buckets.binary_search_by_key(&start, |b| b.start_unix_ms) {
            counts[index] += 1;
        }
    }
    counts
}

/// Snaps a brushed pixel-derived range to bucket edges: every bucket whose bar centre lies inside
/// the brush is selected, or the nearest bucket when the brush covers none. The result spans from
/// the first selected bucket's start to the end of the last.
pub fn snap_selection(
    buckets: &[InstallBucket],
    size: BucketSize,
    brushed: TimeRange,
) -> Option<TimeRange> {
    let inside: Vec<_> = buckets
        .iter()
        .filter(|b| brushed.contains(b.start_unix_ms))
        .collect();
    let (first, last) = match (inside.first(), inside.last()) {
        (Some(first), Some(last)) => (first.start_unix_ms, last.start_unix_ms),
        _ => {
            let middle = brushed.start_unix_ms + brushed.duration_ms() / 2;
            let nearest = buckets
                .iter()
                .min_by_key(|b| (b.start_unix_ms - middle).abs())?;
            (nearest.start_unix_ms, nearest.start_unix_ms)
        }
    };
    Some(TimeRange::new(first, last + size.duration_ms()))
}

#[cfg(test)]
mod tests {
    use time::{Month, UtcOffset};

    use super::*;
    use crate::features::installs::lib::fixtures::{event, reliability};

    /// Wall-clock constructor in `offset`, so the tests hold under any zone.
    fn local(offset: UtcOffset, d: u8, h: u8, mi: u8) -> i64 {
        time::Date::from_calendar_date(2026, Month::September, d)
            .unwrap()
            .with_hms(h, mi, 0)
            .unwrap()
            .assume_offset(offset)
            .unix_timestamp()
            * 1000
    }

    fn zones() -> [UtcOffset; 3] {
        [
            UtcOffset::UTC,
            UtcOffset::from_hms(5, 30, 0).unwrap(),
            UtcOffset::from_hms(-8, 0, 0).unwrap(),
        ]
    }

    #[test]
    fn exactly_48_hours_is_hourly() {
        assert_eq!(bucket_size_for(0, 48 * HOUR_MS), BucketSize::Hour);
    }

    #[test]
    fn just_over_48_hours_is_daily() {
        assert_eq!(bucket_size_for(0, 48 * HOUR_MS + 1), BucketSize::Day);
    }

    #[test]
    fn short_ranges_are_hourly_and_long_ranges_daily() {
        assert_eq!(bucket_size_for(0, HOUR_MS), BucketSize::Hour);
        assert_eq!(bucket_size_for(0, 30 * DAY_MS), BucketSize::Day);
    }

    #[test]
    fn counts_each_kind_into_its_own_field() {
        for zone in zones() {
            let ev = |kind, d, h, m| event(kind, local(zone, d, h, m));
            let events = [
                ev(InstallEventKind::Installed, 15, 1, 15),
                ev(InstallEventKind::Installed, 15, 1, 45),
                ev(
                    InstallEventKind::Updated {
                        from_version: Some("0.9.0".into()),
                    },
                    15,
                    1,
                    30,
                ),
                ev(InstallEventKind::Uninstalled, 15, 2, 0),
                ev(
                    InstallEventKind::Failed {
                        reason: "disk full".into(),
                    },
                    15,
                    2,
                    5,
                ),
            ];
            let buckets =
                bucket_install_events(&events, local(zone, 15, 0, 0), local(zone, 15, 3, 0), zone);
            let at = |h| {
                *buckets
                    .iter()
                    .find(|b| b.start_unix_ms == local(zone, 15, h, 0))
                    .unwrap()
            };
            assert_eq!(
                at(1),
                InstallBucket {
                    start_unix_ms: local(zone, 15, 1, 0),
                    installed: 2,
                    updated: 1,
                    uninstalled: 0,
                    failed: 0
                }
            );
            assert_eq!(
                at(2),
                InstallBucket {
                    start_unix_ms: local(zone, 15, 2, 0),
                    installed: 0,
                    updated: 0,
                    uninstalled: 1,
                    failed: 1
                }
            );
        }
    }

    #[test]
    fn returns_one_bucket_per_hour_even_when_empty() {
        for zone in zones() {
            let buckets =
                bucket_install_events([], local(zone, 15, 0, 0), local(zone, 15, 3, 0), zone);
            let starts: Vec<_> = buckets.iter().map(|b| b.start_unix_ms).collect();
            assert_eq!(
                starts,
                (0..4).map(|h| local(zone, 15, h, 0)).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn daily_buckets_align_to_local_midnight() {
        for zone in zones() {
            let buckets =
                bucket_install_events([], local(zone, 1, 12, 0), local(zone, 4, 6, 0), zone);
            assert!(buckets.len() >= 4);
            for bucket in &buckets {
                assert_eq!((bucket.start_unix_ms - local(zone, 1, 0, 0)) % DAY_MS, 0);
            }
        }
    }

    #[test]
    fn drops_events_outside_the_range() {
        let zone = UtcOffset::UTC;
        let events = [
            event(InstallEventKind::Installed, local(zone, 14, 23, 0)),
            event(InstallEventKind::Installed, local(zone, 15, 0, 30)),
        ];
        let buckets =
            bucket_install_events(&events, local(zone, 15, 0, 0), local(zone, 15, 1, 0), zone);
        assert_eq!(buckets.iter().map(|b| b.installed).sum::<u32>(), 1);
    }

    #[test]
    fn reversed_range_gives_no_buckets() {
        assert!(bucket_install_events([], 10, 5, UtcOffset::UTC).is_empty());
    }

    #[test]
    fn reliability_counts_align_with_buckets() {
        let zone = UtcOffset::UTC;
        let buckets = bucket_install_events([], local(zone, 15, 0, 0), local(zone, 15, 3, 0), zone);
        let crashes = [
            reliability(local(zone, 15, 1, 5)),
            reliability(local(zone, 15, 1, 50)),
            reliability(local(zone, 15, 3, 10)),
            reliability(local(zone, 16, 3, 10)),
        ];
        assert_eq!(
            count_reliability(&buckets, &crashes, BucketSize::Hour, zone),
            vec![0, 2, 0, 1]
        );
    }

    #[test]
    fn brush_snaps_to_the_buckets_whose_centres_it_covers() {
        let zone = UtcOffset::UTC;
        let buckets = bucket_install_events([], local(zone, 15, 0, 0), local(zone, 15, 5, 0), zone);
        let brushed = TimeRange::new(local(zone, 15, 1, 20), local(zone, 15, 3, 10));
        let snapped = snap_selection(&buckets, BucketSize::Hour, brushed).unwrap();
        assert_eq!(
            snapped,
            TimeRange::new(local(zone, 15, 2, 0), local(zone, 15, 4, 0))
        );
    }

    #[test]
    fn a_narrow_brush_selects_the_nearest_bucket() {
        let zone = UtcOffset::UTC;
        let buckets = bucket_install_events([], local(zone, 15, 0, 0), local(zone, 15, 5, 0), zone);
        let brushed = TimeRange::new(local(zone, 15, 2, 10), local(zone, 15, 2, 20));
        let snapped = snap_selection(&buckets, BucketSize::Hour, brushed).unwrap();
        assert_eq!(
            snapped,
            TimeRange::new(local(zone, 15, 2, 0), local(zone, 15, 3, 0))
        );
        assert_eq!(snap_selection(&[], BucketSize::Hour, brushed), None);
    }
}
