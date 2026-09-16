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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn now_is_monotonic_enough_for_ordering() {
        let first = now();
        let second = now();
        assert!(second >= first);
    }
}
