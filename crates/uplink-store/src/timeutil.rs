//! Conversions between [`uplink_core::time::Timestamp`] (the workspace-wide
//! `time::OffsetDateTime` alias) and the `i64` unix-millisecond integers
//! stored in SQLite columns. Millisecond integers are used on disk (rather
//! than storing `OffsetDateTime` directly) so range queries and index
//! comparisons stay simple integer comparisons.

use uplink_core::time::Timestamp;

/// Converts a [`Timestamp`] to milliseconds since the Unix epoch, saturating
/// rather than panicking on the (practically unreachable) out-of-range case.
pub fn to_unix_ms(ts: Timestamp) -> i64 {
    let nanos = ts.unix_timestamp_nanos();
    (nanos / 1_000_000).clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

/// Converts milliseconds since the Unix epoch back to a [`Timestamp`].
pub fn from_unix_ms(ms: i64) -> Timestamp {
    Timestamp::from_unix_timestamp_nanos(ms as i128 * 1_000_000)
        .expect("unix ms within Timestamp's representable range")
}

/// Like [`from_unix_ms`], but clamps out-of-range values (e.g. client
/// supplied query bounds) to the earliest/latest representable instant.
pub fn from_unix_ms_saturating(ms: i64) -> Timestamp {
    Timestamp::from_unix_timestamp_nanos(ms as i128 * 1_000_000).unwrap_or_else(|_| {
        if ms < 0 {
            time::PrimitiveDateTime::MIN.assume_utc()
        } else {
            time::PrimitiveDateTime::MAX.assume_utc()
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_through_unix_ms() {
        // Truncate to millisecond precision first (the on-disk
        // representation is milliseconds), so round-tripping doesn't lose
        // sub-millisecond precision `now()` may carry.
        let ts: Timestamp = from_unix_ms(to_unix_ms(uplink_core::time::now()));
        let ms = to_unix_ms(ts);
        let back = from_unix_ms(ms);
        assert_eq!(ts, back);
    }
}
