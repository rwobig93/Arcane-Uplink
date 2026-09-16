//! Probe volume bounds (security review finding F3).
//!
//! The agent probes from a privileged raw socket, so whatever a
//! `Configure`-tier caller can make it send, it sends with that privilege.
//! [`ProbeLimits`] bounds that volume in the engine - not in the UI - and an
//! out-of-range value is *refused* with `BadRequest` rather than silently
//! clamped, so a user who chose a number is told it was rejected instead of
//! quietly getting a different one.
//!
//! What item 5-2 already covered: a target that *carries a service check* has
//! its interval, timeout and condition count range-checked by
//! `CheckPlan::compile` through `uplink_core::net_guard`. A plain
//! ping-and-trace target was validated nowhere, and `ping_count`, `max_hops`
//! and the number of targets were unbounded for *every* target. These limits
//! cover all of them and reuse `net_guard`'s constants, so the two paths
//! cannot drift apart (`limits_agree_with_the_service_check_bounds`).
//!
//! Worst case under [`ProbeLimits::DEFAULT`]: one run is at most
//! `max_ping_count` echoes spaced [`PROBE_SPACING`] apart (60 packets over
//! 12 s) plus a trace of at most `max_hops * TraceOptions::probes_per_hop`
//! (192) packets, and at most `max_targets` targets can be configured at all.
//! How many runs may be in flight at once is
//! [`SchedulerConfig::max_concurrent`](super::scheduler::SchedulerConfig),
//! which already owned that bound - it is not restated here, so the two
//! cannot disagree.

use uplink_core::net_guard::{
    GuardError, MAX_INTERVAL_SECS, MAX_TIMEOUT_MS, MIN_INTERVAL_SECS, MIN_TIMEOUT_MS,
};
use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::reachability::Target;

/// How much traffic one target - and the pillar as a whole - may make the
/// agent send.
///
/// Carried by `EngineConfig`, so a test can tighten or relax a bound without
/// a second code path deciding what is allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbeLimits {
    /// Configured targets. Beyond this a *new* target is refused.
    pub max_targets: usize,
    pub min_interval_secs: u32,
    pub max_interval_secs: u32,
    pub min_timeout_ms: u32,
    pub max_timeout_ms: u32,
    /// Echoes in one ping series.
    pub max_ping_count: u32,
    pub max_hops: u8,
}

impl Default for ProbeLimits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl ProbeLimits {
    /// The shipped policy. The interval and timeout bounds are `net_guard`'s,
    /// so a target behaves the same whether or not it carries a service
    /// check.
    pub const DEFAULT: Self = Self {
        max_targets: 64,
        min_interval_secs: MIN_INTERVAL_SECS,
        max_interval_secs: MAX_INTERVAL_SECS,
        min_timeout_ms: MIN_TIMEOUT_MS,
        max_timeout_ms: MAX_TIMEOUT_MS,
        max_ping_count: 60,
        max_hops: 64,
    };

    /// Every bound one target must satisfy. Returns the first field that is
    /// out of range, so the message names exactly one thing to fix.
    pub fn validate(&self, target: &Target) -> Result<(), GuardError> {
        range(
            "ping_interval_secs",
            target.ping_interval_secs,
            self.min_interval_secs,
            self.max_interval_secs,
        )?;
        range(
            "trace_interval_secs",
            target.trace_interval_secs,
            self.min_interval_secs,
            self.max_interval_secs,
        )?;
        range(
            "timeout_ms",
            target.timeout_ms,
            self.min_timeout_ms,
            self.max_timeout_ms,
        )?;
        range("ping_count", target.ping_count, 1, self.max_ping_count)?;
        range(
            "max_hops",
            u32::from(target.max_hops),
            1,
            u32::from(self.max_hops),
        )?;
        Ok(())
    }

    /// Refuses a *new* target once the pillar is full. Replacing an existing
    /// one stays allowed, so a user sitting at the cap can still correct or
    /// disable a target.
    pub fn check_capacity(&self, configured: usize, is_new: bool) -> Result<(), GuardError> {
        if !is_new || configured < self.max_targets {
            return Ok(());
        }
        Err(GuardError::OutOfRange {
            field: "targets",
            value: configured as u64 + 1,
            min: 0,
            max: self.max_targets as u64,
        })
    }
}

fn range(field: &'static str, value: u32, min: u32, max: u32) -> Result<(), GuardError> {
    if (min..=max).contains(&value) {
        return Ok(());
    }
    Err(GuardError::OutOfRange {
        field,
        value: u64::from(value),
        min: u64::from(min),
        max: u64::from(max),
    })
}

/// `BadRequest`, so the UI can surface which field was refused instead of
/// discovering a silently different value later.
pub fn refused(err: GuardError) -> RemoteError {
    RemoteError::new(ErrorCode::BadRequest, err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_core::net_guard::{validate_interval_secs, validate_timeout_ms};

    /// The bounds a plain target is held to must be the ones a service-check
    /// target is already held to (item 5-2), or the same number would mean
    /// two different things depending on the target's type.
    #[test]
    fn limits_agree_with_the_service_check_bounds() {
        let limits = ProbeLimits::DEFAULT;
        for secs in [
            limits.min_interval_secs,
            limits.max_interval_secs,
            limits.min_interval_secs - 1,
            limits.max_interval_secs + 1,
        ] {
            let mut target = Target::new("t", "192.0.2.1");
            target.ping_interval_secs = secs;
            assert_eq!(
                limits.validate(&target).is_ok(),
                validate_interval_secs(secs).is_ok(),
                "interval {secs}"
            );
        }
        for ms in [
            limits.min_timeout_ms,
            limits.max_timeout_ms,
            limits.min_timeout_ms - 1,
            limits.max_timeout_ms + 1,
        ] {
            let mut target = Target::new("t", "192.0.2.1");
            target.timeout_ms = ms;
            assert_eq!(
                limits.validate(&target).is_ok(),
                validate_timeout_ms(ms).is_ok(),
                "timeout {ms}"
            );
        }
    }

    /// The plan defaults must sit inside the limits, or every new target
    /// would be refused out of the box.
    #[test]
    fn the_default_target_is_within_the_default_limits() {
        assert!(ProbeLimits::DEFAULT
            .validate(&Target::new("t", "192.0.2.1"))
            .is_ok());
    }

    #[test]
    fn capacity_refuses_new_targets_only() {
        let limits = ProbeLimits::DEFAULT;
        assert!(limits.check_capacity(limits.max_targets - 1, true).is_ok());
        assert!(limits.check_capacity(limits.max_targets, false).is_ok());
        assert!(limits.check_capacity(limits.max_targets, true).is_err());
    }
}
