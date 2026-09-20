//! One resources snapshot subscription for all widget windows.
//!
//! The main process opens a single host-side pillar subscription (through the
//! same [`PillarState`] router the frontend uses, so agent vs fallback routing
//! and reconnects are shared) and re-emits every snapshot as
//! [`EVENT_WIDGET_FEED`]. Widget windows only listen; none of them opens its
//! own agent subscription. The subscription runs only while at least one
//! widget window is open and widgets are visible (see
//! [`super::WidgetManager`]), independently of the main window.

use std::sync::{Arc, Mutex, PoisonError};

use serde::Serialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::oneshot;

use uplink_proto::resources::ResourceSnapshot;

use super::seed::{fetch_seed, SeedSeries};
use crate::ipc::pillars::{PillarMessage, PillarState, RouteMode};

pub const EVENT_WIDGET_FEED: &str = "widgets://feed";
/// Widget update rate - the per-widget budget (6-17) is defined at 1s.
pub const SNAPSHOT_INTERVAL_MS: u32 = 1_000;
const RESOURCES_PILLAR: &str = "resources";
/// Subscription owner; never a window label, so no window close ends it.
const BROADCAST_OWNER: &str = "host:widgets-broadcast";

/// Payload of [`EVENT_WIDGET_FEED`] (mirrored in
/// `ui/src/features/widgets/lib/types.ts`).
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
    /// instead of filling up over the next five (item 8-7). Built by
    /// [`super::seed`]; absent entirely when history is unavailable.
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
    pub fn from_message(message: PillarMessage) -> Option<Self> {
        match message {
            PillarMessage::Event { source, mut data } => {
                let mut snapshot = data.get_mut("Snapshot")?.take();
                if let Some(processes) = snapshot.get_mut("top_processes") {
                    *processes = json!([]);
                }
                Some(Self::Snapshot { source, snapshot })
            }
            PillarMessage::Degraded { reason } => Some(Self::Degraded { reason }),
            PillarMessage::Error { error } => Some(Self::Error {
                message: format!("{error:?}"),
            }),
        }
    }
}

/// Demand-driven switch for the broadcast, so the manager can be tested
/// without a Tauri runtime.
pub trait SnapshotFeed: Send + Sync {
    fn set_active(&self, active: bool);
    /// What a widget window that just opened missed, oldest first: the
    /// history seed (when one was fetched) and the last message sent while
    /// active. Empty before the first message.
    fn replay(&self) -> Vec<WidgetFeed>;
}

#[derive(Default)]
struct BroadcastState {
    stop: Option<oneshot::Sender<()>>,
    latest: Option<WidgetFeed>,
    /// [`WidgetFeed::Seed`], kept for widgets that open after it was sent.
    seed: Option<WidgetFeed>,
    /// Whether the one-shot seed fetch for the current broadcast has started.
    seeding: bool,
}

pub struct SnapshotBroadcaster {
    app: AppHandle,
    state: Arc<Mutex<BroadcastState>>,
}

impl SnapshotBroadcaster {
    pub fn new(app: AppHandle) -> Self {
        Self {
            app,
            state: Arc::default(),
        }
    }

    fn start(&self, stop: oneshot::Receiver<()>) {
        let app = self.app.clone();
        let state = Arc::clone(&self.state);
        tauri::async_runtime::spawn(async move {
            let Some(pillars) = app.try_state::<PillarState>() else {
                return;
            };
            let emitter = app.clone();
            let broadcast = Arc::clone(&state);
            // `include_processes: false` - no widget shows the process list
            // (see `WidgetFeed::from_message`), so neither the agent's
            // sampler nor the in-process fallback collector should enumerate
            // it just to have this subscription discard it (item 7-3).
            let topic = json!({
                "Snapshot": {
                    "interval_ms": SNAPSHOT_INTERVAL_MS,
                    "include_processes": false,
                }
            });
            let subscribed =
                pillars.subscribe_host(BROADCAST_OWNER, RESOURCES_PILLAR, topic, move |message| {
                    if let Some(feed) = WidgetFeed::from_message(message) {
                        let _ = emitter.emit(EVENT_WIDGET_FEED, &feed);
                        if let WidgetFeed::Snapshot { snapshot, .. } = &feed {
                            // The first snapshot names the hardware this
                            // machine reports, which is what decides the seed's
                            // series - so the seed is fetched from here rather
                            // than when the subscription opens.
                            start_seed(&emitter, &broadcast, snapshot);
                        }
                        broadcast
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .latest = Some(feed);
                    }
                    true
                });
            match subscribed {
                Ok(id) => {
                    // Resolves on stop or when the broadcaster is dropped.
                    let _ = stop.await;
                    pillars.unsubscribe_host(id);
                }
                Err(error) => {
                    let feed = WidgetFeed::Error {
                        message: format!("{error:?}"),
                    };
                    let _ = app.emit(EVENT_WIDGET_FEED, &feed);
                    state.lock().unwrap_or_else(PoisonError::into_inner).latest = Some(feed);
                }
            }
        });
    }
}

