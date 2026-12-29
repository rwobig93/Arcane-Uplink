//! [`AlertFanIn`]: drains every pillar's `AlertSink` into the [`AlertsHub`].
//! Registered as a collector so it starts and stops with the host, and queue
//! drops and unusable encrypted channels show in `agent` status. Metric
//! samples and events arrive on separate [`InputLanes`] so a metric burst
//! cannot drop an event.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use parking_lot::Mutex;
use tokio::sync::{mpsc, Mutex as AsyncMutex};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use uplink_collectors::health_window::HEALTH_WINDOW_MINUTES;
use uplink_collectors::service::{AlertSink, Pacer};
use uplink_core::collector::{Collector, CollectorError, CollectorHealth, PrivilegeMode};
use uplink_proto::alerts::AlertInput;

use super::service::AlertsHub;
use crate::events::adapters::from_alert_input;
use crate::events::EventSink;

pub const COLLECTOR_NAME: &str = "alerts.fan_in";

/// Handling one input slower than this stalls the shared queue behind it.
const SLOW_INPUT: Duration = Duration::from_millis(250);

/// Capacity of the event lane (reachability, installs, host changes, network
/// activity, collector health). These are rare and high-value, so they get
/// their own queue that metric bursts cannot fill.
pub const EVENT_LANE_CAPACITY: usize = 1024;

/// How long stopping waits for notifications already queued to go out.
const STOP_FLUSH: Duration = Duration::from_secs(5);

/// Receiving side of the two alert input lanes. Events are always taken
/// before metric samples.
pub struct InputLanes {
    metrics: mpsc::Receiver<AlertInput>,
    events: mpsc::Receiver<AlertInput>,
}

impl InputLanes {
    /// Opens a metric lane of `metric_capacity` and an event lane of
    /// `event_capacity`, returning the sink that feeds both.
    pub fn open(metric_capacity: usize, event_capacity: usize) -> (AlertSink, Self) {
        let (metrics_tx, metrics) = mpsc::channel(metric_capacity.max(1));
        let (events_tx, events) = mpsc::channel(event_capacity.max(1));
        let sink = AlertSink::with_lanes(metrics_tx, events_tx);
        (sink, Self { metrics, events })
    }

    /// Next input, preferring the event lane; `None` once both lanes close.
    pub async fn recv(&mut self) -> Option<AlertInput> {
        tokio::select! {
            biased;
            Some(input) = self.events.recv() => Some(input),
            Some(input) = self.metrics.recv() => Some(input),
            else => None,
        }
    }

