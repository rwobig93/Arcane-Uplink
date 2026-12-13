//! [`Settle`]: waits for a burst of change signals to go quiet before a scan,
//! so an updater that deletes and re-creates an uninstall entry is seen
//! after it finishes rather than in the gap.

use std::future::Future;
use std::time::Duration;

use tokio::time::Instant;

/// Quiet period after the last signal.
pub const SETTLE_QUIET: Duration = Duration::from_secs(3);
/// Upper bound from the first signal, so continuous churn still scans.
pub const SETTLE_MAX: Duration = Duration::from_secs(30);

/// Debounce for change signals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settle {
    quiet: Duration,
    max: Duration,
}

impl Default for Settle {
    fn default() -> Self {
        Self::new(SETTLE_QUIET, SETTLE_MAX)
    }
}

impl Settle {
    pub const fn new(quiet: Duration, max: Duration) -> Self {
        Self { quiet, max }
    }

    /// When to stop waiting: `quiet` after the last signal, but no later
    /// than `max` after the first.
    pub fn next_deadline(&self, last_signal: Instant, first_signal: Instant) -> Instant {
        (last_signal + self.quiet).min(first_signal + self.max)
    }

    /// Call right after the first signal arrived. `next_signal` returns a
    /// future that completes on the next change signal; every one extends
    /// the wait up to [`Self::next_deadline`].
    pub async fn wait<F, Fut>(&self, mut next_signal: F)
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = ()>,
    {
        let first = Instant::now();
        let mut last = first;
        loop {
            let deadline = self.next_deadline(last, first);
            tokio::select! {
                biased;
                _ = tokio::time::sleep_until(deadline) => return,
                _ = next_signal() => last = Instant::now(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tokio::sync::Notify;

    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn deadline_is_quiet_after_the_last_signal_capped_by_max() {
        let settle = Settle::default();
        let t0 = Instant::now();
        assert_eq!(settle.next_deadline(t0, t0), t0 + 3 * SECOND);
        assert_eq!(settle.next_deadline(t0 + 2 * SECOND, t0), t0 + 5 * SECOND);
        assert_eq!(settle.next_deadline(t0 + 29 * SECOND, t0), t0 + 30 * SECOND);
    }

    async fn signal_at(notify: Arc<Notify>, offsets: Vec<Duration>) {
        let start = Instant::now();
        for offset in offsets {
            tokio::time::sleep_until(start + offset).await;
            notify.notify_one();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_single_signal_waits_the_quiet_period() {
        let notify = Arc::new(Notify::new());
        let start = Instant::now();
        Settle::default().wait(|| notify.notified()).await;
        assert_eq!(start.elapsed(), 3 * SECOND);
    }

    #[tokio::test(start_paused = true)]
    async fn signals_at_one_and_two_seconds_end_at_five() {
        let notify = Arc::new(Notify::new());
        let start = Instant::now();
        tokio::spawn(signal_at(notify.clone(), vec![SECOND, 2 * SECOND]));
        Settle::default().wait(|| notify.notified()).await;
        assert_eq!(start.elapsed(), 5 * SECOND);
    }

    #[tokio::test(start_paused = true)]
    async fn continuous_signals_stop_at_the_maximum() {
        let notify = Arc::new(Notify::new());
        let start = Instant::now();
        let every_second = (1..=60).map(|s| s * SECOND).collect();
        let feeder = tokio::spawn(signal_at(notify.clone(), every_second));
        Settle::default().wait(|| notify.notified()).await;
        assert_eq!(start.elapsed(), 30 * SECOND);
        feeder.abort();
    }
}
