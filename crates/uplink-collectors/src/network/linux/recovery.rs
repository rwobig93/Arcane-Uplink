//! Restart schedule for a flow or DNS source that stopped while running.

use std::time::{Duration, Instant};

use uplink_core::collector::RestartBackoff;

const FIRST_DELAY: Duration = Duration::from_secs(1);
const MAX_DELAY: Duration = Duration::from_secs(5 * 60);
/// A source that stayed up this long starts over at the shortest delay.
const BACKOFF_RESET_AFTER: Duration = Duration::from_secs(10 * 60);
/// A restarted source counts as faulted until it has run this long, so one
/// that keeps failing does not flap between healthy and degraded.
const SETTLE: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub struct SourceRecovery {
    backoff: RestartBackoff,
    retry_at: Option<Instant>,
    restarted_at: Option<Instant>,
}

impl Default for SourceRecovery {
    fn default() -> Self {
        Self {
            backoff: RestartBackoff::new(FIRST_DELAY, MAX_DELAY, BACKOFF_RESET_AFTER),
            retry_at: None,
            restarted_at: None,
        }
    }
}

impl SourceRecovery {
    /// The source stopped, or a restart attempt failed.
    pub fn stopped(&mut self, now: Instant) {
        let stable = self.backoff.stable_after();
        if self
            .restarted_at
            .take()
            .is_some_and(|at| now.saturating_duration_since(at) >= stable)
        {
            self.backoff.reset();
        }
        self.retry_at = Some(now + self.backoff.next_delay());
    }

    pub fn is_due(&self, now: Instant) -> bool {
        self.retry_at.is_some_and(|at| now >= at)
    }

    pub fn restarted(&mut self, now: Instant) {
        self.retry_at = None;
        self.restarted_at = Some(now);
    }

    pub fn is_faulted(&self, now: Instant) -> bool {
        self.retry_at.is_some()
            || self
                .restarted_at
                .is_some_and(|at| now.saturating_duration_since(at) < SETTLE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_failures_back_off_and_stay_faulted() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let mut recovery = SourceRecovery::default();
        assert!(!recovery.is_faulted(start));

        recovery.stopped(at(0));
        assert!(recovery.is_faulted(at(0)) && !recovery.is_due(at(0)));
        assert!(recovery.is_due(at(1)));
        recovery.restarted(at(1));
        assert!(recovery.is_faulted(at(10)) && !recovery.is_due(at(10)));

        recovery.stopped(at(10));
        assert!(!recovery.is_due(at(11)), "second delay is longer");
        assert!(recovery.is_due(at(12)));
        recovery.restarted(at(12));
        assert!(!recovery.is_faulted(at(12 + 30)));

        recovery.stopped(at(12 + 600));
        assert!(
            recovery.is_due(at(13 + 600)),
            "a stable run resets the delay"
        );
    }
}
