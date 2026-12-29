//! Pillar service integration seam.
//!
//! `uplink-collectors` cannot implement `uplink_agent::dispatch::PillarService`
//! directly (the agent depends on this crate), so every pillar exposes:
//!
//! ```ignore
//! // crates/uplink-collectors/src/<pillar>/service.rs
//! pub fn build(
//!     ctx: &PillarBuildContext,
//!     store: Arc<dyn <PillarPersistence>>,
//! ) -> Result<PillarParts<proto::<pillar>::Command, proto::<pillar>::Topic>, BuildError>;
//! ```
//!
//! The single later integration step (in `uplink-agent`, not here) then:
//! 1. implements each persistence trait over `uplink-store`, [`SettingsStore`]
//!    over agent config and [`Enricher`] over `uplink-enrich`;
//! 2. adds one generic adapter `impl<C, T> PillarService for
//!    BackendService<C, T>` that forwards to [`PillarBackend`], converting
//!    `RequestContext` into [`BackendContext`];
//! 3. registers `parts.collectors` via `AgentHostBuilder::collector` and the
//!    adapter via `AgentHostBuilder::pillar`, and drains the [`AlertSink`]
//!    receiver into the alert engine.
//!
//! The UI's degraded (no agent) mode can call the same `build` functions and
//! drive [`PillarBackend`] in-process with `BackendContext { peer: None }`.

use std::collections::{HashMap, HashSet};
use std::marker::PhantomData;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::de::DeserializeOwned;
use serde::Serialize;
use thiserror::Error;
use tokio::sync::{mpsc, watch};
use uplink_core::collector::{Collector, PrivilegeMode};
use uplink_core::net_guard::ProxyRouter;
use uplink_proto::alerts::AlertInput;
use uplink_proto::codec::FrameCodec;
use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::pillar::{PillarCommand, PillarTopic};
use uplink_proto::reachability::HopEnrichment;
use uplink_proto::transport::PeerCredentials;

use crate::error::PersistError;
use crate::health_window::WindowedTally;
use crate::network::throughput_watch::WatchThresholdFeed;

/// Caller context handed to backends.
#[derive(Debug, Clone)]
pub struct BackendContext {
    /// `None` when driven in-process (degraded UI mode, tests).
    pub peer: Option<PeerCredentials>,
    pub protocol_version: u16,
}

impl BackendContext {
    pub fn in_process() -> Self {
        Self {
            peer: None,
            protocol_version: uplink_proto::handshake::PROTOCOL_VERSION,
        }
    }
}

/// A pillar's command/subscription handler. Mirrors
/// `uplink_agent::dispatch::PillarService`; authorisation has already
/// happened before any call reaches it.
#[async_trait]
pub trait PillarBackend: Send + Sync + 'static {
    type Command: PillarCommand;
    type Topic: PillarTopic;

    async fn handle(
        &self,
        command: Self::Command,
        ctx: &BackendContext,
    ) -> Result<<Self::Command as PillarCommand>::Response, RemoteError>;

    /// Event stream for `topic`; producers stop when `send` fails.
    async fn subscribe(
        &self,
        topic: Self::Topic,
        ctx: &BackendContext,
    ) -> Result<mpsc::Receiver<<Self::Topic as PillarTopic>::Event>, RemoteError>;
}

pub type SharedBackend<C, T> = Arc<dyn PillarBackend<Command = C, Topic = T>>;

/// What a pillar `build` function returns.
pub struct PillarParts<C: PillarCommand, T: PillarTopic> {
    pub backend: SharedBackend<C, T>,
    /// Collectors whose lifecycle/health the agent registry manages.
    pub collectors: Vec<Arc<dyn Collector>>,
}

impl<C: PillarCommand, T: PillarTopic> PillarParts<C, T> {
    pub fn new(backend: impl PillarBackend<Command = C, Topic = T>) -> Self {
        Self {
            backend: Arc::new(backend),
            collectors: Vec::new(),
        }
    }

    pub fn with_collector(mut self, collector: Arc<dyn Collector>) -> Self {
        self.collectors.push(collector);
        self
    }

    /// Placeholder used until the owning item implements the pillar.
    pub fn unimplemented() -> Self {
        Self::new(UnimplementedBackend::<C, T>::default())
    }
}