    /// Inputs waiting across both lanes.
    pub fn len(&self) -> usize {
        self.metrics.len() + self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

pub struct AlertFanIn {
    hub: Arc<AlertsHub>,
    sink: AlertSink,
    privilege_mode: PrivilegeMode,
    inputs: Arc<AsyncMutex<InputLanes>>,
    events: EventSink,
    running: Mutex<Option<(CancellationToken, JoinHandle<()>)>>,
}

impl AlertFanIn {
    /// Returns the fan-in and the sink pillars emit into. `capacity` sizes
    /// the metric lane; events use [`EVENT_LANE_CAPACITY`].
    pub fn new(
        hub: Arc<AlertsHub>,
        privilege_mode: PrivilegeMode,
        capacity: usize,
    ) -> (Self, AlertSink) {
        let (sink, lanes) = InputLanes::open(capacity, EVENT_LANE_CAPACITY);
        let sink = sink.with_watched_series(hub.watched_series());
        let fan_in = Self {
            hub,
            sink: sink.clone(),
            privilege_mode,
            inputs: Arc::new(AsyncMutex::new(lanes)),
            events: EventSink::disconnected(),
            running: Mutex::new(None),
        };
        (fan_in, sink)
    }

    /// Also feeds the event log: pillar inputs that are events are tapped
    /// before alert evaluation.
    pub fn with_events(mut self, events: EventSink) -> Self {
        self.events = events;
        self
    }
}

#[async_trait]
impl Collector for AlertFanIn {
    fn name(&self) -> &str {
        COLLECTOR_NAME
    }

    fn privilege_mode(&self) -> PrivilegeMode {
        self.privilege_mode
    }

    async fn start(&self) -> Result<(), CollectorError> {
        let mut running = self.running.lock();
        if running.is_some() {
            return Err(CollectorError::StartFailed {
                name: COLLECTOR_NAME.into(),
                reason: "already started".into(),
            });
        }
        let token = CancellationToken::new();
        let (hub, inputs, stop) = (self.hub.clone(), self.inputs.clone(), token.clone());
        let events = self.events.clone();
        let task = tokio::spawn(async move {
            let mut inputs = inputs.lock().await;
            let mut pacer = Pacer::default();
            loop {
                tokio::select! {
                    _ = stop.cancelled() => break,
                    input = inputs.recv() => match input {
                        Some(input) => {
                            events
                                .try_emit_paced(from_alert_input(&input), &mut pacer)
                                .await;
                            let started = Instant::now();
                            hub.handle_input(&input).await;
                            let took = started.elapsed();
                            if took >= SLOW_INPUT {
                                tracing::warn!(
                                    took_ms = took.as_millis() as u64,
                                    queue_depth = inputs.len(),
                                    "slow alert input stalls the fan-in queue"
                                );
                            }
                        }
                        None => break,
                    },
                }
            }
        });
        *running = Some((token, task));
        Ok(())
    }

    async fn stop(&self) -> Result<(), CollectorError> {
        let Some((token, task)) = self.running.lock().take() else {
            return Ok(());
        };
        token.cancel();
        task.await.map_err(|err| CollectorError::StopFailed {
            name: COLLECTOR_NAME.into(),
            reason: err.to_string(),
        })?;
        if tokio::time::timeout(STOP_FLUSH, self.hub.flush_notifications())
            .await
            .is_err()
        {
            tracing::warn!("alert notifications still pending at stop");
        }
        Ok(())
    }

    fn health(&self) -> CollectorHealth {
        self.health_at(Instant::now())
    }
}

impl AlertFanIn {
    /// [`Collector::health`] as of `now`. Dropped inputs and skipped
    /// notifications count while they sit in the health window; reading them
    /// never resets them, so every poller sees the same health.
    fn health_at(&self, now: Instant) -> CollectorHealth {
        if self.running.lock().is_none() {
            return CollectorHealth::Unavailable {
                reason: "not started".into(),
            };
        }
        let mut faults = self.hub.channel_faults();
        faults.extend(queue_faults(
            self.sink.recent_dropped_total(now),
            self.hub.recent_skipped_notifications(now),
        ));
        match faults.is_empty() {
            true => CollectorHealth::Healthy,
            false => CollectorHealth::Degraded {
                reason: faults.join("; "),
            },
        }
    }
}

/// Health lines for alert inputs and notifications lost within the health
/// window.
fn queue_faults(dropped_inputs: u64, skipped_notifications: u64) -> Vec<String> {
    let mut faults = Vec::new();
    if dropped_inputs > 0 {
        faults.push(format!(
            "{dropped_inputs} alert inputs dropped because the queue was full in the last {HEALTH_WINDOW_MINUTES} min"
        ));
    }
    if skipped_notifications > 0 {
        faults.push(format!(
            "{skipped_notifications} alert notifications skipped because the notification queue was full or stopped in the last {HEALTH_WINDOW_MINUTES} min"
        ));
    }
    faults
}

#[cfg(test)]
mod tests {
    use uplink_core::collector::CollectorHealth;

    use super::*;

    fn metric(value: f64) -> AlertInput {
        AlertInput::Metric {
            series: "resources.cpu.total_pct".into(),
            value,
            ts_unix_ms: 0,
        }
    }

    fn event() -> AlertInput {
        AlertInput::CollectorHealth {
            collector: "network".into(),
            health: CollectorHealth::Healthy,
            ts_unix_ms: 0,
        }
    }

    #[tokio::test]
    async fn an_event_enqueues_with_the_metric_lane_full_and_is_taken_first() {
        let (sink, mut lanes) = InputLanes::open(2, 1);
        assert!(sink.emit(metric(1.0)));
        assert!(sink.emit(metric(2.0)));
        assert!(!sink.emit(metric(3.0)), "the metric lane is full");
        assert!(sink.emit(event()), "events have their own lane");
        assert_eq!(lanes.len(), 3);

        assert!(matches!(
            lanes.recv().await,
            Some(AlertInput::CollectorHealth { .. })
        ));
        assert!(
            matches!(lanes.recv().await, Some(AlertInput::Metric { value, .. }) if value == 1.0)
        );
        assert!(
            matches!(lanes.recv().await, Some(AlertInput::Metric { value, .. }) if value == 2.0)
        );
        assert!(lanes.is_empty());
        assert_eq!(sink.dropped_total(), 1);
        assert_eq!(sink.dropped_metrics_total(), 1);
        assert_eq!(sink.dropped_events_total(), 0);
    }

    #[tokio::test]
    async fn receiving_ends_once_both_lanes_close() {
        let (sink, mut lanes) = InputLanes::open(1, 1);
        assert!(sink.emit(metric(1.0)));
        drop(sink);
        assert!(lanes.recv().await.is_some());
        assert!(lanes.recv().await.is_none());
    }

    #[tokio::test]
    async fn every_poller_sees_dropped_inputs_until_the_window_passes() {
        use uplink_collectors::health_window::HEALTH_WINDOW;
        use uplink_collectors::service::MemorySettingsStore;

        use crate::alerts::local_clock::LocalClock;
        use crate::alerts::persistence::StoreAlertsPersistence;
        use crate::alerts::secrets::FileSecretStore;
        use crate::alerts::service::AlertsHubDeps;
        use crate::runtime::test_support::TempStore;

        let temp = TempStore::open().await;
        let hub = AlertsHub::load(AlertsHubDeps {
            persistence: StoreAlertsPersistence::new(temp.store.alerts()),
            settings: Arc::new(MemorySettingsStore::default()),
            secrets: Arc::new(FileSecretStore::new(temp.path("secrets.json"))),
            clock: Arc::new(LocalClock::utc()),
            clients: crate::http_clients::HttpClients::system(),
        })
        .await
        .unwrap();
        let (fan_in, sink) = AlertFanIn::new(hub, PrivilegeMode::Degraded, 1);
        // Fill the metric lane before the drain starts so exactly one drops.
        assert!(sink.emit(metric(1.0)));
        assert!(!sink.emit(metric(2.0)));
        fan_in.start().await.unwrap();

        let now = Instant::now();
        for _poller in 0..2 {
            let CollectorHealth::Degraded { reason } = fan_in.health_at(now) else {
                panic!("a drop in the window degrades health for every poller");
            };
            assert!(reason.contains("1 alert inputs dropped"), "{reason}");
        }
        assert_eq!(
            fan_in.health_at(now + HEALTH_WINDOW),
            CollectorHealth::Healthy
        );
        fan_in.stop().await.unwrap();
    }

    /// One system upgrade reports thousands of packages at once.
    #[tokio::test]
    async fn a_burst_of_package_events_reaches_the_event_log_without_a_gap() {
        use tokio::sync::mpsc;
        use uplink_collectors::service::MemorySettingsStore;
        use uplink_proto::installs::{
            InstallEvent, InstallEventKind, PackageKey, PackageRecord, PackageSourceKind,
            TimestampPrecision,
        };

        use crate::alerts::local_clock::LocalClock;
        use crate::alerts::persistence::StoreAlertsPersistence;
        use crate::alerts::secrets::FileSecretStore;
        use crate::alerts::service::AlertsHubDeps;
        use crate::events::hub::test_support::Fixture;
        use crate::events::sink::DEFAULT_EVENT_QUEUE;

        const PACKAGES: u64 = 5_000;

        let fixture = Fixture::open().await;
        let temp = &fixture.temp;
        let hub = AlertsHub::load(AlertsHubDeps {
            persistence: StoreAlertsPersistence::new(temp.store.alerts()),
            settings: Arc::new(MemorySettingsStore::default()),
            secrets: Arc::new(FileSecretStore::new(temp.path("secrets.json"))),
            clock: Arc::new(LocalClock::utc()),
            clients: crate::http_clients::HttpClients::system(),
        })
        .await
        .unwrap();
        let (events, drafts): (EventSink, mpsc::Receiver<_>) =
            EventSink::channel(DEFAULT_EVENT_QUEUE);
        let (fan_in, sink) = AlertFanIn::new(hub, PrivilegeMode::Degraded, 1);
        let fan_in = fan_in.with_events(events.clone());
        fan_in.start().await.unwrap();
        let shutdown = CancellationToken::new();
        let log = tokio::spawn(fixture.hub.clone().run(drafts, shutdown.clone()));

        let mut pacer = Pacer::default();
        for index in 0..PACKAGES {
            let name = format!("package-{index}");
            let input = AlertInput::Install(Box::new(InstallEvent {
                package: PackageRecord::new(
                    PackageKey::source_name(&PackageSourceKind::Pacman, &name),
                    &name,
                    PackageSourceKind::Pacman,
                ),
                kind: InstallEventKind::Installed,
                ts_unix_ms: 1_000,
                precision: TimestampPrecision::Exact,
                detected_by: PackageSourceKind::Pacman,
            }));
            sink.emit_paced(input, &mut pacer).await;
        }

        let stored = || {
            let conn = rusqlite::Connection::open(&temp.store.config().db_path).unwrap();
            let count: i64 = conn
                .query_row("SELECT COUNT(DISTINCT title) FROM events", [], |row| {
                    row.get(0)
                })
                .unwrap();
            count.unsigned_abs()
        };
        let _ = tokio::time::timeout(Duration::from_secs(60), async {
            while stored() + sink.dropped_events_total() + events.dropped() < PACKAGES {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await;
        assert_eq!(
            (stored(), sink.dropped_events_total(), events.dropped()),
            (PACKAGES, 0, 0)
        );

        fan_in.stop().await.unwrap();
        shutdown.cancel();
        log.await.unwrap();
    }

    #[test]
    fn queue_faults_name_each_lost_kind() {
        assert!(queue_faults(0, 0).is_empty());
        assert_eq!(
            queue_faults(2, 3),
            vec![
                "2 alert inputs dropped because the queue was full in the last 10 min",
                "3 alert notifications skipped because the notification queue was full or stopped in the last 10 min",
            ]
        );
    }
}
