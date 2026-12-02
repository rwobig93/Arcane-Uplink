//! Fan-out of pillar subscription events to features.
//!
//! Features open subscriptions through `ctx.host.subscribe(OWNER, ..)`, remember the returned id
//! and return [`PillarBus::subscription_for`] with the same owner from their own `subscription`
//! function, mapping it into their `Message`. The shell publishes each event to the owner that
//! opened its subscription, so only that feature is woken; the feature still matches the id.
//!
//! A consumer that falls behind loses messages. It is told through a [`PillarEvent::resync`]
//! event, which carries no real subscription id, so it can reload what it would have missed.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, PoisonError};

use iced::futures::stream::{self, Stream};
use iced::Subscription;
use serde_json::Value;
use tokio::sync::broadcast::{self, error::RecvError};

const CAPACITY: usize = 1024;

/// One serialised `PillarMessage` of a subscription.
#[derive(Debug, Clone, PartialEq)]
pub struct PillarEvent {
    pub subscription: u64,
    pub data: Value,
}

/// Subscription id of the synthetic event published after a lag; the host never issues it.
const RESYNC_SUBSCRIPTION: u64 = u64::MAX;

impl PillarEvent {
    /// Reports that messages of the owner's subscriptions were lost.
    pub fn resync() -> Self {
        Self {
            subscription: RESYNC_SUBSCRIPTION,
            data: Value::Null,
        }
    }

    pub fn is_resync(&self) -> bool {
        self.subscription == RESYNC_SUBSCRIPTION
    }
}

type Channels = Mutex<HashMap<&'static str, broadcast::Sender<PillarEvent>>>;

#[derive(Debug, Clone, Default)]
pub struct PillarBus {
    channels: Arc<Channels>,
}

/// Identity of one owner's stream on one bus.
#[derive(Debug, Clone)]
struct OwnerStream {
    bus: PillarBus,
    owner: &'static str,
}

impl Hash for OwnerStream {
    fn hash<H: Hasher>(&self, state: &mut H) {
        Arc::as_ptr(&self.bus.channels).hash(state);
        self.owner.hash(state);
    }
}

impl PillarBus {
    pub fn new() -> Self {
        Self::default()
    }

    fn sender(&self, owner: &str) -> Option<broadcast::Sender<PillarEvent>> {
        self.channels
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(owner)
            .cloned()
    }

    fn sender_or_insert(&self, owner: &'static str) -> broadcast::Sender<PillarEvent> {
        self.channels
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(owner)
            .or_insert_with(|| broadcast::channel(CAPACITY).0)
            .clone()
    }

    /// Delivers `event` to the feature registered under `owner`, the owner string its
    /// subscription was opened with.
    pub fn publish(&self, owner: &str, event: PillarEvent) {
        // No receiver just means that feature is not listening yet.
        if let Some(sender) = self.sender(owner) {
            let _ = sender.send(event);
        }
    }

    /// Events of subscriptions opened by `owner`, published after the subscription starts. Keep
    /// it in the returned subscription set unconditionally so events right after `subscribe`
    /// are not missed.
    pub fn subscription_for(&self, owner: &'static str) -> Subscription<PillarEvent> {
        Subscription::run_with(
            OwnerStream {
                bus: self.clone(),
                owner,
            },
            events,
        )
    }
}

fn events(stream: &OwnerStream) -> impl Stream<Item = PillarEvent> {
    stream::unfold(
        stream.bus.sender_or_insert(stream.owner).subscribe(),
        |mut rx| async move {
            match rx.recv().await {
                Ok(event) => Some((event, rx)),
                // Messages were dropped; the consumer decides what to reload.
                Err(RecvError::Lagged(_)) => Some((PillarEvent::resync(), rx)),
                Err(RecvError::Closed) => None,
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(subscription: u64) -> PillarEvent {
        PillarEvent {
            subscription,
            data: Value::Null,
        }
    }

    #[tokio::test]
    async fn owner_receives_its_events_only() {
        let bus = PillarBus::new();
        let mut network = bus.sender_or_insert("network").subscribe();
        let mut alerts = bus.sender_or_insert("alerts").subscribe();
        bus.publish("network", event(3));
        assert_eq!(network.recv().await.unwrap().subscription, 3);
        assert!(alerts.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_lagging_receiver_is_told_to_resync() {
        let bus = PillarBus::new();
        let mut rx = bus.sender_or_insert("slow").subscribe();
        for id in 0..(CAPACITY as u64 + 8) {
            bus.publish("slow", event(id));
        }
        assert!(matches!(rx.recv().await, Err(RecvError::Lagged(_))));
        assert!(PillarEvent::resync().is_resync());
        assert!(!event(3).is_resync());
    }

    #[test]
    fn publish_without_receivers_is_fine() {
        let bus = PillarBus::new();
        bus.publish("nobody", event(1));
        let _ = bus.sender_or_insert("idle");
        bus.publish("idle", event(2));
    }

    #[test]
    fn streams_hash_per_owner() {
        let bus = PillarBus::new();
        let hash = |stream: &OwnerStream| {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            stream.hash(&mut hasher);
            hasher.finish()
        };
        let stream = |bus: &PillarBus, owner| OwnerStream {
            bus: bus.clone(),
            owner,
        };
        assert_eq!(hash(&stream(&bus, "a")), hash(&stream(&bus.clone(), "a")));
        assert_ne!(hash(&stream(&bus, "a")), hash(&stream(&bus, "b")));
        assert_ne!(
            hash(&stream(&bus, "a")),
            hash(&stream(&PillarBus::new(), "a"))
        );
    }
}