/// Fetches and broadcasts the history seed once per broadcast. Runs off the
/// subscription callback (several history round trips), and stays silent when
/// there is nothing to seed: no seed means tiles fill live on the same fixed
/// five-minute axis, never a fabricated zero line.
fn start_seed(app: &AppHandle, state: &Arc<Mutex<BroadcastState>>, snapshot: &Value) {
    {
        let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.seeding {
            return;
        }
        guard.seeding = true;
    }
    let app = app.clone();
    let state = Arc::clone(state);
    let snapshot = snapshot.clone();
    tauri::async_runtime::spawn(async move {
        let parsed = match serde_json::from_value::<ResourceSnapshot>(snapshot) {
            Ok(parsed) => parsed,
            Err(error) => {
                eprintln!(
                    "uplink-ui widgets: snapshot did not parse ({error}); \
                     sparklines start from live data"
                );
                return;
            }
        };
        let Some(pillars) = app.try_state::<PillarState>() else {
            return;
        };
        let series = fetch_seed(&pillars, &parsed).await;
        if series.is_empty() {
            return;
        }
        let feed = WidgetFeed::Seed { series };
        let _ = app.emit(EVENT_WIDGET_FEED, &feed);
        let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
        // The broadcast may have stopped while this ran; a stopped broadcast
        // must not keep a seed to replay.
        if guard.seeding {
            guard.seed = Some(feed);
        }
    });
}

impl SnapshotFeed for SnapshotBroadcaster {
    fn set_active(&self, active: bool) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match (active, state.stop.is_some()) {
            (true, false) => {
                let (stop_tx, stop_rx) = oneshot::channel();
                state.stop = Some(stop_tx);
                drop(state);
                self.start(stop_rx);
            }
            (false, true) => {
                if let Some(stop) = state.stop.take() {
                    let _ = stop.send(());
                }
                state.latest = None;
                state.seed = None;
                state.seeding = false;
            }
            _ => {}
        }
    }

    fn replay(&self) -> Vec<WidgetFeed> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state
            .seed
            .iter()
            .chain(state.latest.iter())
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use crate::ipc::pillars::PillarError;

    use super::*;

    #[test]
    fn snapshots_are_unwrapped_and_the_process_list_is_dropped() {
        let feed = WidgetFeed::from_message(PillarMessage::Event {
            source: RouteMode::Agent,
            data: json!({ "Snapshot": {
                "ts_unix_ms": 5,
                "cpu": { "total_pct": 12.5 },
                "top_processes": [{ "pid": 1 }, { "pid": 2 }]
            }}),
        });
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
            WidgetFeed::from_message(PillarMessage::Event {
                source: RouteMode::Fallback,
                data: json!({ "Other": {} }),
            }),
            None
        );
    }

    #[test]
    fn degraded_and_errors_are_forwarded() {
        assert_eq!(
            WidgetFeed::from_message(PillarMessage::Degraded { reason: "r".into() }),
            Some(WidgetFeed::Degraded { reason: "r".into() })
        );
        assert!(matches!(
            WidgetFeed::from_message(PillarMessage::Error {
                error: PillarError::NotConnected
            }),
            Some(WidgetFeed::Error { .. })
        ));
    }

    #[test]
    fn feed_wire_shape_matches_the_frontend_mirror() {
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
    fn seed_wire_shape_matches_the_frontend_mirror() {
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
}