/// Shared dependencies for every pillar `build` function.
#[derive(Clone)]
pub struct PillarBuildContext {
    pub privilege_mode: PrivilegeMode,
    pub alerts: AlertSink,
    pub settings: Arc<dyn SettingsStore>,
    pub enricher: Arc<dyn Enricher>,
    /// Runtime-only throughput threshold for the network collectors.
    pub throughput_watch: WatchThresholdFeed,
    /// The agent's proxy setting, for the HTTP checks.
    pub proxy: ProxyRouter,
}

impl PillarBuildContext {
    /// Degraded, in-memory context (UI fallback without persistence, tests).
    pub fn in_memory(privilege_mode: PrivilegeMode) -> Self {
        Self {
            privilege_mode,
            alerts: AlertSink::disconnected(),
            settings: Arc::new(MemorySettingsStore::default()),
            enricher: Arc::new(NoEnrichment),
            throughput_watch: WatchThresholdFeed::default(),
            proxy: ProxyRouter::default(),
        }
    }
}

#[derive(Debug, Error)]
pub enum BuildError {
    #[error("pillar not supported on this platform")]
    UnsupportedPlatform,
    #[error("failed to build pillar: {0}")]
    Failed(String),
}

/// The queues an [`AlertSink`] feeds. Metric samples and events may share one
/// queue or use separate lanes.
#[derive(Debug, Clone)]
struct AlertLanes {
    metrics: mpsc::Sender<AlertInput>,
    events: mpsc::Sender<AlertInput>,
}

impl AlertLanes {
    fn lane_for(&self, input: &AlertInput) -> &mpsc::Sender<AlertInput> {
        match input {
            AlertInput::Metric { .. } => &self.metrics,
            _ => &self.events,
        }
    }
}

/// Admits one log line per interval, so a persistent fault cannot flood the
/// log.
#[derive(Debug)]
pub struct WarnGate {
    interval: Duration,
    last: Mutex<Option<Instant>>,
}

impl WarnGate {
    pub const fn new(interval: Duration) -> Self {
        Self {
            interval,
            last: Mutex::new(None),
        }
    }

    /// `true` when no call was admitted within the interval before `now`.
    pub fn admit_at(&self, now: Instant) -> bool {
        let mut last = self.last.lock().unwrap_or_else(|err| err.into_inner());
        let due = last.is_none_or(|at| now.saturating_duration_since(at) >= self.interval);
        if due {
            *last = Some(now);
        }
        due
    }

    pub fn admit(&self) -> bool {
        self.admit_at(Instant::now())
    }
}

/// Messages a broadcast subscriber missed because it fell behind, with a
/// rate-limited warning.
#[derive(Debug)]
pub struct LagCounter {
    subscriber: &'static str,
    missed: AtomicU64,
    warn: WarnGate,
}

impl LagCounter {
    pub const fn new(subscriber: &'static str, warn_interval: Duration) -> Self {
        Self {
            subscriber,
            missed: AtomicU64::new(0),
            warn: WarnGate::new(warn_interval),
        }
    }

    /// Counts `skipped` missed messages and warns unless a warning went out
    /// within the interval.
    pub fn record(&self, skipped: u64) {
        let total = self.missed.fetch_add(skipped, Ordering::Relaxed) + skipped;
        if self.warn.admit() {
            tracing::warn!(
                subscriber = self.subscriber,
                skipped,
                total,
                "subscriber lagged and missed messages"
            );
        }
    }

    /// Messages missed since creation.
    pub fn missed_total(&self) -> u64 {
        self.missed.load(Ordering::Relaxed)
    }
}

/// At most one lane-drop warning per lane in this interval.
const LANE_DROP_WARN_INTERVAL: Duration = Duration::from_secs(60);

/// Inputs dropped from one alert lane, with a rate-limited warning.
#[derive(Debug)]
struct LaneDrops {
    lane: &'static str,
    total: AtomicU64,
    warn: WarnGate,
}

impl LaneDrops {
    fn new(lane: &'static str) -> Self {
        Self {
            lane,
            total: AtomicU64::new(0),
            warn: WarnGate::new(LANE_DROP_WARN_INTERVAL),
        }
    }

