//! One resources snapshot subscription for all widget windows.
//!
//! The host opens a single pillar subscription and re-broadcasts every
//! snapshot as a [`WidgetFeed`] frame on a [`tokio::sync::broadcast`] channel.
//! Widget windows only listen; none of them opens its own agent
//! subscription. The subscription runs only while at least one widget window
//! is open and widgets are visible (see [`super::WidgetManager`]),
//! independently of the main window.
//!
//! The subscription's events arrive through the host event stream like any
//! other pillar subscription, so the application hands the ones tagged with
//! [`WidgetFeedHub::owns`] to [`WidgetFeedHub::ingest`].

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::Serialize;
use serde_json::{json, Value};
use tokio::runtime::Handle;
use tokio::sync::broadcast;
use uplink_proto::resources::{Command, ReadCommand, ResourceSnapshot, PILLAR as RESOURCES_PILLAR};

use super::seed::{fetch_seed, SeedSeries};
use super::source::PillarSource;
use crate::hostlog::host_log;
use crate::ipc::pillars::PillarReply;
use crate::ipc::RouteMode;

/// Widget update rate - the per-widget budget is defined at 1s.
pub const SNAPSHOT_INTERVAL_MS: u32 = 1_000;
/// Subscription owner; never a window label, so no window close ends it.
const BROADCAST_OWNER: &str = "host:widgets-broadcast";
/// Frames a slow widget window may lag behind before it skips ahead.
const CHANNEL_CAPACITY: usize = 16;

/// One frame of the widget feed.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum WidgetFeed {
    /// `snapshot` is the generated `ResourceSnapshot` JSON, minus the
    /// process list (no widget shows it, and it is the bulk of the payload).
    Snapshot {
        source: RouteMode,
        snapshot: Value,
    },
    /// Stored history for the series the tiles plot, sent once per broadcast
    /// so a tile's chart shows the last five minutes the moment it opens
    /// instead of filling up over the next five. Built by [`super::seed`];
    /// absent entirely when history is unavailable.
    Seed {
        series: Vec<SeedSeries>,
    },
    Degraded {
        reason: String,
    },
    Error {
        message: String,
    },
}

impl WidgetFeed {
    /// Reads one serialised pillar subscription message (the payload of a
    /// pillar host event). `None` for events that are not resource snapshots.
    pub fn from_wire(message: &Value) -> Option<Self> {
        match message.get("kind")?.as_str()? {
            "event" => {
                let source = match message.get("source")?.as_str()? {
                    "agent" => RouteMode::Agent,
                    "fallback" => RouteMode::Fallback,
                    _ => return None,
                };
                Self::snapshot(source, message.get("data")?)
            }
            "degraded" => Some(Self::Degraded {
                reason: message.get("reason")?.as_str()?.to_string(),
            }),
            "error" => Some(Self::Error {
                message: describe_error(message.get("error")?),
            }),
            _ => None,
        }
    }

    /// A snapshot frame from a pillar `Event` or `Response` payload, both shaped
    /// `{ "Snapshot": { .. } }`, without the process list.
    fn snapshot(source: RouteMode, data: &Value) -> Option<Self> {
        let mut snapshot = data.get("Snapshot")?.clone();
        if let Some(processes) = snapshot.get_mut("top_processes") {
            *processes = json!([]);
        }
        Some(Self::Snapshot { source, snapshot })
    }
}

fn describe_error(error: &Value) -> String {
    let kind = error.get("kind").and_then(Value::as_str).unwrap_or("error");
    match error.get("message").and_then(Value::as_str) {
        Some(message) => format!("{kind}: {message}"),
        None => kind.to_string(),
    }
}

/// Demand-driven switch for the broadcast, so the manager can be tested
/// without a host connection.
pub trait SnapshotFeed: Send + Sync {
    fn set_active(&self, active: bool);
    /// What a widget window that just opened missed, oldest first: the
    /// history seed (when one was fetched) and the last frame sent while
    /// active. Empty before the first frame.
    fn replay(&self) -> Vec<WidgetFeed>;
}

#[derive(Default)]
struct HubState {
    active: bool,
    subscription: Option<u64>,
    latest: Option<WidgetFeed>,
    /// [`WidgetFeed::Seed`], kept for widgets that open after it was sent.
    seed: Option<WidgetFeed>,
    /// Whether the one-shot seed fetch for the current broadcast has started.
    seeding: bool,
    /// Bumped whenever a broadcast stops, so a seed fetch that outlives its
    /// broadcast can tell it is stale.
    epoch: u64,
}

