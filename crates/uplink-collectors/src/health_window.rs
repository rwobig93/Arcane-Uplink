//! Windowed health counters: problem counts that only cover the trailing
//! [`HEALTH_WINDOW`], so a past failure does not keep a component degraded
//! until restart, and that any number of pollers can read without consuming.
//!
//! - [`WindowedCounter`] - growth of an externally owned lifetime total over
//!   a trailing window (single owner, `&mut self`).
//! - [`WindowedTally`] - a shareable event count with a lock-free record
//!   path and a non-consuming windowed read.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Length of the window over which problem counters count towards health.
pub const HEALTH_WINDOW: Duration = Duration::from_secs(10 * 60);

/// [`HEALTH_WINDOW`] in whole minutes, for health text.
pub const HEALTH_WINDOW_MINUTES: u64 = HEALTH_WINDOW.as_secs() / 60;

/// Change of a monotonically growing total over a trailing window.
#[derive(Debug)]
pub struct WindowedCounter {
    samples: VecDeque<(Instant, u64)>,
}

impl WindowedCounter {
    pub fn new(now: Instant, baseline: u64) -> Self {
        Self {
            samples: VecDeque::from([(now, baseline)]),
        }
    }

    /// Records `total` and returns how much it grew within `window`. A total
    /// below the previous one (a counter reset) restarts the baseline.
    pub fn observe(&mut self, now: Instant, total: u64, window: Duration) -> u64 {
        if self.samples.back().is_some_and(|&(_, last)| total < last) {
            self.samples.clear();
        }
        // Concurrent pollers may arrive with slightly older instants; keep
        // the samples in time order.
        let now = self.samples.back().map_or(now, |&(at, _)| now.max(at));
        // A repeat of the last value adds nothing: the earliest sample of a
        // run of equal values yields the same baseline, so polling a quiet
        // counter does not grow the queue.
        if self.samples.back().is_none_or(|&(_, last)| total != last) {
            self.samples.push_back((now, total));
        }
        // Keep the newest sample at or before the window start as the baseline.
        while self.samples.len() > 1 && now.duration_since(self.samples[1].0) >= window {
            self.samples.pop_front();
        }
        let baseline = self.samples.front().map_or(total, |&(_, value)| value);
        total.saturating_sub(baseline)
    }
}

/// Count of events (drops, failures, skips) whose recent total any number of
/// readers can poll; reading never resets it.
///
/// Recording is lock-free. Reads attribute growth to the read that first sees
/// it, and report nothing once the latest event is older than the window, so
/// a gap between polls never stretches an old burst into a fresh one.
#[derive(Debug)]
pub struct WindowedTally {
    origin: Instant,
    window: Duration,
    total: AtomicU64,
    /// Milliseconds from `origin` to the latest record, plus one; zero means
    /// nothing was recorded yet.
    last_at: AtomicU64,
    seen: Mutex<WindowedCounter>,
}

impl Default for WindowedTally {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowedTally {
    /// Tally over [`HEALTH_WINDOW`].
    pub fn new() -> Self {
        Self::with_window(HEALTH_WINDOW)
    }

    pub fn with_window(window: Duration) -> Self {
        let origin = Instant::now();
        Self {
            origin,
            window,
            total: AtomicU64::new(0),
            last_at: AtomicU64::new(0),
            seen: Mutex::new(WindowedCounter::new(origin, 0)),
        }
    }

    pub fn window(&self) -> Duration {
        self.window
    }

    /// Counts one event now.
    pub fn record(&self) {
        self.add(1);
    }

    /// Counts `count` events now.
    pub fn add(&self, count: u64) {
        if count == 0 {
            return;
        }
        self.last_at.store(
            self.millis_since_origin(Instant::now()) + 1,
            Ordering::Relaxed,
        );
        // Release pairs with the Acquire in `recent`: a reader that sees the
        // new total also sees the time stored above.
        self.total.fetch_add(count, Ordering::Release);
    }

    /// Events counted since creation.
    pub fn total(&self) -> u64 {
        self.total.load(Ordering::Relaxed)
    }

