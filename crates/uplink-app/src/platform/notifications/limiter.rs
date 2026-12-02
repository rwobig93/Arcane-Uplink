//! Burst limiting: at most `limit` toasts per window, the rest collapse into one summary.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

pub const BURST_LIMIT: usize = 5;
pub const BURST_WINDOW: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    Show,
    Suppressed,
}

#[derive(Debug)]
pub struct BurstLimiter {
    limit: usize,
    window: Duration,
    shown: VecDeque<Instant>,
    suppressed: u32,
}

impl Default for BurstLimiter {
    fn default() -> Self {
        Self::new(BURST_LIMIT, BURST_WINDOW)
    }
}

impl BurstLimiter {
    pub fn new(limit: usize, window: Duration) -> Self {
        Self {
            limit,
            window,
            shown: VecDeque::new(),
            suppressed: 0,
        }
    }

    pub fn admit(&mut self, now: Instant) -> Admission {
        self.expire(now);
        if self.shown.len() < self.limit {
            self.shown.push_back(now);
            Admission::Show
        } else {
            self.suppressed += 1;
            Admission::Suppressed
        }
    }

    /// Whether suppressed toasts still await a summary.
    pub fn has_pending(&self) -> bool {
        self.suppressed > 0
    }

    /// The number of suppressed toasts once the window has room again; resets the count and
    /// books the summary toast itself against the window.
    pub fn take_summary(&mut self, now: Instant) -> Option<u32> {
        self.expire(now);
        if self.suppressed == 0 || self.shown.len() >= self.limit {
            return None;
        }
        self.shown.push_back(now);
        Some(std::mem::take(&mut self.suppressed))
    }

    fn expire(&mut self, now: Instant) {
        while let Some(first) = self.shown.front() {
            if now.saturating_duration_since(*first) >= self.window {
                self.shown.pop_front();
            } else {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toasts_over_the_limit_are_suppressed() {
        let mut limiter = BurstLimiter::new(2, Duration::from_secs(10));
        let t0 = Instant::now();
        assert_eq!(limiter.admit(t0), Admission::Show);
        assert_eq!(limiter.admit(t0), Admission::Show);
        assert_eq!(limiter.admit(t0), Admission::Suppressed);
        assert_eq!(limiter.admit(t0), Admission::Suppressed);
        assert!(limiter.has_pending());
    }

    #[test]
    fn one_summary_is_emitted_after_the_window() {
        let mut limiter = BurstLimiter::new(2, Duration::from_secs(10));
        let t0 = Instant::now();
        for _ in 0..5 {
            limiter.admit(t0);
        }
        assert_eq!(limiter.take_summary(t0 + Duration::from_secs(5)), None);
        let later = t0 + Duration::from_secs(11);
        assert_eq!(limiter.take_summary(later), Some(3));
        assert_eq!(limiter.take_summary(later), None);
        assert!(!limiter.has_pending());
    }

    #[test]
    fn admission_resumes_after_the_window() {
        let mut limiter = BurstLimiter::new(1, Duration::from_secs(10));
        let t0 = Instant::now();
        assert_eq!(limiter.admit(t0), Admission::Show);
        assert_eq!(limiter.admit(t0), Admission::Suppressed);
        assert_eq!(limiter.admit(t0 + Duration::from_secs(10)), Admission::Show);
    }
}
