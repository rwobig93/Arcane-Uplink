//! Query and time primitives shared by every pillar module (`resources`,
//! `installs`, `network`, `reachability`, `alerts`), so history/list
//! commands look the same across pillars.
//!
//! Timestamps on the wire are Unix epoch milliseconds ([`UnixMs`]), matching
//! `uplink_store::query::Point::ts_unix_ms`, which keeps payloads compact and
//! trivially consumable by the UI.

use serde::{Deserialize, Serialize};
#[cfg(feature = "ts-export")]
use ts_rs::TS;

/// Unix epoch milliseconds (UTC).
pub type UnixMs = i64;

/// Default number of points returned by a [`HistoryQuery`] when a client
/// sends `0`.
pub const DEFAULT_MAX_POINTS: u32 = 500;

/// Upper bound on points per series; larger requests are clamped.
pub const MAX_POINTS_LIMIT: u32 = 10_000;

/// Upper bound on rows returned by an [`EventQuery`]; larger requests are
/// clamped.
pub const MAX_EVENTS_LIMIT: u32 = 5_000;

/// Inclusive-start, exclusive-end time range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "query/"))]
pub struct TimeRange {
    pub start_unix_ms: UnixMs,
    pub end_unix_ms: UnixMs,
}

impl TimeRange {
    pub const fn new(start_unix_ms: UnixMs, end_unix_ms: UnixMs) -> Self {
        Self {
            start_unix_ms,
            end_unix_ms,
        }
    }

    /// `true` when the range is non-empty (`start < end`).
    pub fn is_valid(&self) -> bool {
        self.start_unix_ms < self.end_unix_ms
    }

    pub fn duration_ms(&self) -> i64 {
        self.end_unix_ms.saturating_sub(self.start_unix_ms)
    }

    pub fn contains(&self, ts_unix_ms: UnixMs) -> bool {
        ts_unix_ms >= self.start_unix_ms && ts_unix_ms < self.end_unix_ms
    }
}

/// Time-series history request: a range plus the maximum number of points
/// the client wants back (the agent downsamples with LTTB to fit).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "query/"))]
pub struct HistoryQuery {
    pub range: TimeRange,
    pub max_points: u32,
}

impl HistoryQuery {
    pub const fn new(range: TimeRange, max_points: u32) -> Self {
        Self { range, max_points }
    }

    /// `max_points` with `0` mapped to [`DEFAULT_MAX_POINTS`] and the result
    /// clamped to `2..=MAX_POINTS_LIMIT` (LTTB needs at least two points).
    pub fn effective_max_points(&self) -> u32 {
        let requested = if self.max_points == 0 {
            DEFAULT_MAX_POINTS
        } else {
            self.max_points
        };
        requested.clamp(2, MAX_POINTS_LIMIT)
    }
}

/// Event/row list request: a range plus a row limit (newest first).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "query/"))]
pub struct EventQuery {
    pub range: TimeRange,
    pub limit: u32,
}

impl EventQuery {
    pub const fn new(range: TimeRange, limit: u32) -> Self {
        Self { range, limit }
    }

    /// `limit` clamped to `1..=MAX_EVENTS_LIMIT`.
    pub fn effective_limit(&self) -> u32 {
        self.limit.clamp(1, MAX_EVENTS_LIMIT)
    }
}

/// One (possibly downsampled) time-series point.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "query/"))]
pub struct SeriesPoint {
    pub ts_unix_ms: UnixMs,
    pub value: f64,
}

#[cfg(test)]
pub(crate) mod test_support {
    use serde::de::DeserializeOwned;
    use serde::Serialize;

    use crate::codec::FrameCodec;

    /// Encodes and decodes `value` through the IPC codec and asserts equality.
    pub(crate) fn assert_round_trip<T>(value: &T)
    where
        T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug,
    {
        let bytes = FrameCodec::encode(value).expect("encode");
        let decoded: T = FrameCodec::decode(&bytes).expect("decode");
        assert_eq!(&decoded, value);
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::assert_round_trip;
    use super::*;

    #[test]
    fn history_query_clamps_points() {
        let range = TimeRange::new(0, 1_000);
        assert_eq!(
            HistoryQuery::new(range, 0).effective_max_points(),
            DEFAULT_MAX_POINTS
        );
        assert_eq!(HistoryQuery::new(range, 1).effective_max_points(), 2);
        assert_eq!(
            HistoryQuery::new(range, u32::MAX).effective_max_points(),
            MAX_POINTS_LIMIT
        );
    }

    #[test]
    fn time_range_is_half_open() {
        let range = TimeRange::new(10, 20);
        assert!(range.is_valid());
        assert!(range.contains(10));
        assert!(!range.contains(20));
        assert_eq!(range.duration_ms(), 10);
        assert!(!TimeRange::new(5, 5).is_valid());
    }

    #[test]
    fn query_types_round_trip() {
        let range = TimeRange::new(1, 2);
        assert_round_trip(&HistoryQuery::new(range, 100));
        assert_round_trip(&EventQuery::new(range, 50));
        assert_round_trip(&SeriesPoint {
            ts_unix_ms: 3,
            value: 4.5,
        });
    }
}