impl HubState {
    fn replay(&self) -> Vec<WidgetFeed> {
        self.seed
            .iter()
            .chain(self.latest.iter())
            .cloned()
            .collect()
    }
}

/// Frames of one widget window; see [`WidgetFeedHub::receiver`].
pub struct FeedReceiver {
    hub: Arc<WidgetFeedHub>,
    frames: broadcast::Receiver<WidgetFeed>,
    pending: VecDeque<WidgetFeed>,
}

impl FeedReceiver {
    /// The next frame; `None` once the hub is gone.
    pub async fn recv(&mut self) -> Option<WidgetFeed> {
        loop {
            if let Some(frame) = self.pending.pop_front() {
                return Some(frame);
            }
            match self.frames.recv().await {
                Ok(frame) => return Some(frame),
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    host_log!("widget: feed lagged by {skipped} frames; replaying seed");
                    let (replay, frames) = self.hub.subscribe();
                    self.pending = replay.into();
                    self.frames = frames;
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }
}

fn lock(state: &Mutex<HubState>) -> MutexGuard<'_, HubState> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct WidgetFeedHub {
    source: Arc<dyn PillarSource>,
    runtime: Handle,
    frames: broadcast::Sender<WidgetFeed>,
    state: Arc<Mutex<HubState>>,
}

impl WidgetFeedHub {
    /// `runtime` is where subscriptions and seed fetches run.
    pub fn new(source: Arc<dyn PillarSource>, runtime: Handle) -> Self {
        let (frames, _) = broadcast::channel(CHANNEL_CAPACITY);
        Self {
            source,
            runtime,
            frames,
            state: Arc::default(),
        }
    }

    /// Receiver for new frames, with the frames a late joiner missed. Taken
    /// together so no frame falls between the replay and the stream.
    pub fn subscribe(&self) -> (Vec<WidgetFeed>, broadcast::Receiver<WidgetFeed>) {
        let state = lock(&self.state);
        (state.replay(), self.frames.subscribe())
    }

    /// A receiver that, after lagging, re-takes the replay (seed and latest frame) instead of
    /// silently skipping the one-shot seed.
    pub fn receiver(self: &Arc<Self>) -> FeedReceiver {
        let (_, frames) = self.subscribe();
        FeedReceiver {
            hub: Arc::clone(self),
            frames,
            pending: VecDeque::new(),
        }
    }

    /// Whether `subscription` is the feed's own pillar subscription.
    pub fn owns(&self, subscription: u64) -> bool {
        lock(&self.state).subscription == Some(subscription)
    }

    /// Takes one pillar event (its serialised message) of the feed's
    /// subscription. `false` when `subscription` is not the feed's.
    pub fn ingest(&self, subscription: u64, message: &Value) -> bool {
        let mut state = lock(&self.state);
        if state.subscription != Some(subscription) {
            return false;
        }
        let Some(feed) = WidgetFeed::from_wire(message) else {
            return true;
        };
        if let WidgetFeed::Snapshot { snapshot, .. } = &feed {
            // The first snapshot names the hardware this machine reports,
            // which is what decides the seed's series - so the seed is
            // fetched from here rather than when the subscription opens.
            if !state.seeding {
                state.seeding = true;
                self.start_seed(snapshot.clone(), state.epoch);
            }
        }
        state.latest = Some(feed.clone());
        let _ = self.frames.send(feed);
        true
    }

    /// Fetches and broadcasts the history seed once per broadcast, off the
    /// ingest path (several history round trips). Stays silent when there is
    /// nothing to seed: no seed means tiles fill live on the same fixed
    /// five-minute axis, never a fabricated zero line.
    fn start_seed(&self, snapshot: Value, epoch: u64) {
        let source = Arc::clone(&self.source);
        let state = Arc::clone(&self.state);
        let frames = self.frames.clone();
        self.runtime.spawn(async move {
            let parsed = match serde_json::from_value::<ResourceSnapshot>(snapshot) {
                Ok(parsed) => parsed,
                Err(error) => {
                    host_log!(
                        "widget: snapshot did not parse ({error}); \
                         sparklines start from live data"
                    );
                    return;
                }
            };
            let series = fetch_seed(source.as_ref(), &parsed).await;
            if series.is_empty() {
                return;
            }
            let feed = WidgetFeed::Seed { series };
            let mut state = lock(&state);
            // The broadcast may have stopped while this ran; a stopped
            // broadcast must not keep a seed to replay.
            if state.epoch == epoch && state.seeding {
                state.seed = Some(feed.clone());
                let _ = frames.send(feed);
            }
        });
    }

