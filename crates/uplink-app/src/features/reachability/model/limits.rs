//! Probe volume bounds the target form checks before a round trip.
//!
//! The agent's `ProbeLimits` (in `uplink-collectors`, which this crate does not link) is the
//! authority: it refuses an out-of-range target with `BadRequest` rather than clamping it. The
//! form mirrors the same bounds and the same rule - an out-of-range value is an error, never
//! silently adjusted - so the user learns about a refusal before saving. Interval and timeout
//! bounds come straight from `net_guard`, exactly as `ProbeLimits::DEFAULT` takes them.

use uplink_core::net_guard::{
    MAX_INTERVAL_SECS, MAX_TIMEOUT_MS, MIN_INTERVAL_SECS, MIN_TIMEOUT_MS,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbeBounds {
    pub max_targets: usize,
    pub min_interval_secs: u32,
    pub max_interval_secs: u32,
    pub min_timeout_ms: u32,
    pub max_timeout_ms: u32,
    pub max_ping_count: u32,
    pub max_hops: u8,
}

impl Default for ProbeBounds {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl ProbeBounds {
    /// Same values as `ProbeLimits::DEFAULT`.
    pub const DEFAULT: Self = Self {
        max_targets: 64,
        min_interval_secs: MIN_INTERVAL_SECS,
        max_interval_secs: MAX_INTERVAL_SECS,
        min_timeout_ms: MIN_TIMEOUT_MS,
        max_timeout_ms: MAX_TIMEOUT_MS,
        max_ping_count: 60,
        max_hops: 64,
    };

    /// Refuses a new target once `configured` reaches the cap; editing an existing one stays
    /// allowed so a user at the cap can still correct or disable a target.
    pub fn capacity_error(&self, configured: usize, is_new: bool) -> Option<String> {
        (is_new && configured >= self.max_targets).then(|| {
            format!(
                "At most {} targets can be configured; remove one first",
                self.max_targets
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capacity_refuses_new_targets_only() {
        let bounds = ProbeBounds::DEFAULT;
        assert!(bounds
            .capacity_error(bounds.max_targets - 1, true)
            .is_none());
        assert!(bounds.capacity_error(bounds.max_targets, false).is_none());
        assert!(bounds.capacity_error(bounds.max_targets, true).is_some());
    }

    #[test]
    fn the_new_target_defaults_sit_inside_the_bounds() {
        let bounds = ProbeBounds::DEFAULT;
        assert!((bounds.min_interval_secs..=bounds.max_interval_secs).contains(&60));
        assert!((bounds.min_interval_secs..=bounds.max_interval_secs).contains(&300));
        assert!((bounds.min_timeout_ms..=bounds.max_timeout_ms).contains(&1_000));
        assert!(10 <= bounds.max_ping_count);
        assert!(30 <= bounds.max_hops);
    }
}
