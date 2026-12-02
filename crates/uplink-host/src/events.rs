//! The seam between host logic and the UI framework: the host emits
//! [`HostEvent`]s through a [`HostEvents`] sink and the UI drains them.

use serde_json::Value;
use tokio::sync::mpsc;
use uplink_proto::agent::AgentStatus;
use uplink_proto::client::ConnectionStatus;

/// Everything the host pushes toward the UI.
#[derive(Debug, Clone, PartialEq)]
pub enum HostEvent {
    Connection(ConnectionStatus),
    Agent(AgentStatus),
    /// Where pillar calls are currently served: the agent or the in-process fallback.
    PillarMode {
        agent: bool,
    },
    /// One event of a pillar subscription, keyed by the subscription id.
    Pillar {
        subscription: u64,
        data: Value,
    },
    /// Widget feed broadcast (serialised feed payload).
    WidgetFeed(Value),
    /// The agent started an update install; the app must exit cleanly.
    ExitForUpdate,
}

/// Sink the host emits into. Implementations must never block.
pub trait HostEvents: Send + Sync + 'static {
    fn emit(&self, event: HostEvent);
}

/// [`HostEvents`] backed by an unbounded tokio channel.
#[derive(Debug, Clone)]
pub struct ChannelEvents {
    tx: mpsc::UnboundedSender<HostEvent>,
}

impl ChannelEvents {
    pub fn new() -> (Self, mpsc::UnboundedReceiver<HostEvent>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Self { tx }, rx)
    }
}

impl HostEvents for ChannelEvents {
    fn emit(&self, event: HostEvent) {
        // A closed receiver means the UI is shutting down; dropping is correct.
        let _ = self.tx.send(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_delivers_events_in_order() {
        let (events, mut rx) = ChannelEvents::new();
        events.emit(HostEvent::PillarMode { agent: true });
        events.emit(HostEvent::Pillar {
            subscription: 7,
            data: Value::Null,
        });
        events.emit(HostEvent::ExitForUpdate);

        assert_eq!(rx.try_recv(), Ok(HostEvent::PillarMode { agent: true }));
        assert_eq!(
            rx.try_recv(),
            Ok(HostEvent::Pillar {
                subscription: 7,
                data: Value::Null
            })
        );
        assert_eq!(rx.try_recv(), Ok(HostEvent::ExitForUpdate));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn emit_after_receiver_dropped_does_not_panic() {
        let (events, rx) = ChannelEvents::new();
        drop(rx);
        events.emit(HostEvent::ExitForUpdate);
    }
}