    /// Events counted within the window ending at `now`. Never consumes: every
    /// caller sees the same count until the events age out of the window.
    pub fn recent(&self, now: Instant) -> u64 {
        let total = self.total.load(Ordering::Acquire);
        let last_at = self.last_at.load(Ordering::Relaxed);
        let grown = self
            .seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .observe(now, total, self.window);
        let Some(last_ms) = last_at.checked_sub(1) else {
            return grown;
        };
        let since_last =
            Duration::from_millis(self.millis_since_origin(now).saturating_sub(last_ms));
        match since_last >= self.window {
            true => 0,
            false => grown,
        }
    }

    fn millis_since_origin(&self, at: Instant) -> u64 {
        u64::try_from(at.saturating_duration_since(self.origin).as_millis()).unwrap_or(u64::MAX - 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counter_reset_restarts_the_baseline() {
        let start = Instant::now();
        let mut counter = WindowedCounter::new(start, 0);
        counter.observe(start + Duration::from_secs(1), 50, HEALTH_WINDOW);
        assert_eq!(
            counter.observe(start + Duration::from_secs(2), 0, HEALTH_WINDOW),
            0
        );
    }

    #[test]
    fn polling_a_quiet_counter_keeps_one_sample_per_change() {
        let start = Instant::now();
        let mut counter = WindowedCounter::new(start, 0);
        counter.observe(start + Duration::from_secs(1), 3, HEALTH_WINDOW);
        for second in 2..500 {
            assert_eq!(
                counter.observe(start + Duration::from_secs(second), 3, HEALTH_WINDOW),
                3
            );
        }
        assert_eq!(counter.samples.len(), 2);
        assert_eq!(
            counter.observe(start + Duration::from_secs(601), 3, HEALTH_WINDOW),
            0
        );
    }

    #[test]
    fn an_older_instant_from_a_concurrent_poller_keeps_samples_ordered() {
        let start = Instant::now();
        let mut counter = WindowedCounter::new(start, 0);
        counter.observe(start + Duration::from_secs(10), 1, HEALTH_WINDOW);
        assert_eq!(
            counter.observe(start + Duration::from_secs(5), 2, HEALTH_WINDOW),
            2
        );
        assert!(counter
            .samples
            .iter()
            .zip(counter.samples.iter().skip(1))
            .all(|(a, b)| a.0 <= b.0));
    }

    #[test]
    fn every_poller_sees_the_same_recent_count() {
        let tally = WindowedTally::new();
        tally.record();
        tally.add(2);
        let now = Instant::now();
        assert_eq!(tally.recent(now), 3);
        assert_eq!(tally.recent(now), 3, "a second poller still sees it");
        assert_eq!(tally.recent(now + Duration::from_secs(30)), 3);
        assert_eq!(tally.total(), 3);
    }

    #[test]
    fn recent_count_clears_once_the_window_passes() {
        let tally = WindowedTally::new();
        tally.record();
        let now = Instant::now();
        assert_eq!(tally.recent(now), 1);
        assert_eq!(tally.recent(now + HEALTH_WINDOW), 0);
        assert_eq!(tally.total(), 1);
    }

    #[test]
    fn an_event_nobody_polled_in_time_is_not_reported_as_recent() {
        let tally = WindowedTally::new();
        tally.record();
        let later = Instant::now() + HEALTH_WINDOW + Duration::from_secs(1);
        assert_eq!(tally.recent(later), 0);
    }

    #[test]
    fn a_new_event_after_recovery_counts_again() {
        let tally = WindowedTally::with_window(Duration::from_millis(40));
        tally.record();
        assert_eq!(tally.recent(Instant::now()), 1);
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(tally.recent(Instant::now()), 0);
        tally.record();
        assert_eq!(tally.recent(Instant::now()), 1);
        assert_eq!(tally.total(), 2);
    }

    #[test]
    fn nothing_recorded_reads_zero() {
        let tally = WindowedTally::default();
        assert_eq!(tally.recent(Instant::now()), 0);
        tally.add(0);
        assert_eq!(tally.recent(Instant::now()), 0);
    }
}
