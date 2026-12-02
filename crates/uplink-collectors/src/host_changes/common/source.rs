//! What an OS source implements and the handles the collector gives it.

use std::sync::Arc;

use async_trait::async_trait;
use thiserror::Error;
use tokio::sync::{watch, Notify};
use uplink_proto::alerts::AlertInput;
use uplink_proto::events::SystemFileWatch;
use uplink_proto::host_changes::{DeviceClass, DeviceInfo, HostChange};

use crate::service::AlertSink;

#[derive(Debug, Error)]
#[error("{0}")]
pub struct SourceError(pub String);

/// A point-in-time device inventory for some classes. The collector polls
/// [`InventorySource::scan`] and diffs it against the persisted baseline, so
/// a source only enumerates; it never decides what changed.
#[async_trait]
pub trait InventorySource: Send + Sync {
    fn name(&self) -> &'static str;

    /// Every class this source reports. A class is covered completely: a
    /// device of the class missing from `scan` counts as removed.
    fn classes(&self) -> &'static [DeviceClass];

    /// Every device of [`Self::classes`] present now. On error the covered
    /// classes are skipped for this round, so a failed enumeration is never
    /// read as devices disappearing.
    async fn scan(&self) -> Result<Vec<DeviceInfo>, SourceError>;

    /// Receives the handle a source can use to request an immediate rescan
    /// (device-arrival notifications). Sources that only poll ignore it.
    fn attach(&self, _wake: ScanWake) {}
}

/// A source that emits [`HostChange`]s as they happen instead of being
/// polled.
#[async_trait]
pub trait FileChangeSource: Send + Sync {
    fn name(&self) -> &'static str;

    /// Runs until `shutdown`, following `settings` as the watch list
    /// changes.
    async fn run(
        &self,
        settings: watch::Receiver<SystemFileWatch>,
        emitter: ChangeEmitter,
        shutdown: Shutdown,
    );
}

/// Requests an immediate inventory scan; cheap to clone, safe to call from
/// any thread.
#[derive(Debug, Clone, Default)]
pub struct ScanWake(Arc<Notify>);

impl ScanWake {
    pub fn notify(&self) {
        self.0.notify_one();
    }

    pub(crate) async fn notified(&self) {
        self.0.notified().await;
    }
}

/// Hands changes to the alert input channel, from where the agent records
/// them as events.
#[derive(Debug, Clone)]
pub struct ChangeEmitter {
    alerts: AlertSink,
}

impl ChangeEmitter {
    pub fn new(alerts: AlertSink) -> Self {
        Self { alerts }
    }

    /// `true` if the change was queued.
    pub fn emit(&self, change: HostChange) -> bool {
        self.alerts.emit(AlertInput::HostChange(change))
    }
}

/// Resolves once the collector is stopping.
#[derive(Debug, Clone)]
pub struct Shutdown {
    rx: watch::Receiver<bool>,
}

impl Shutdown {
    pub fn is_requested(&self) -> bool {
        *self.rx.borrow()
    }

    /// Also resolves when the collector is dropped.
    pub async fn wait(&mut self) {
        while !*self.rx.borrow_and_update() {
            if self.rx.changed().await.is_err() {
                return;
            }
        }
    }
}

/// The collector's end of a [`Shutdown`].
#[derive(Debug)]
pub struct ShutdownTrigger {
    tx: watch::Sender<bool>,
}

impl ShutdownTrigger {
    pub fn new() -> Self {
        Self {
            tx: watch::channel(false).0,
        }
    }

    pub fn shutdown(&self) -> Shutdown {
        Shutdown {
            rx: self.tx.subscribe(),
        }
    }

    pub fn trigger(&self) {
        self.tx.send_replace(true);
    }

    /// Re-arms for a later start.
    pub fn reset(&self) {
        self.tx.send_replace(false);
    }
}

impl Default for ShutdownTrigger {
    fn default() -> Self {
        Self::new()
    }
}
