//! Generic timeline bucketing and day grouping over any item with a unix-ms timestamp.
//!
//! All boundaries are computed against one fixed [`UtcOffset`], so the same offset must be used for
//! the chart axis, the buckets and the day grouping. A daylight-saving change inside the range is
//! not modelled.

use std::collections::BTreeMap;

use time::{OffsetDateTime, UtcOffset};

pub const HOUR_MS: i64 = 60 * 60 * 1_000;
pub const DAY_MS: i64 = 24 * HOUR_MS;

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
    let step = size.duration_ms();
    let shift = i64::from(offset.whole_seconds()) * 1_000;
    (ts + shift).div_euclid(step) * step - shift
}

/// Start of the bucket after the one containing `ts`.
pub fn next_bucket_start(ts: i64, size: BucketSize, offset: UtcOffset) -> i64 {
    bucket_start(ts, size, offset) + size.duration_ms()
}

/// Buckets `items` across `[start_ms, end_ms]`, one bucket per interval even when empty so a
/// chart's x axis stays evenly spaced. `empty` builds a bucket from its start, `add` folds an item
/// into its bucket. Items outside the range are dropped.
pub fn bucket_items<'a, T: 'a, B>(
    items: impl IntoIterator<Item = &'a T>,
    start_ms: i64,
    end_ms: i64,
    offset: UtcOffset,
    ts_unix_ms: impl Fn(&T) -> i64,
    empty: impl Fn(i64) -> B,
    mut add: impl FnMut(&mut B, &T),
) -> Vec<B> {
    if end_ms < start_ms {
        return Vec::new();
    }
    let size = bucket_size_for(start_ms, end_ms);
    let mut buckets: BTreeMap<i64, B> = BTreeMap::new();
    let last = bucket_start(end_ms, size, offset);
    let mut cursor = bucket_start(start_ms, size, offset);
    while cursor <= last {
        buckets.insert(cursor, empty(cursor));
        cursor = next_bucket_start(cursor, size, offset);
    }
    for item in items {
        if let Some(bucket) = buckets.get_mut(&bucket_start(ts_unix_ms(item), size, offset)) {
            add(bucket, item);
        }
    }
    buckets.into_values().collect()
}

#[derive(Debug, Clone)]
pub struct DayGroup<'a, T> {
    /// `YYYY-MM-DD` in the display offset.
    pub date_key: String,
    /// `September 15, 2026`.
    pub label: String,
    pub items: Vec<&'a T>,
}

fn local_date(ts: i64, offset: UtcOffset) -> time::Date {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(ts) * 1_000_000)
        .unwrap_or(OffsetDateTime::UNIX_EPOCH)
        .to_offset(offset)
        .date()
}

/// `YYYY-MM-DD` of `ts` in `offset`.
pub fn day_key(ts: i64, offset: UtcOffset) -> String {
    let date = local_date(ts, offset);
    format!(
        "{:04}-{:02}-{:02}",
        date.year(),
        u8::from(date.month()),
        date.day()
    )
}

/// `September 15, 2026` for `ts` in `offset`.
pub fn day_label(ts: i64, offset: UtcOffset) -> String {
    let date = local_date(ts, offset);
    format!("{} {}, {}", date.month(), date.day(), date.year())
}

