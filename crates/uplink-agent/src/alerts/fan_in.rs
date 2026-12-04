//! [`AlertFanIn`]: drains every pillar's `AlertSink` into the [`AlertsHub`].
//! Registered as a collector so it starts and stops with the host, and queue
//! drops and unusable encrypted channels show in `agent` status.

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

pub struct AlertFanIn {
    hub: Arc<AlertsHub>,
    sink: AlertSink,
    privilege_mode: PrivilegeMode,
    inputs: Arc<AsyncMutex<mpsc::Receiver<AlertInput>>>,
    events: EventSink,
    running: Mutex<Option<(CancellationToken, JoinHandle<()>)>>,
}

impl AlertFanIn {
    /// Returns the fan-in and the sink pillars emit into.
    pub fn new(
        hub: Arc<AlertsHub>,
        privilege_mode: PrivilegeMode,
        capacity: usize,
    ) -> (Self, AlertSink) {
        let (tx, rx) = mpsc::channel(capacity.max(1));
        let sink = AlertSink::new(tx).with_watched_series(hub.watched_series());
        let fan_in = Self {
            hub,
            sink: sink.clone(),
            privilege_mode,
            inputs: Arc::new(AsyncMutex::new(rx)),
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
        })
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
