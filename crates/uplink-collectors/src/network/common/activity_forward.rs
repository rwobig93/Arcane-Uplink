//! Per-subscriber forwarding of the activity broadcast. A subscriber that
//! falls behind loses events; the loss is counted for the health note and the
//! subscriber is re-sent the current capabilities, because a lost
//! `CapabilitiesChanged` would otherwise leave it with stale state.

use std::time::Instant;

use tokio::sync::{broadcast, mpsc};
use uplink_proto::network::{Event, NetworkCapabilities};

use crate::health_window::{WindowedTally, HEALTH_WINDOW_MINUTES};

/// Events dropped from lagging activity subscribers within the health window.
#[derive(Debug, Default)]
pub struct ActivityLag {
    lost: WindowedTally,
}

impl ActivityLag {
    pub fn record(&self, skipped: u64) {
        self.lost.add(skipped);
    }

    /// Health note while events were lost within the window.
    pub fn note(&self, now: Instant) -> Option<String> {
        let lost = self.lost.recent(now);
        (lost > 0).then(|| {
            format!(
                "activity events dropped for slow subscribers in the last {HEALTH_WINDOW_MINUTES} minutes: {lost}"
            )
        })
    }
}

/// Forwards `events` to `tx` until either side closes. After a lag the
/// capabilities from `capabilities` are sent ahead of the next event.
pub async fn forward_activity(
    mut events: broadcast::Receiver<Event>,
    tx: mpsc::Sender<Event>,
    lag: &ActivityLag,
    capabilities: impl Fn() -> NetworkCapabilities,
) {
    loop {
        tokio::select! {
            _ = tx.closed() => break,
            received = events.recv() => match received {
                Ok(event) => {
                    if tx.send(event).await.is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    lag.record(skipped);
                    tracing::debug!(skipped, "network activity subscriber lagged");
                    let resend = Event::CapabilitiesChanged(capabilities());
                    if tx.send(resend).await.is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => break,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps(reason: &str) -> NetworkCapabilities {
        NetworkCapabilities::unavailable(reason)
    }

    #[tokio::test]
    async fn lag_is_counted_and_capabilities_are_resent() {
        let (events, rx) = broadcast::channel(2);
        for i in 0..5 {
            events
                .send(Event::CapabilitiesChanged(caps(&format!("old {i}"))))
                .unwrap();
        }
        let (tx, mut out) = mpsc::channel(16);
        let lag = ActivityLag::default();
        let forwarding = forward_activity(rx, tx, &lag, || caps("current"));
        drop(events);
        forwarding.await;

        assert_eq!(lag.lost.total(), 3);
        let note = lag.note(Instant::now()).expect("lag note");
        assert!(note.ends_with(": 3"), "{note}");
        let Some(Event::CapabilitiesChanged(first)) = out.recv().await else {
            panic!("expected re-sent capabilities");
        };
        assert_eq!(first, caps("current"));
    }

    #[tokio::test]
    async fn no_lag_means_no_note_and_no_resend() {
        let (events, rx) = broadcast::channel(8);
        events
            .send(Event::CapabilitiesChanged(caps("only")))
            .unwrap();
        let (tx, mut out) = mpsc::channel(16);
        let lag = ActivityLag::default();
        let forwarding = forward_activity(rx, tx, &lag, || caps("current"));
        drop(events);
        forwarding.await;

        assert!(lag.note(Instant::now()).is_none());
        let Some(Event::CapabilitiesChanged(first)) = out.recv().await else {
            panic!("expected the event");
        };
        assert_eq!(first, caps("only"));
        assert!(out.recv().await.is_none());
    }
}
