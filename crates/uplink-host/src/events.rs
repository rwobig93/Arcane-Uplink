//! The seam between host logic and the UI framework: the host emits
//! [`HostEvent`]s through a [`HostEvents`] sink and the UI drains them.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::Notify;
use uplink_proto::agent::AgentStatus;
use uplink_proto::client::ConnectionStatus;

use crate::hostlog::host_log;

/// Everything the host pushes toward the UI.
#[derive(Debug, Clone, PartialEq)]
pub enum HostEvent {
    Connection(ConnectionStatus),
    Agent(AgentStatus),
    /// The agent never answered a change, so it may have been made; whatever
    /// shows the agent's state must read it again.
    ChangeUnconfirmed,
    /// Where pillar calls are currently served: the agent or the in-process fallback.
    PillarMode {
        agent: bool,
    },
    /// One event of a pillar subscription, keyed by the subscription id.
    Pillar {
        subscription: u64,
        data: Value,
    },
    /// Ordered events of a pillar subscription were dropped because the UI fell
    /// behind; the owner must reload whatever it would have missed.
    PillarLagged {
        subscription: u64,
    },
    /// The agent started an update install; the app must exit cleanly.
    ExitForUpdate,
}

/// Sink the host emits into. Implementations must never block.
pub trait HostEvents: Send + Sync + 'static {
    fn emit(&self, event: HostEvent);

    /// Emits a [`HostEvent::Pillar`] whose payload supersedes the previous one of the same
    /// subscription, so a sink may deliver only the latest of a burst.
    fn emit_snapshot(&self, subscription: u64, data: Value) {
        self.emit(HostEvent::Pillar { subscription, data });
    }
}

/// Queued events before further ordered pillar events are dropped and reported as lag.
pub const EVENT_QUEUE_CAPACITY: usize = 1024;

/// Minimum time between two queue-depth log lines.
const DEPTH_LOG_INTERVAL: Duration = Duration::from_secs(60);

enum Item {
    Event(HostEvent),
    /// Wake for the pending snapshot slot of one subscription.
    Snapshot(u64),
}

#[derive(Default)]
struct State {
    queue: VecDeque<Item>,
    snapshots: HashMap<u64, Value>,
    lagged: HashSet<u64>,
    dropped: u64,
    /// 0 below half capacity, 1 from half, 2 when full.
    depth_level: u8,
    last_depth_log: Option<Instant>,
}

struct Shared {
    capacity: usize,
    state: Mutex<State>,
    wake: Notify,
    senders: AtomicUsize,
    receiver_gone: AtomicBool,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Logs when the queue crosses half or full capacity, at most once per interval.
    fn note_depth(&self, state: &mut State) {
        let depth = state.queue.len();
        let level = if depth >= self.capacity {
            2
        } else if depth * 2 >= self.capacity {
            1
        } else {
            0
        };
        if level > state.depth_level {
            let due = state
                .last_depth_log
                .is_none_or(|at| at.elapsed() >= DEPTH_LOG_INTERVAL);
            if due {
                state.last_depth_log = Some(Instant::now());
                host_log!(
                    "events: queue at {depth}/{} ({} ordered event(s) dropped so far)",
                    self.capacity,
                    state.dropped
                );
            }
        }
        state.depth_level = level;
    }
}

/// [`HostEvents`] backed by a bounded queue. Snapshot emissions coalesce into one slot per
/// subscription; ordered pillar events that find the queue full are dropped and reported
/// once as [`HostEvent::PillarLagged`]. Connection, agent and lifecycle events are rare and
/// always queued.
pub struct ChannelEvents {
    shared: Arc<Shared>,
}

/// The consuming side of [`ChannelEvents`].
pub struct HostEventReceiver {
    shared: Arc<Shared>,
}

impl ChannelEvents {
    pub fn new() -> (Self, HostEventReceiver) {
        Self::with_capacity(EVENT_QUEUE_CAPACITY)
    }

    pub fn with_capacity(capacity: usize) -> (Self, HostEventReceiver) {
        let shared = Arc::new(Shared {
            capacity: capacity.max(1),
            state: Mutex::default(),
            wake: Notify::new(),
            senders: AtomicUsize::new(1),
            receiver_gone: AtomicBool::new(false),
        });
        (
            Self {
                shared: Arc::clone(&shared),
            },
            HostEventReceiver { shared },
        )
    }

    fn receiver_gone(&self) -> bool {
        self.shared.receiver_gone.load(Ordering::Acquire)
    }
}

impl Clone for ChannelEvents {
    fn clone(&self) -> Self {
        self.shared.senders.fetch_add(1, Ordering::Relaxed);
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl Drop for ChannelEvents {
    fn drop(&mut self) {
        if self.shared.senders.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.shared.wake.notify_one();
        }
    }
}

impl std::fmt::Debug for ChannelEvents {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChannelEvents").finish_non_exhaustive()
    }
}

impl HostEvents for ChannelEvents {
    fn emit(&self, event: HostEvent) {
        // A closed receiver means the UI is shutting down; dropping is correct.
        if self.receiver_gone() {
            return;
        }
        {
            let mut state = self.shared.state();
            if let HostEvent::Pillar { subscription, .. } = &event {
                let subscription = *subscription;
                if state.queue.len() >= self.shared.capacity {
                    state.dropped += 1;
                    state.lagged.insert(subscription);
                    self.shared.note_depth(&mut state);
                    return;
                }
                if state.lagged.remove(&subscription) {
                    state
                        .queue
                        .push_back(Item::Event(HostEvent::PillarLagged { subscription }));
                }
            }
            state.queue.push_back(Item::Event(event));
            self.shared.note_depth(&mut state);
        }
        self.shared.wake.notify_one();
    }

