//! Bridges from background channels into iced subscriptions.

use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, PoisonError};

use std::pin::Pin;

use iced::futures::stream::{self, Stream, StreamExt};
use iced::Subscription;
use tokio::sync::mpsc::UnboundedReceiver;
use uplink_host::events::{ChannelEvents, HostEvent, HostEventReceiver, HostEvents};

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
    pub slot: ReceiverSlot<Vec<HostEvent>>,
}

/// Largest number of host events delivered as one update.
const MAX_BATCH: usize = 256;

/// A channel that can be waited on for one item and then drained of whatever else is ready.
trait BatchSource: Send + 'static {
    type Item: Send + 'static;
    fn recv(&mut self) -> impl std::future::Future<Output = Option<Self::Item>> + Send;
    fn try_recv(&mut self) -> Option<Self::Item>;
}

impl<T: Send + 'static> BatchSource for UnboundedReceiver<T> {
    type Item = T;
    fn recv(&mut self) -> impl std::future::Future<Output = Option<T>> + Send {
        UnboundedReceiver::recv(self)
    }
    fn try_recv(&mut self) -> Option<T> {
        UnboundedReceiver::try_recv(self).ok()
    }
}

impl BatchSource for HostEventReceiver {
    type Item = HostEvent;
    fn recv(&mut self) -> impl std::future::Future<Output = Option<HostEvent>> + Send {
        HostEventReceiver::recv(self)
    }
    fn try_recv(&mut self) -> Option<HostEvent> {
        HostEventReceiver::try_recv(self)
    }
}

/// Groups whatever the receiver already holds into one ordered batch, so a burst costs one
/// update and one redraw instead of one per event.
fn batched<S: BatchSource>(source: S) -> impl Stream<Item = Vec<S::Item>> + Send {
    stream::unfold(source, |mut source| async move {
        let first = source.recv().await?;
        let mut batch = vec![first];
        while batch.len() < MAX_BATCH {
            let Some(next) = source.try_recv() else { break };
            batch.push(next);
        }
        Some((batch, source))
    })
}

impl HostBridge {
    pub fn new() -> Self {
        let (events, receiver) = ChannelEvents::new();
        Self {
            events: Arc::new(events),
            slot: ReceiverSlot::from_stream(batched(receiver)),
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

    #[test]
    fn a_burst_is_one_ordered_batch() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<u32>();
        for n in 0..10 {
            tx.send(n).unwrap();
        }
        let mut stream = Box::pin(batched(rx));
        let first = runtime.block_on(stream.next()).unwrap();
        assert_eq!(first, (0..10).collect::<Vec<_>>());
        tx.send(10).unwrap();
        drop(tx);
        assert_eq!(runtime.block_on(stream.next()), Some(vec![10]));
        assert_eq!(runtime.block_on(stream.next()), None);
    }

    #[test]
    fn oversized_bursts_split_at_the_cap() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<usize>();
        for n in 0..MAX_BATCH + 3 {
            tx.send(n).unwrap();
        }
        drop(tx);
        let mut stream = Box::pin(batched(rx));
        assert_eq!(runtime.block_on(stream.next()).unwrap().len(), MAX_BATCH);
        assert_eq!(
            runtime.block_on(stream.next()),
            Some((MAX_BATCH..MAX_BATCH + 3).collect())
        );
    }
}
