//! Windowed store-write health for the network pumps: turns the lifetime
//! counters of a [`PersistReport`] into health notes that only cover the
//! trailing [`HEALTH_WINDOW`], so a past stall does not keep the collector
//! degraded.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::persist_queue::PersistReport;

/// Length of the window over which loss and persistence counters count
/// towards health.
pub const HEALTH_WINDOW: Duration = Duration::from_secs(10 * 60);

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
        self.samples.push_back((now, total));
        // Keep the newest sample at or before the window start as the baseline.
        while self.samples.len() > 1 && now.duration_since(self.samples[1].0) >= window {
            self.samples.pop_front();
        }
        let baseline = self.samples.front().map_or(total, |&(_, value)| value);
        total.saturating_sub(baseline)
    }
}

/// Lifetime store-write totals read at one point in time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PersistTotals {
    pub persist_errors: u64,
    pub deferrals: u64,
    pub dropped_rows: u64,
}

impl PersistTotals {
    pub fn read(report: &PersistReport) -> Self {
        Self {
            persist_errors: report.persist_errors(),
            deferrals: report.deferrals(),
            dropped_rows: report.dropped_rows(),
        }
    }
}

/// Store-write counts within the trailing window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PersistHealthCounts {
    pub persist_errors: u64,
    pub deferrals: u64,
    pub dropped_rows: u64,
}

impl PersistHealthCounts {
    pub fn any(&self) -> bool {
        self.persist_errors > 0 || self.deferrals > 0 || self.dropped_rows > 0
    }

    /// Health notes for the counters that grew within the window.
    pub fn notes(&self, last_error: Option<&str>, window: Duration) -> Vec<String> {
        let minutes = window.as_secs() / 60;
        let mut notes = Vec::new();
        if self.persist_errors > 0 {
            notes.push(format!(
                "persistence errors in the last {minutes} min: {} (last: {})",
                self.persist_errors,
                last_error.unwrap_or("")
            ));
        }
        if self.deferrals > 0 {
            notes.push(format!(
                "persistence backlog: {} writes deferred in the last {minutes} min",
                self.deferrals
            ));
        }
        if self.dropped_rows > 0 {
            notes.push(format!(
                "persistence backlog: {} rows dropped in the last {minutes} min",
                self.dropped_rows
            ));
        }
        notes
    }
}

/// Tracks a persist queue's errors, deferrals and dropped held rows over
/// [`HEALTH_WINDOW`].
#[derive(Debug)]
pub struct PersistHealth {
    window: Duration,
    errors: WindowedCounter,
    deferrals: WindowedCounter,
    dropped_rows: WindowedCounter,
    last_warn: Option<Instant>,
}

impl PersistHealth {
    /// Counts from `baseline` on (zero for a freshly spawned queue).
    pub fn new(now: Instant, baseline: PersistTotals) -> Self {
        Self::with_window(now, baseline, HEALTH_WINDOW)
    }

    pub fn with_window(now: Instant, baseline: PersistTotals, window: Duration) -> Self {
        Self {
            window,
            errors: WindowedCounter::new(now, baseline.persist_errors),
            deferrals: WindowedCounter::new(now, baseline.deferrals),
            dropped_rows: WindowedCounter::new(now, baseline.dropped_rows),
            last_warn: None,
        }
    }

    /// Records the current totals and returns the counts within the window.
    /// Logs a warning at most once per window while problems continue.
    pub fn observe(&mut self, now: Instant, totals: PersistTotals) -> PersistHealthCounts {
        let counts = PersistHealthCounts {
            persist_errors: self.errors.observe(now, totals.persist_errors, self.window),
            deferrals: self.deferrals.observe(now, totals.deferrals, self.window),
            dropped_rows: self
                .dropped_rows
                .observe(now, totals.dropped_rows, self.window),
        };
        let due = self
            .last_warn
            .is_none_or(|at| now.duration_since(at) >= self.window);
        if counts.any() && due {
            self.last_warn = Some(now);
            tracing::warn!(
                window_secs = self.window.as_secs(),
                persist_errors = counts.persist_errors,
                deferrals = counts.deferrals,
                dropped_rows = counts.dropped_rows,
                persist_errors_total = totals.persist_errors,
                deferrals_total = totals.deferrals,
                dropped_rows_total = totals.dropped_rows,
                "network store writes failing or backlogged within the window"
            );
        }
        counts
    }

    /// Reads `report`, records it and returns the health notes for the window.
    pub fn notes(&mut self, now: Instant, report: &PersistReport) -> Vec<String> {
        self.observe(now, PersistTotals::read(report))
            .notes(report.last_error().as_deref(), self.window)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn totals(persist_errors: u64, deferrals: u64) -> PersistTotals {
        PersistTotals {
            persist_errors,
            deferrals,
            dropped_rows: 0,
        }
    }

    #[test]
    fn errors_deferrals_and_dropped_rows_in_the_window_become_notes() {
        let start = Instant::now();
        let mut health = PersistHealth::new(start, PersistTotals::default());
        let counts = health.observe(
            start + Duration::from_secs(5),
            PersistTotals {
                dropped_rows: 120,
                ..totals(2, 7)
            },
        );
        assert_eq!(
            counts.notes(Some("disk full"), HEALTH_WINDOW),
            vec![
                "persistence errors in the last 10 min: 2 (last: disk full)",
                "persistence backlog: 7 writes deferred in the last 10 min",
                "persistence backlog: 120 rows dropped in the last 10 min",
            ]
        );
    }

    #[test]
    fn notes_clear_once_the_window_passes_quietly() {
        let start = Instant::now();
        let mut health = PersistHealth::new(start, PersistTotals::default());
        let busy = PersistTotals {
            dropped_rows: 5,
            ..totals(1, 3)
        };
        assert!(health.observe(start + Duration::from_secs(1), busy).any());
        let later = health.observe(start + Duration::from_secs(700), busy);
        assert_eq!(later, PersistHealthCounts::default());
        assert!(later.notes(Some("x"), HEALTH_WINDOW).is_empty());
    }

    #[test]
    fn baseline_is_not_counted() {
        let start = Instant::now();
        let mut health = PersistHealth::new(start, totals(4, 9));
        let counts = health.observe(start + Duration::from_secs(1), totals(5, 9));
        assert_eq!(
            counts,
            PersistHealthCounts {
                persist_errors: 1,
                ..PersistHealthCounts::default()
            }
        );
    }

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
}
