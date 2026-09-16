//! Shared query types used by [`crate::repos::metrics::MetricsRepo::query_series`].

use uplink_core::time::Timestamp;

use crate::timeutil::{from_unix_ms_saturating, to_unix_ms};

/// A time-bounded, newest-first row listing request.
#[derive(Debug, Clone, Copy)]
pub struct RowQuery {
    pub range: TimeRange,
    pub limit: u32,
}

impl RowQuery {
    /// Builds a row query over `range` returning at most `limit` rows.
    pub fn new(range: TimeRange, limit: u32) -> Self {
        Self { range, limit }
    }
}

/// A single downsampled output point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub ts_unix_ms: i64,
    pub value: f64,
}

/// An inclusive-start, exclusive-end query range.
#[derive(Debug, Clone, Copy)]
pub struct TimeRange {
    pub start: Timestamp,
    pub end: Timestamp,
}

impl TimeRange {
    pub fn new(start: Timestamp, end: Timestamp) -> Self {
        Self { start, end }
    }

    /// Builds a range from unix-ms bounds, clamping unrepresentable values.
    pub fn from_unix_ms(start_unix_ms: i64, end_unix_ms: i64) -> Self {
        Self::new(
            from_unix_ms_saturating(start_unix_ms),
            from_unix_ms_saturating(end_unix_ms),
        )
    }

    pub(crate) fn start_unix_ms(&self) -> i64 {
        to_unix_ms(self.start)
    }

    pub(crate) fn end_unix_ms(&self) -> i64 {
        to_unix_ms(self.end)
    }

    fn duration(&self) -> time::Duration {
        self.end - self.start
    }
}

/// Which physical table a query should read from, chosen from the
/// requested range's duration: wide ranges read coarser (and far cheaper)
/// rollup tables, since at that zoom level individual raw samples would be
/// downsampled away by LTTB regardless. Thresholds intentionally line up
/// with the rollup retention windows (see [`crate::config::StoreConfig`]) -
/// a range wider than the 1m-rollup retention window couldn't be served
/// from `rollup_1m` in full anyway.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Resolution {
    Raw,
    Rollup1m,
    Rollup1h,
}

impl Resolution {
    pub(crate) fn for_range(range: &TimeRange) -> Self {
        let one_hour = time::Duration::hours(1);
        let thirty_days = time::Duration::days(30);
        let duration = range.duration();
        if duration <= one_hour {
            Resolution::Raw
        } else if duration <= thirty_days {
            Resolution::Rollup1m
        } else {
            Resolution::Rollup1h
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(base: Timestamp, offset: time::Duration) -> Timestamp {
        base + offset
    }

    #[test]
    fn short_range_selects_raw() {
        let base = uplink_core::time::now();
        let range = TimeRange::new(base, at(base, time::Duration::minutes(30)));
        assert_eq!(Resolution::for_range(&range), Resolution::Raw);
    }

    #[test]
    fn medium_range_selects_rollup_1m() {
        let base = uplink_core::time::now();
        let range = TimeRange::new(base, at(base, time::Duration::days(4)));
        assert_eq!(Resolution::for_range(&range), Resolution::Rollup1m);
    }

    #[test]
    fn wide_range_selects_rollup_1h() {
        let base = uplink_core::time::now();
        let range = TimeRange::new(base, at(base, time::Duration::days(366)));
        assert_eq!(Resolution::for_range(&range), Resolution::Rollup1h);
    }
}