    fn record(&self) {
        let total = self.total.fetch_add(1, Ordering::Relaxed) + 1;
        if self.warn.admit() {
            tracing::warn!(
                lane = self.lane,
                total,
                "alert input dropped because the lane queue is full"
            );
        }
    }
}

/// Per-lane drop counters shared by every clone of one sink.
#[derive(Debug)]
struct LaneDropCounters {
    metrics: LaneDrops,
    events: LaneDrops,
}

impl Default for LaneDropCounters {
    fn default() -> Self {
        Self {
            metrics: LaneDrops::new("metric"),
            events: LaneDrops::new("event"),
        }
    }
}

/// How long a queue may free no room before a burst stops waiting for it.
const PACE_STALL: Duration = Duration::from_secs(5);

const PACE_POLL: Duration = Duration::from_millis(5);

/// Holds a burst from one producer back to the speed its queue is drained at,
/// so that none of it is dropped. It leaves half of the queue to the other
/// producers, which do not wait. Once a queue frees no room for
/// [`PACE_STALL`], the producer goes on without waiting until it does.
#[derive(Debug, Default)]
pub struct Pacer {
    stalled: bool,
}

impl Pacer {
    pub async fn room_in<T>(&mut self, queue: &mpsc::Sender<T>) {
        let reserve = (queue.max_capacity() / 2).max(1);
        let mut free = queue.capacity();
        let mut freed_at = tokio::time::Instant::now();
        while free < reserve && !self.stalled && !queue.is_closed() {
            tokio::time::sleep(PACE_POLL).await;
            let before = std::mem::replace(&mut free, queue.capacity());
            if free > before {
                freed_at = tokio::time::Instant::now();
            }
            self.stalled = free < reserve && freed_at.elapsed() >= PACE_STALL;
        }
        if free >= reserve {
            self.stalled = false;
        }
    }
}

/// Non-blocking producer handle into the alert engine. Never blocks a
/// collection hot path: when the engine's queue is full the input is dropped
/// and counted. Plain clones share one source counter; [`AlertSink::for_source`]
/// gives a producer its own counter while the total stays shared. A producer
/// of bursts can wait instead with [`AlertSink::emit_paced`].
#[derive(Debug, Clone)]
pub struct AlertSink {
    tx: Option<AlertLanes>,
    /// Metric series an enabled rule uses; `None` means every series is wanted.
    watched: Option<watch::Receiver<Arc<HashSet<String>>>>,
    source: Arc<WindowedTally>,
    total: Arc<WindowedTally>,
    lane_drops: Arc<LaneDropCounters>,
}

impl AlertSink {
    /// Sink whose metric samples and events share one queue.
    pub fn new(tx: mpsc::Sender<AlertInput>) -> Self {
        Self::with_lanes(tx.clone(), tx)
    }

    /// Sink that queues metric samples on `metrics` and every other input on
    /// `events`, so a burst of samples cannot crowd out an event.
    pub fn with_lanes(metrics: mpsc::Sender<AlertInput>, events: mpsc::Sender<AlertInput>) -> Self {
        Self {
            tx: Some(AlertLanes { metrics, events }),
            watched: None,
            source: Arc::default(),
            total: Arc::default(),
            lane_drops: Arc::default(),
        }
    }

    /// Sink with no engine attached (degraded UI mode, tests).
    pub fn disconnected() -> Self {
        Self {
            tx: None,
            watched: None,
            source: Arc::default(),
            total: Arc::default(),
            lane_drops: Arc::default(),
        }
    }

    /// Same queue and total as `self`, with an independent per-source counter.
    pub fn for_source(&self) -> Self {
        Self {
            tx: self.tx.clone(),
            watched: self.watched.clone(),
            source: Arc::default(),
            total: self.total.clone(),
            lane_drops: self.lane_drops.clone(),
        }
    }

    /// Restricts [`AlertSink::emit_metric`] to the series in `watched`, which
    /// the engine keeps current as rules change.
    pub fn with_watched_series(mut self, watched: watch::Receiver<Arc<HashSet<String>>>) -> Self {
        self.watched = Some(watched);
        self
    }

