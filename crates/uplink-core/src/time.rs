//! Shared timestamp type used across every crate so collectors, storage and
//! IPC messages agree on a single representation.

/// Canonical timestamp type for the whole workspace. `time::OffsetDateTime` is
/// UTC-aware, `serde`-friendly (with the `serde` feature enabled on the
/// `time` crate) and avoids the leap-second ambiguity of raw `SystemTime`.
pub type Timestamp = time::OffsetDateTime;

/// Returns the current UTC timestamp. Centralised so tests can be written
/// against a single call site if a clock abstraction is introduced later.
pub fn now() -> Timestamp {
    Timestamp::now_utc()
}

/// Milliseconds since the Unix epoch from the system clock. Saturates at
/// `i64::MAX`; a clock set before the epoch yields a negative value.
pub fn now_unix_ms() -> i64 {
    i64::try_from(now().unix_timestamp_nanos() / 1_000_000).unwrap_or(i64::MAX)
}

/// Unsigned form of [`now_unix_ms`] for the UI age readouts, which keep their
/// receive times as `u64`. A pre-epoch clock reads as 0.
pub fn now_unix_ms_u64() -> u64 {
    u64::try_from(now_unix_ms()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn now_unix_ms_is_positive_and_non_decreasing() {
        let first: i64 = now_unix_ms();
        let second = now_unix_ms();
        assert!(first > 0);
        assert!(second >= first);
    }

    #[test]
    fn now_is_monotonic_enough_for_ordering() {
        let first = now();
        let second = now();
        assert!(second >= first);
    }
}
