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
use uplink_collectors::service::AlertSink;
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
    /// before alert evaluation, and alerts that fire are reported to it.
    pub fn with_events(mut self, events: EventSink) -> Self {
        self.hub.attach_events(events.clone());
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
            loop {
                tokio::select! {
                    _ = stop.cancelled() => break,
                    input = inputs.recv() => match input {
                        Some(input) => {
                            let started = Instant::now();
                            events.try_emit(from_alert_input(&input));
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
        if self.running.lock().is_none() {
            return CollectorHealth::Unavailable {
                reason: "not started".into(),
            };
        }
        let mut faults = self.hub.channel_faults();
        match self.sink.take_interval_dropped_total() {
            0 => {}
            dropped => faults.push(format!(
                "{dropped} alert inputs dropped because the queue was full since the last check"
            )),
        }
        match faults.is_empty() {
            true => CollectorHealth::Healthy,
            false => CollectorHealth::Degraded {
                reason: faults.join("; "),
            },
        }
    }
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
    }

    #[tokio::test]
    async fn receiving_ends_once_both_lanes_close() {
        let (sink, mut lanes) = InputLanes::open(1, 1);
        assert!(sink.emit(metric(1.0)));
        drop(sink);
        assert!(lanes.recv().await.is_some());
        assert!(lanes.recv().await.is_none());
    }
}