    /// `false` when no enabled rule uses any series, so a producer can skip
    /// building its metric samples for the alert engine altogether.
    pub fn wants_metrics(&self) -> bool {
        self.watched
            .as_ref()
            .is_none_or(|watched| !watched.borrow().is_empty())
    }

    /// Queues one metric sample unless no enabled rule uses `series`.
    /// `true` if the sample was queued. The series name is copied only for a
    /// sample that is queued.
    pub fn emit_metric(&self, series: &str, value: f64, ts_unix_ms: i64) -> bool {
        let wanted = self
            .watched
            .as_ref()
            .is_none_or(|watched| watched.borrow().contains(series));
        wanted
            && self.emit(AlertInput::Metric {
                series: series.to_owned(),
                value,
                ts_unix_ms,
            })
    }

    /// `true` if the input was queued.
    pub fn emit(&self, input: AlertInput) -> bool {
        let Some(lanes) = &self.tx else {
            return false;
        };
        let is_metric = matches!(input, AlertInput::Metric { .. });
        match lanes.lane_for(&input).try_send(input) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.source.record();
                self.total.record();
                match is_metric {
                    true => self.lane_drops.metrics.record(),
                    false => self.lane_drops.events.record(),
                }
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }

    /// [`Self::emit`] for one input of a burst, once `pacer` finds room.
    pub async fn emit_paced(&self, input: AlertInput, pacer: &mut Pacer) -> bool {
        if let Some(lanes) = &self.tx {
            let lane = lanes.lane_for(&input);
            pacer.room_in(lane).await;
        }
        self.emit(input)
    }

    /// Inputs this source dropped because the engine queue was full, ever.
    pub fn dropped(&self) -> u64 {
        self.source.total()
    }

    /// Inputs dropped across every source, ever.
    pub fn dropped_total(&self) -> u64 {
        self.total.total()
    }

    /// Metric samples dropped across every source because the metric lane was
    /// full, ever.
    pub fn dropped_metrics_total(&self) -> u64 {
        self.lane_drops.metrics.total.load(Ordering::Relaxed)
    }

    /// Events dropped across every source because the event lane was full,
    /// ever.
    pub fn dropped_events_total(&self) -> u64 {
        self.lane_drops.events.total.load(Ordering::Relaxed)
    }

    /// This source's drops within the health window ending at `now`
    /// ([`crate::health_window::HEALTH_WINDOW`]). Never resets, so every
    /// health poller sees the same count.
    pub fn recent_dropped(&self, now: Instant) -> u64 {
        self.source.recent(now)
    }

    /// Drops across every source within the health window ending at `now`.
    /// Never resets, so every health poller sees the same count.
    pub fn recent_dropped_total(&self, now: Instant) -> u64 {
        self.total.recent(now)
    }
}

/// Opaque per-key settings storage (agent-protected config). Use
/// [`settings_key`] for keys and the typed helpers on `dyn SettingsStore`.
#[async_trait]
pub trait SettingsStore: Send + Sync {
    async fn load(&self, key: &str) -> Result<Option<Vec<u8>>, PersistError>;
    async fn save(&self, key: &str, value: Vec<u8>) -> Result<(), PersistError>;
}

/// `"<pillar>.<name>"`, e.g. `settings_key("network", "settings")`.
pub fn settings_key(pillar: &str, name: &str) -> String {
    format!("{pillar}.{name}")
}

impl dyn SettingsStore {
    /// Decodes the stored value, or `T::default()` when absent.
    pub async fn load_or_default<T: DeserializeOwned + Default>(
        &self,
        key: &str,
    ) -> Result<T, PersistError> {
        match self.load(key).await? {
            None => Ok(T::default()),
            Some(bytes) => FrameCodec::decode(&bytes)
                .map_err(|err| PersistError(format!("decoding settings '{key}': {err}"))),
        }
    }

    pub async fn save_typed<T: Serialize + Sync>(
        &self,
        key: &str,
        value: &T,
    ) -> Result<(), PersistError> {
        let bytes = FrameCodec::encode(value)
            .map_err(|err| PersistError(format!("encoding settings '{key}': {err}")))?;
        self.save(key, bytes).await
    }
}

