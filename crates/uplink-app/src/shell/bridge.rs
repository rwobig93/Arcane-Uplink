//! Bridges from background channels into iced subscriptions.

use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, PoisonError};

use std::pin::Pin;

use iced::futures::stream::{self, Stream, StreamExt};
use iced::Subscription;
use tokio::sync::mpsc::UnboundedReceiver;
use uplink_host::events::{ChannelEvents, HostEvent, HostEvents};

type BoxedStream<T> = Pin<Box<dyn Stream<Item = T> + Send>>;

/// A receiver that can be handed to a subscription exactly once. Iced rebuilds subscriptions
/// from data on every evaluation, so the receiver lives behind a shared slot and the
/// subscription is identified by the slot's address.
pub struct ReceiverSlot<T> {
    inner: Arc<Mutex<Option<BoxedStream<T>>>>,
}

impl<T> Clone for ReceiverSlot<T> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<T> Hash for ReceiverSlot<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        Arc::as_ptr(&self.inner).hash(state);
    }
}

impl<T: Send + 'static> ReceiverSlot<T> {
    pub fn new(receiver: UnboundedReceiver<T>) -> Self {
        Self::from_stream(stream::unfold(receiver, |mut receiver| async move {
            let item = receiver.recv().await?;
            Some((item, receiver))
        }))
    }

    pub fn from_stream(source: impl Stream<Item = T> + Send + 'static) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Some(Box::pin(source)))),
        }
    }

    fn take(&self) -> Option<BoxedStream<T>> {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    /// Emits everything the channel delivers. The first subscription to run owns the receiver.
    pub fn subscription(&self) -> Subscription<T> {
        Subscription::run_with(self.clone(), drain::<T>)
    }
}

fn drain<T: Send + 'static>(slot: &ReceiverSlot<T>) -> impl Stream<Item = T> {
    let receiver = slot.take();
    if receiver.is_none() {
        tracing::warn!("receiver slot already taken; this subscription will stay silent");
    }
    stream::iter(receiver).flatten()
}

/// The host side of the channel: hand [`HostBridge::events`] to `HostHandle::start` and
/// subscribe with [`HostBridge::slot`].
pub struct HostBridge {
    pub events: Arc<dyn HostEvents>,
    pub slot: ReceiverSlot<HostEvent>,
}

impl HostBridge {
    pub fn new() -> Self {
        let (events, receiver) = ChannelEvents::new();
        Self {
            events: Arc::new(events),
            slot: ReceiverSlot::from_stream(stream::unfold(receiver, |mut receiver| async move {
                let event = receiver.recv().await?;
                Some((event, receiver))
            })),
        }
    }
}

impl Default for HostBridge {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_hands_out_the_receiver_once() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<u8>();
        let slot = ReceiverSlot::new(rx);
        assert!(slot.take().is_some());
        assert!(slot.take().is_none());
        drop(tx);
    }
}