    /// "Refresh now" from a widget: re-sends what the windows already have, then reads a
    /// fresh snapshot. A broadcast whose subscription failed is reopened instead, and a
    /// missing history seed is fetched again with the next snapshot. Does nothing while no
    /// widget needs the feed. Returns whether a refresh was started.
    pub fn request_refresh(&self) -> bool {
        let mut state = lock(&self.state);
        if !state.active {
            return false;
        }
        for frame in state.replay() {
            let _ = self.frames.send(frame);
        }
        if state.seed.is_none() {
            state.seeding = false;
        }
        if state.subscription.is_none() {
            self.start(&mut state);
        } else {
            self.start_read(state.epoch);
        }
        true
    }

    /// One snapshot read outside the periodic pushes, broadcast like a pushed frame unless
    /// the broadcast stopped meanwhile.
    fn start_read(&self, epoch: u64) {
        let Ok(command) = serde_json::to_value(Command::Read(ReadCommand::Snapshot)) else {
            return;
        };
        let source = Arc::clone(&self.source);
        let state = Arc::clone(&self.state);
        let frames = self.frames.clone();
        self.runtime.spawn(async move {
            let feed = match source.request(RESOURCES_PILLAR, command).await {
                Ok(PillarReply::Ok { source, data }) => WidgetFeed::snapshot(source, &data),
                Ok(PillarReply::Degraded { .. }) | Err(_) => None,
            };
            let Some(feed) = feed else {
                return;
            };
            let mut state = lock(&state);
            if state.active && state.epoch == epoch {
                state.latest = Some(feed.clone());
                let _ = frames.send(feed);
            }
        });
    }

    fn start(&self, state: &mut HubState) {
        // No resource is held for the process list: no widget shows it.
        let topic = json!({
            "Snapshot": {
                "interval_ms": SNAPSHOT_INTERVAL_MS,
                "include_processes": false,
            }
        });
        let _runtime = self.runtime.enter();
        match self
            .source
            .subscribe(BROADCAST_OWNER, RESOURCES_PILLAR, topic)
        {
            Ok(id) => state.subscription = Some(id),
            Err(error) => {
                let feed = WidgetFeed::Error {
                    message: format!("{error:?}"),
                };
                state.latest = Some(feed.clone());
                let _ = self.frames.send(feed);
            }
        }
    }

    fn stop(&self, state: &mut HubState) {
        if let Some(id) = state.subscription.take() {
            self.source.unsubscribe(id);
        }
        state.latest = None;
        state.seed = None;
        state.seeding = false;
        state.epoch += 1;
    }
}

impl SnapshotFeed for WidgetFeedHub {
    fn set_active(&self, active: bool) {
        let mut state = lock(&self.state);
        if state.active == active {
            return;
        }
        state.active = active;
        if active {
            self.start(&mut state);
        } else {
            self.stop(&mut state);
        }
    }

