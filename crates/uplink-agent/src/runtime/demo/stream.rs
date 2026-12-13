//! Event streams for the demo backends.

use std::time::Duration;

use tokio::sync::mpsc;

/// The smallest push interval, matching the real resources pillar.
const MIN_INTERVAL: Duration = Duration::from_millis(250);

/// A stream that stays open and never yields, for topics whose events the
/// demo data does not produce.
pub fn idle<E: Send + 'static>() -> mpsc::Receiver<E> {
    let (tx, rx) = mpsc::channel(1);
    tokio::spawn(async move { tx.closed().await });
    rx
}

/// A stream that yields `make()` every `interval_ms`, first immediately,
/// until the receiver is dropped.
pub fn periodic<E, F>(interval_ms: u32, mut make: F) -> mpsc::Receiver<E>
where
    E: Send + 'static,
    F: FnMut() -> E + Send + 'static,
{
    let (tx, rx) = mpsc::channel(4);
    let period = Duration::from_millis(u64::from(interval_ms)).max(MIN_INTERVAL);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(period);
        loop {
            tick.tick().await;
            if tx.send(make()).await.is_err() {
                break;
            }
        }
    });
    rx
}