/// Groups items by calendar day: newest day first, newest item first within a day.
pub fn group_by_day<'a, T>(
    items: impl IntoIterator<Item = &'a T>,
    ts_unix_ms: impl Fn(&T) -> i64,
    offset: UtcOffset,
) -> Vec<DayGroup<'a, T>> {
    let mut groups: BTreeMap<String, DayGroup<'a, T>> = BTreeMap::new();
    for item in items {
        let ts = ts_unix_ms(item);
        let key = day_key(ts, offset);
        groups
            .entry(key.clone())
            .or_insert_with(|| DayGroup {
                date_key: key,
                label: day_label(ts, offset),
                items: Vec::new(),
            })
            .items
            .push(item);
    }
    let mut days: Vec<_> = groups.into_values().collect();
    days.reverse();
    for day in &mut days {
        day.items
            .sort_by_key(|item| std::cmp::Reverse(ts_unix_ms(item)));
    }
    days
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Item {
        ts: i64,
    }

    /// 2026-09-15T00:00:00Z.
    const SEP_15: i64 = 1_789_430_400_000;

    fn zones() -> [UtcOffset; 3] {
        [
            UtcOffset::UTC,
            UtcOffset::from_hms(5, 30, 0).unwrap(),
            UtcOffset::from_hms(-8, 0, 0).unwrap(),
        ]
    }

    fn count(items: &[Item], start: i64, end: i64, offset: UtcOffset) -> Vec<(i64, u32)> {
        bucket_items(
            items,
            start,
            end,
            offset,
            |i| i.ts,
            |s| (s, 0),
            |b, _| b.1 += 1,
        )
    }

    #[test]
    fn bucket_size_switches_just_after_48_hours() {
        assert_eq!(bucket_size_for(0, HOUR_MS), BucketSize::Hour);
        assert_eq!(bucket_size_for(0, 48 * HOUR_MS), BucketSize::Hour);
        assert_eq!(bucket_size_for(0, 48 * HOUR_MS + 1), BucketSize::Day);
        assert_eq!(bucket_size_for(0, 30 * DAY_MS), BucketSize::Day);
    }

    #[test]
    fn items_land_in_the_bucket_of_their_local_boundary() {
        for zone in zones() {
            let shift = i64::from(zone.whole_seconds()) * 1_000;
            let hour0 = SEP_15 - shift;
            let items = [
                Item {
                    ts: hour0 + HOUR_MS - 1,
                },
                Item {
                    ts: hour0 + HOUR_MS,
                },
                Item {
                    ts: hour0 + 2 * HOUR_MS - 1,
                },
            ];
            let buckets = count(&items, hour0, hour0 + 3 * HOUR_MS, zone);
            assert_eq!(
                buckets,
                vec![
                    (hour0, 1),
                    (hour0 + HOUR_MS, 2),
                    (hour0 + 2 * HOUR_MS, 0),
                    (hour0 + 3 * HOUR_MS, 0),
                ]
            );
        }
    }

    #[test]
    fn daily_buckets_start_at_local_midnight() {
        for zone in zones() {
            let shift = i64::from(zone.whole_seconds()) * 1_000;
            let midnight = SEP_15 - shift;
            let buckets = count(&[], midnight + 12 * HOUR_MS, midnight + 3 * DAY_MS, zone);
            let starts: Vec<_> = buckets.iter().map(|b| b.0).collect();
            assert_eq!(
                starts,
                vec![
                    midnight,
                    midnight + DAY_MS,
                    midnight + 2 * DAY_MS,
                    midnight + 3 * DAY_MS
                ]
            );
        }
    }

    #[test]
    fn items_outside_the_range_and_reversed_ranges_are_dropped() {
        let items = [Item { ts: SEP_15 - 1 }, Item { ts: SEP_15 + 10 }];
        let buckets = count(&items, SEP_15, SEP_15 + HOUR_MS, UtcOffset::UTC);
        assert_eq!(buckets.iter().map(|b| b.1).sum::<u32>(), 1);
        assert!(count(&items, 10, 5, UtcOffset::UTC).is_empty());
    }

    #[test]
    fn day_grouping_splits_at_local_midnight_newest_first() {
        for zone in zones() {
            let shift = i64::from(zone.whole_seconds()) * 1_000;
            let midnight = SEP_15 - shift;
            let all = [
                Item { ts: midnight - 1 },
                Item { ts: midnight },
                Item {
                    ts: midnight + 5 * HOUR_MS,
                },
            ];
            let days = group_by_day(&all, |i| i.ts, zone);
            assert_eq!(days.len(), 2);
            assert_eq!(days[0].date_key, "2026-09-15");
            assert_eq!(days[0].label, "September 15, 2026");
            assert!(std::ptr::eq(days[0].items[0], &all[2]));
            assert!(std::ptr::eq(days[0].items[1], &all[1]));
            assert_eq!(days[1].date_key, "2026-09-14");
            assert!(std::ptr::eq(days[1].items[0], &all[0]));
        }
    }

    #[test]
    fn no_items_give_no_days() {
        assert!(group_by_day([], |i: &Item| i.ts, UtcOffset::UTC).is_empty());
    }
}