    fn replay(&self) -> Vec<WidgetFeed> {
        lock(&self.state).replay()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use async_trait::async_trait;

    use crate::ipc::pillars::{PillarError, PillarMessage, PillarReply};

    use super::*;

    fn wire(message: &PillarMessage) -> Value {
        serde_json::to_value(message).unwrap()
    }

    #[test]
    fn snapshots_are_unwrapped_and_the_process_list_is_dropped() {
        let feed = WidgetFeed::from_wire(&wire(&PillarMessage::Event {
            source: RouteMode::Agent,
            data: json!({ "Snapshot": {
                "ts_unix_ms": 5,
                "cpu": { "total_pct": 12.5 },
                "top_processes": [{ "pid": 1 }, { "pid": 2 }]
            }}),
        }));
        assert_eq!(
            feed,
            Some(WidgetFeed::Snapshot {
                source: RouteMode::Agent,
                snapshot: json!({
                    "ts_unix_ms": 5,
                    "cpu": { "total_pct": 12.5 },
                    "top_processes": []
                }),
            })
        );
    }

    #[test]
    fn non_snapshot_events_are_ignored() {
        assert_eq!(
            WidgetFeed::from_wire(&wire(&PillarMessage::Event {
                source: RouteMode::Fallback,
                data: json!({ "Other": {} }),
            })),
            None
        );
    }

    #[test]
    fn degraded_and_errors_are_forwarded() {
        assert_eq!(
            WidgetFeed::from_wire(&wire(&PillarMessage::Degraded { reason: "r".into() })),
            Some(WidgetFeed::Degraded { reason: "r".into() })
        );
        assert_eq!(
            WidgetFeed::from_wire(&wire(&PillarMessage::Error {
                error: PillarError::NotConnected
            })),
            Some(WidgetFeed::Error {
                message: "notConnected".into()
            })
        );
        assert_eq!(
            WidgetFeed::from_wire(&wire(&PillarMessage::Error {
                error: PillarError::Failed {
                    message: "boom".into()
                }
            })),
            Some(WidgetFeed::Error {
                message: "failed: boom".into()
            })
        );
    }

    #[test]
    fn feed_wire_shape_is_stable() {
        let value = serde_json::to_value(WidgetFeed::Snapshot {
            source: RouteMode::Fallback,
            snapshot: json!({}),
        })
        .unwrap();
        assert_eq!(
            value,
            json!({ "kind": "snapshot", "source": "fallback", "snapshot": {} })
        );
    }

    #[test]
    fn seed_wire_shape_is_stable() {
        let value = serde_json::to_value(WidgetFeed::Seed {
            series: vec![SeedSeries {
                key: uplink_proto::resources::SeriesKey::new(
                    uplink_proto::resources::ResourceMetric::CpuTotalPct,
                    None,
                ),
                ts: vec![1, 2],
                values: vec![3.0, 4.0],
            }],
        })
        .unwrap();
        assert_eq!(
            value,
            json!({ "kind": "seed", "series": [{
                "key": { "metric": "CpuTotalPct", "instance": null },
                "ts": [1, 2],
                "values": [3.0, 4.0]
            }] })
        );
    }

    #[derive(Default)]
    struct FakeSource {
        fail: AtomicBool,
        /// Answer to a snapshot read; history reads are always degraded.
        snapshot: Option<Value>,
        subscribed: Mutex<Vec<(String, Value)>>,
        unsubscribed: Mutex<Vec<u64>>,
    }

    #[async_trait]
    impl PillarSource for FakeSource {
        async fn request(&self, _: &str, command: Value) -> Result<PillarReply, PillarError> {
            let read = serde_json::from_value::<Command>(command).ok();
            match (&self.snapshot, read) {
                (Some(snapshot), Some(Command::Read(ReadCommand::Snapshot))) => {
                    Ok(PillarReply::Ok {
                        source: RouteMode::Agent,
                        data: json!({ "Snapshot": snapshot }),
                    })
                }
                _ => Ok(PillarReply::Degraded {
                    reason: "no history".into(),
                }),
            }
        }

        fn subscribe(&self, owner: &str, _: &str, topic: Value) -> Result<u64, PillarError> {
            if self.fail.load(Ordering::Relaxed) {
                return Err(PillarError::NotConnected);
            }
            self.subscribed
                .lock()
                .unwrap()
                .push((owner.to_string(), topic));
            Ok(7)
        }

        fn unsubscribe(&self, id: u64) -> bool {
            self.unsubscribed.lock().unwrap().push(id);
            true
        }
    }

    fn snapshot_message(ts: i64) -> Value {
        wire(&PillarMessage::Event {
            source: RouteMode::Agent,
            data: json!({ "Snapshot": { "ts_unix_ms": ts, "top_processes": [] } }),
        })
    }

    #[tokio::test]
    async fn demand_opens_and_closes_one_subscription_without_processes() {
        let source = Arc::new(FakeSource::default());
        let hub = WidgetFeedHub::new(source.clone(), Handle::current());

        hub.set_active(true);
        hub.set_active(true);
        {
            let subscribed = source.subscribed.lock().unwrap();
            assert_eq!(subscribed.len(), 1);
            assert_eq!(subscribed[0].0, BROADCAST_OWNER);
            assert_eq!(
                subscribed[0].1["Snapshot"]["include_processes"],
                json!(false)
            );
        }
        assert!(hub.owns(7));

        hub.set_active(false);
        assert_eq!(*source.unsubscribed.lock().unwrap(), vec![7]);
        assert!(!hub.owns(7));
        assert!(hub.replay().is_empty());
    }

    #[tokio::test]
    async fn ingest_broadcasts_frames_and_replays_the_latest_to_late_joiners() {
        let hub = WidgetFeedHub::new(Arc::new(FakeSource::default()), Handle::current());
        hub.set_active(true);
        let (replay, mut frames) = hub.subscribe();
        assert!(replay.is_empty());

        assert!(
            !hub.ingest(99, &snapshot_message(1)),
            "foreign subscription"
        );
        assert!(hub.ingest(7, &snapshot_message(1)));
        assert!(hub.ingest(7, &snapshot_message(2)));

        let first = frames.recv().await.unwrap();
        assert!(matches!(first, WidgetFeed::Snapshot { .. }));
        frames.recv().await.unwrap();

        let (replay, _) = hub.subscribe();
        assert_eq!(replay.len(), 1);
        assert!(matches!(
            &replay[0],
            WidgetFeed::Snapshot { snapshot, .. } if snapshot["ts_unix_ms"] == json!(2)
        ));
    }

    #[tokio::test]
    async fn a_receiver_that_lagged_still_gets_the_seed() {
        let hub = Arc::new(WidgetFeedHub::new(
            Arc::new(FakeSource::default()),
            Handle::current(),
        ));
        hub.set_active(true);
        let mut receiver = hub.receiver();
        lock(&hub.state).seed = Some(WidgetFeed::Seed { series: Vec::new() });
        let burst = CHANNEL_CAPACITY as i64 * 2;
        for ts in 0..burst {
            assert!(hub.ingest(7, &snapshot_message(ts)));
        }
        assert!(matches!(
            receiver.recv().await,
            Some(WidgetFeed::Seed { .. })
        ));
        assert_eq!(
            receiver.recv().await.as_ref().and_then(ts_of),
            Some(burst - 1)
        );
    }

    #[tokio::test]
    async fn a_failed_subscription_surfaces_as_an_error_frame() {
        let source = Arc::new(FakeSource {
            fail: AtomicBool::new(true),
            ..FakeSource::default()
        });
        let hub = WidgetFeedHub::new(source, Handle::current());
        hub.set_active(true);
        assert!(matches!(
            hub.replay().as_slice(),
            [WidgetFeed::Error { .. }]
        ));
        assert!(!hub.owns(7));
    }

    fn ts_of(feed: &WidgetFeed) -> Option<i64> {
        match feed {
            WidgetFeed::Snapshot { snapshot, .. } => snapshot["ts_unix_ms"].as_i64(),
            _ => None,
        }
    }

    #[tokio::test]
    async fn a_refresh_replays_the_latest_frame_then_broadcasts_a_fresh_read() {
        let source = Arc::new(FakeSource {
            snapshot: Some(json!({ "ts_unix_ms": 9, "top_processes": [{ "pid": 1 }] })),
            ..FakeSource::default()
        });
        let hub = WidgetFeedHub::new(source, Handle::current());
        assert!(!hub.request_refresh(), "nothing to refresh while inactive");

        hub.set_active(true);
        assert!(hub.ingest(7, &snapshot_message(1)));
        let (_, mut frames) = hub.subscribe();
        assert!(hub.request_refresh());

        let replayed = frames.recv().await.unwrap();
        assert_eq!(ts_of(&replayed), Some(1));
        let fresh = frames.recv().await.unwrap();
        assert_eq!(ts_of(&fresh), Some(9));
        assert!(matches!(
            &fresh,
            WidgetFeed::Snapshot { snapshot, .. } if snapshot["top_processes"] == json!([])
        ));
        assert_eq!(hub.replay().last().and_then(ts_of), Some(9));
    }

    #[tokio::test]
    async fn a_refresh_reopens_a_failed_subscription() {
        let source = Arc::new(FakeSource {
            fail: AtomicBool::new(true),
            ..FakeSource::default()
        });
        let hub = WidgetFeedHub::new(source.clone(), Handle::current());
        hub.set_active(true);
        assert!(!hub.owns(7));

        source.fail.store(false, Ordering::Relaxed);
        assert!(hub.request_refresh());
        assert!(hub.owns(7));
        assert_eq!(source.subscribed.lock().unwrap().len(), 1);
    }
}