    fn emit_snapshot(&self, subscription: u64, data: Value) {
        if self.receiver_gone() {
            return;
        }
        {
            let mut state = self.shared.state();
            if state.snapshots.insert(subscription, data).is_none() {
                state.queue.push_back(Item::Snapshot(subscription));
                self.shared.note_depth(&mut state);
            }
        }
        self.shared.wake.notify_one();
    }
}

impl HostEventReceiver {
    /// The next event, or `None` once every sender is gone and the queue is drained.
    pub async fn recv(&mut self) -> Option<HostEvent> {
        loop {
            if let Some(event) = self.try_recv() {
                return Some(event);
            }
            if self.shared.senders.load(Ordering::Acquire) == 0 {
                return self.try_recv();
            }
            self.shared.wake.notified().await;
        }
    }

    pub fn try_recv(&mut self) -> Option<HostEvent> {
        let mut state = self.shared.state();
        let event = loop {
            match state.queue.pop_front()? {
                Item::Event(event) => break event,
                Item::Snapshot(subscription) => {
                    if let Some(data) = state.snapshots.remove(&subscription) {
                        break HostEvent::Pillar { subscription, data };
                    }
                }
            }
        };
        if !state.lagged.is_empty() && state.queue.len() < self.shared.capacity {
            let lagged: Vec<u64> = state.lagged.drain().collect();
            state.queue.extend(
                lagged
                    .into_iter()
                    .map(|subscription| Item::Event(HostEvent::PillarLagged { subscription })),
            );
        }
        self.shared.note_depth(&mut state);
        Some(event)
    }
}

impl Drop for HostEventReceiver {
    fn drop(&mut self) {
        self.shared.receiver_gone.store(true, Ordering::Release);
        let mut state = self.shared.state();
        state.queue.clear();
        state.snapshots.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pillar(subscription: u64, n: u64) -> HostEvent {
        HostEvent::Pillar {
            subscription,
            data: Value::from(n),
        }
    }

    #[test]
    fn channel_delivers_events_in_order() {
        let (events, mut rx) = ChannelEvents::new();
        events.emit(HostEvent::PillarMode { agent: true });
        events.emit(HostEvent::Pillar {
            subscription: 7,
            data: Value::Null,
        });
        events.emit(HostEvent::ExitForUpdate);

        assert_eq!(rx.try_recv(), Some(HostEvent::PillarMode { agent: true }));
        assert_eq!(
            rx.try_recv(),
            Some(HostEvent::Pillar {
                subscription: 7,
                data: Value::Null
            })
        );
        assert_eq!(rx.try_recv(), Some(HostEvent::ExitForUpdate));
        assert!(rx.try_recv().is_none());
    }

    #[test]
    fn emit_after_receiver_dropped_does_not_panic() {
        let (events, rx) = ChannelEvents::new();
        drop(rx);
        events.emit(HostEvent::ExitForUpdate);
        events.emit_snapshot(1, Value::Null);
    }

    #[test]
    fn snapshot_burst_coalesces_to_the_latest() {
        let (events, mut rx) = ChannelEvents::with_capacity(4);
        for n in 0..100 {
            events.emit_snapshot(1, Value::from(n));
        }
        events.emit_snapshot(2, Value::from(7));
        assert_eq!(rx.try_recv(), Some(pillar(1, 99)));
        assert_eq!(rx.try_recv(), Some(pillar(2, 7)));
        assert!(rx.try_recv().is_none());

        events.emit_snapshot(1, Value::from(100));
        assert_eq!(rx.try_recv(), Some(pillar(1, 100)));
    }

    #[test]
    fn ordered_overflow_yields_one_lag_marker_then_normal_delivery() {
        let (events, mut rx) = ChannelEvents::with_capacity(3);
        for n in 0..10 {
            events.emit(pillar(5, n));
        }
        events.emit(HostEvent::PillarMode { agent: true });
        assert_eq!(rx.try_recv(), Some(pillar(5, 0)));
        assert_eq!(rx.try_recv(), Some(pillar(5, 1)));
        assert_eq!(rx.try_recv(), Some(pillar(5, 2)));
        assert_eq!(rx.try_recv(), Some(HostEvent::PillarMode { agent: true }));
        assert_eq!(
            rx.try_recv(),
            Some(HostEvent::PillarLagged { subscription: 5 })
        );
        assert!(rx.try_recv().is_none());

        events.emit(pillar(5, 10));
        assert_eq!(rx.try_recv(), Some(pillar(5, 10)));
        assert!(rx.try_recv().is_none());
    }

    #[test]
    fn lag_marker_follows_the_queued_events_once_space_frees() {
        let (events, mut rx) = ChannelEvents::with_capacity(2);
        events.emit(pillar(5, 0));
        events.emit(pillar(5, 1));
        events.emit(pillar(5, 2));
        assert_eq!(rx.try_recv(), Some(pillar(5, 0)));
        assert_eq!(rx.try_recv(), Some(pillar(5, 1)));
        assert_eq!(
            rx.try_recv(),
            Some(HostEvent::PillarLagged { subscription: 5 })
        );
        assert!(rx.try_recv().is_none());
    }

    #[tokio::test]
    async fn recv_waits_for_events_and_ends_with_the_senders() {
        let (events, mut rx) = ChannelEvents::new();
        let clone = events.clone();
        let waiter = tokio::spawn(async move {
            let first = rx.recv().await;
            let second = rx.recv().await;
            (first, second)
        });
        tokio::task::yield_now().await;
        clone.emit_snapshot(3, Value::from(1));
        drop(clone);
        drop(events);
        let (first, second) = waiter.await.unwrap();
        assert_eq!(first, Some(pillar(3, 1)));
        assert_eq!(second, None);
    }
}