/// In-memory [`SettingsStore`].
#[derive(Debug, Default)]
pub struct MemorySettingsStore {
    values: Mutex<HashMap<String, Vec<u8>>>,
}

#[async_trait]
impl SettingsStore for MemorySettingsStore {
    async fn load(&self, key: &str) -> Result<Option<Vec<u8>>, PersistError> {
        let values = self
            .values
            .lock()
            .map_err(|_| PersistError("settings lock poisoned".into()))?;
        Ok(values.get(key).cloned())
    }

    async fn save(&self, key: &str, value: Vec<u8>) -> Result<(), PersistError> {
        self.values
            .lock()
            .map_err(|_| PersistError("settings lock poisoned".into()))?
            .insert(key.to_string(), value);
        Ok(())
    }
}

/// ASN/GeoIP/rDNS lookups (implemented over `uplink_enrich::EnrichmentService`
/// by the integration step). Batch per flush/trace, never per event.
#[async_trait]
pub trait Enricher: Send + Sync {
    /// One result per input IP, in input order. Bogons return defaults.
    async fn enrich(&self, ips: &[IpAddr]) -> Vec<HopEnrichment>;

    /// What [`Self::enrich`] would return minus the slow lookups (host
    /// names), when that can be answered at once from local data. `None` when
    /// there is no faster partial answer.
    fn enrich_local(&self, _ips: &[IpAddr]) -> Option<Vec<HopEnrichment>> {
        None
    }

    /// Changes whenever previously returned results may be stale (for
    /// example after new databases are loaded). Callers that cache results
    /// drop them when the value differs from the one they filled at.
    fn generation(&self) -> u64 {
        0
    }
}

/// [`Enricher`] that knows nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoEnrichment;

#[async_trait]
impl Enricher for NoEnrichment {
    async fn enrich(&self, ips: &[IpAddr]) -> Vec<HopEnrichment> {
        vec![HopEnrichment::default(); ips.len()]
    }
}

/// Backend answering every command/subscription with `Unimplemented`.
pub struct UnimplementedBackend<C, T> {
    _types: PhantomData<fn() -> (C, T)>,
}

impl<C, T> Default for UnimplementedBackend<C, T> {
    fn default() -> Self {
        Self {
            _types: PhantomData,
        }
    }
}

fn unimplemented_error(pillar: &str) -> RemoteError {
    RemoteError::new(
        ErrorCode::Unimplemented,
        format!("pillar '{pillar}' is not implemented yet"),
    )
}

#[async_trait]
impl<C: PillarCommand, T: PillarTopic> PillarBackend for UnimplementedBackend<C, T> {
    type Command = C;
    type Topic = T;

    async fn handle(&self, _command: C, _ctx: &BackendContext) -> Result<C::Response, RemoteError> {
        Err(unimplemented_error(C::PILLAR))
    }

    async fn subscribe(
        &self,
        _topic: T,
        _ctx: &BackendContext,
    ) -> Result<mpsc::Receiver<T::Event>, RemoteError> {
        Err(unimplemented_error(C::PILLAR))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_proto::network;
    use uplink_proto::resources::{self, ResourceSettings};

    fn health_input() -> AlertInput {
        AlertInput::CollectorHealth {
            collector: "test".into(),
            health: uplink_core::collector::CollectorHealth::Healthy,
            ts_unix_ms: 0,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_paced_burst_leaves_room_for_other_producers() {
        let (tx, mut queue) = mpsc::channel(8);
        let sink = AlertSink::new(tx);
        let burst = async {
            let mut pacer = Pacer::default();
            for _ in 0..100 {
                assert!(sink.emit_paced(health_input(), &mut pacer).await);
            }
        };
        let drain = async {
            for _ in 0..100 {
                assert!(queue.len() <= 5, "{} queued", queue.len());
                tokio::time::sleep(Duration::from_secs(2)).await;
                assert!(queue.recv().await.is_some());
            }
        };
        tokio::join!(burst, drain);
        assert_eq!(sink.dropped_total(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_burst_waits_once_for_a_queue_that_is_not_drained_and_counts_its_drops() {
        let (tx, mut queue) = mpsc::channel(8);
        let sink = AlertSink::new(tx);
        let mut pacer = Pacer::default();
        let started = tokio::time::Instant::now();
        for _ in 0..100 {
            sink.emit_paced(health_input(), &mut pacer).await;
        }
        let waited = started.elapsed();
        assert!(
            waited >= PACE_STALL && waited < 2 * PACE_STALL,
            "{waited:?}"
        );
        assert_eq!(sink.dropped_total(), 92);

        while queue.try_recv().is_ok() {}
        assert!(sink.emit_paced(health_input(), &mut pacer).await);
        assert!(!pacer.stalled, "it waits again once the queue moves");

        drop(queue);
        let started = tokio::time::Instant::now();
        assert!(!sink.emit_paced(health_input(), &mut pacer).await);
        assert_eq!(started.elapsed(), Duration::ZERO, "nobody left to wait for");
    }

    #[tokio::test]
    async fn unimplemented_parts_refuse_everything() {
        let parts = PillarParts::<network::Command, network::Topic>::unimplemented();
        let ctx = BackendContext::in_process();
        let err = parts
            .backend
            .handle(network::Command::Read(network::ReadCommand::Live), &ctx)
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Unimplemented);
        assert!(err.message.contains("network"));
        let err = parts
            .backend
            .subscribe(network::Topic::Activity, &ctx)
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Unimplemented);
        assert!(parts.collectors.is_empty());
    }

    #[tokio::test]
    async fn alert_sink_counts_drops_when_full() {
        let (tx, mut rx) = mpsc::channel(1);
        let sink = AlertSink::new(tx);
        let input = || AlertInput::Metric {
            series: "resources.cpu.total_pct".into(),
            value: 1.0,
            ts_unix_ms: 0,
        };
        assert!(sink.emit(input()));
        assert!(!sink.emit(input()));
        assert_eq!(sink.clone().dropped(), 1);
        assert!(rx.recv().await.is_some());
        drop(rx);
        assert!(!sink.emit(input()));
        assert_eq!(sink.dropped(), 1);
        assert!(!AlertSink::disconnected().emit(input()));
    }

    fn metric() -> AlertInput {
        AlertInput::Metric {
            series: "x".into(),
            value: 1.0,
            ts_unix_ms: 0,
        }
    }

    #[tokio::test]
    async fn sources_count_their_own_drops_and_share_the_total() {
        let (tx, _rx) = mpsc::channel(1);
        let root = AlertSink::new(tx);
        let (network, reachability) = (root.for_source(), root.for_source());
        assert!(network.emit(metric()));
        assert!(!network.emit(metric()));
        for _ in 0..3 {
            assert!(!reachability.emit(metric()));
        }
        assert_eq!(network.dropped(), 1);
        assert_eq!(reachability.dropped(), 3);
        assert_eq!(root.dropped(), 0);
        assert_eq!(root.dropped_total(), 4);
        assert_eq!(network.dropped_total(), 4);
    }

    #[tokio::test]
    async fn an_event_still_queues_while_the_metric_lane_is_full() {
        let (metrics_tx, mut metrics_rx) = mpsc::channel(1);
        let (events_tx, mut events_rx) = mpsc::channel(1);
        let sink = AlertSink::with_lanes(metrics_tx, events_tx).for_source();
        assert!(sink.emit(metric()));
        assert!(!sink.emit(metric()), "the metric lane is full");
        let event = AlertInput::CollectorHealth {
            collector: "resources".into(),
            health: uplink_core::collector::CollectorHealth::Healthy,
            ts_unix_ms: 0,
        };
        assert!(sink.emit(event));
        assert!(matches!(
            events_rx.try_recv(),
            Ok(AlertInput::CollectorHealth { .. })
        ));
        assert!(matches!(
            metrics_rx.try_recv(),
            Ok(AlertInput::Metric { .. })
        ));
        assert_eq!(sink.dropped(), 1);
    }

    #[tokio::test]
    async fn drops_are_counted_per_lane_across_sources() {
        let (metrics_tx, _metrics) = mpsc::channel(1);
        let (events_tx, _events) = mpsc::channel(1);
        let root = AlertSink::with_lanes(metrics_tx, events_tx);
        let source = root.for_source();
        let health = || AlertInput::CollectorHealth {
            collector: "network".into(),
            health: uplink_core::collector::CollectorHealth::Healthy,
            ts_unix_ms: 0,
        };
        assert!(source.emit(metric()));
        assert!(!source.emit(metric()));
        assert!(!root.emit(metric()));
        assert!(root.emit(health()));
        assert!(!root.emit(health()));
        assert_eq!(root.dropped_metrics_total(), 2);
        assert_eq!(root.dropped_events_total(), 1);
        assert_eq!(source.dropped_metrics_total(), 2);
    }

    #[test]
    fn a_warn_gate_admits_once_per_interval() {
        let gate = WarnGate::new(Duration::from_secs(60));
        let start = Instant::now();
        assert!(gate.admit_at(start));
        assert!(!gate.admit_at(start + Duration::from_secs(59)));
        assert!(gate.admit_at(start + Duration::from_secs(60)));
        assert!(!gate.admit_at(start + Duration::from_secs(61)));
    }

    #[tokio::test]
    async fn a_source_drop_counts_in_total_and_in_the_window() {
        let (tx, _rx) = mpsc::channel(1);
        let sink = AlertSink::new(tx).for_source();
        assert!(sink.emit(metric()));
        assert!(!sink.emit(metric()));
        assert_eq!(sink.dropped(), 1);
        assert_eq!(sink.recent_dropped(std::time::Instant::now()), 1);
    }

    #[tokio::test]
    async fn every_health_poller_sees_a_drop_until_the_window_passes() {
        use crate::health_window::HEALTH_WINDOW;

        let (tx, _rx) = mpsc::channel(1);
        let root = AlertSink::new(tx);
        let (network, reachability) = (root.for_source(), root.for_source());
        assert!(network.emit(metric()));
        assert!(!reachability.emit(metric()));
        let now = std::time::Instant::now();
        for _poller in 0..2 {
            assert_eq!(reachability.recent_dropped(now), 1);
            assert_eq!(root.recent_dropped_total(now), 1);
        }
        assert_eq!(network.recent_dropped(now), 0);
        assert_eq!(reachability.recent_dropped(now + HEALTH_WINDOW), 0);
        assert_eq!(root.recent_dropped_total(now + HEALTH_WINDOW), 0);
        assert_eq!(root.dropped_total(), 1);
    }

    #[tokio::test]
    async fn metrics_are_skipped_for_unwatched_series() {
        let (tx, mut rx) = mpsc::channel(4);
        let (set, watched) = watch::channel(Arc::new(HashSet::new()));
        let sink = AlertSink::new(tx).with_watched_series(watched).for_source();
        assert!(!sink.wants_metrics());
        assert!(!sink.emit_metric("a", 1.0, 0));
        assert!(rx.try_recv().is_err());
        set.send_replace(Arc::new(HashSet::from(["a".to_string()])));
        assert!(sink.wants_metrics());
        assert!(sink.emit_metric("a", 1.0, 0));
        assert!(!sink.emit_metric("b", 1.0, 0));
        assert!(rx.try_recv().is_ok());
        assert!(rx.try_recv().is_err());
        assert_eq!(sink.dropped(), 0);
    }

    #[tokio::test]
    async fn typed_settings_round_trip_with_defaults() {
        let ctx = PillarBuildContext::in_memory(PrivilegeMode::Degraded);
        let key = settings_key(resources::PILLAR, "settings");
        let loaded: ResourceSettings = ctx.settings.load_or_default(&key).await.unwrap();
        assert_eq!(loaded, ResourceSettings::default());

        let custom = ResourceSettings {
            sample_interval_ms: 5_000,
            ..ResourceSettings::default()
        };
        ctx.settings.save_typed(&key, &custom).await.unwrap();
        let loaded: ResourceSettings = ctx.settings.load_or_default(&key).await.unwrap();
        assert_eq!(loaded, custom);

        ctx.settings.save(&key, vec![0xC1]).await.unwrap();
        assert!(ctx
            .settings
            .load_or_default::<ResourceSettings>(&key)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn no_enrichment_preserves_arity() {
        let ips = [IpAddr::from([192, 0, 2, 1]), IpAddr::from([192, 0, 2, 2])];
        assert_eq!(NoEnrichment.enrich(&ips).await.len(), 2);
    }
}
