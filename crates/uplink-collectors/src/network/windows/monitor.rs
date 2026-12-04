//! [`WindowsNetworkMonitor`]: the network pillar's collector and backend on
//! Windows. Picks a source (see [`super::select`]), folds its events into a
//! [`FlowAggregator`], publishes a [`LiveView`] every `live_interval_ms`,
//! persists 1-minute rollups every `rollup_interval_secs` and emits
//! `AppIdentity` rows plus activity signals.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::sync::{broadcast, mpsc, watch, Mutex as AsyncMutex};
use tokio::task::JoinHandle;
use tokio::time::{Interval, MissedTickBehavior};
use uplink_core::collector::{Collector, CollectorError, CollectorHealth, PrivilegeMode};
use uplink_core::identity::{AppIdentity, ProcessKey};
use uplink_proto::alerts::AlertInput;
use uplink_proto::error::RemoteError;
use uplink_proto::network::{
    Command, ConfigureCommand, Event, FlowRollup, LiveView, NetworkCapabilities, NetworkSettings,
    ReadCommand, Response, Topic, Transport, MIN_LIVE_INTERVAL_MS, PILLAR,
};
use uplink_proto::query::UnixMs;

use super::super::common::{
    DnsObservation, DnsObserver, FlowAggregator, FlowBucket, FlowCounters, FlowEvent,
    FlowPersistence, FlowSource, OpenFlows,
};
use super::attribution::{unknown_app_ref, AppAttributor};
use super::etw::{EtwDnsObserver, EtwFlowSource, EtwSession, SESSION_NAME};
use super::events::unix_now_ms;
use super::hosts::HostResolver;
use super::live::{ActivityDetector, LiveViewBuilder};
use super::select::{SourceKind, SourceSelector};
use super::table::TableFlowSource;
use crate::error::PersistError;
use crate::network::throughput_watch::WatchThresholdFeed;
use crate::service::{
    settings_key, AlertSink, BackendContext, Enricher, PillarBackend, PillarBuildContext,
    SettingsStore,
};

pub const COLLECTOR_NAME: &str = "network.windows";

const FLOW_CHANNEL_CAPACITY: usize = 65_536;
const DNS_CHANNEL_CAPACITY: usize = 4_096;
const EVENT_BURST: usize = 4_096;

#[derive(Debug, Clone)]
pub struct MonitorOptions {
    pub session_name: String,
    pub table_poll_interval: Duration,
    /// Resolve Authenticode signers (cached, off the event path).
    pub resolve_signers: bool,
}

impl Default for MonitorOptions {
    fn default() -> Self {
        Self {
            session_name: SESSION_NAME.to_string(),
            table_poll_interval: TableFlowSource::DEFAULT_POLL_INTERVAL,
            resolve_signers: true,
        }
    }
}

fn read<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

fn write<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}

fn empty_live(capabilities: &NetworkCapabilities) -> LiveView {
    LiveView {
        ts_unix_ms: unix_now_ms(),
        window_ms: 0,
        apps: Vec::new(),
        flows: Vec::new(),
        capabilities: capabilities.clone(),
    }
}

fn normalize_settings(mut settings: NetworkSettings) -> NetworkSettings {
    settings.live_interval_ms = settings.live_interval_ms.max(MIN_LIVE_INTERVAL_MS);
    settings.rollup_interval_secs = settings.rollup_interval_secs.max(1);
    settings.live_idle_prune_secs = settings.clamped_live_idle_prune_secs();
    settings
}

/// Interval whose first tick is one period from now.
fn delayed_interval(period: Duration) -> Interval {
    let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
    interval
}

/// Interval whose first tick is immediate (the first live flush after a
/// start must not leave the view on its previous contents for a period).
fn immediate_interval(period: Duration) -> Interval {
    let mut interval = tokio::time::interval(period);
    interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
    interval
}

struct State {
    live: LiveView,
    capabilities: NetworkCapabilities,
    note: Option<String>,
    last_health: Option<CollectorHealth>,
}

enum ActiveSource {
    Etw {
        flows: EtwFlowSource,
        dns: EtwDnsObserver,
    },
    Table(TableFlowSource),
}

struct Running {
    source: ActiveSource,
    stop: watch::Sender<bool>,
    pump: JoinHandle<()>,
}

struct Inner {
    privilege_mode: PrivilegeMode,
    options: MonitorOptions,
    store: Arc<dyn FlowPersistence>,
    settings_store: Arc<dyn SettingsStore>,
    enricher: Arc<dyn Enricher>,
    alerts: AlertSink,
    throughput_watch: WatchThresholdFeed,
    selector: SourceSelector,
    etw: Arc<EtwSession>,
    settings: RwLock<NetworkSettings>,
    state: RwLock<State>,
    events: broadcast::Sender<Event>,
    running: AsyncMutex<Option<Running>>,
    /// Open-connection set handed from a stopped pump to the next one.
    carried_open: Mutex<Option<OpenFlows>>,
}

impl Inner {
    /// Replaces the live view's capabilities but keeps its flows and
    /// timestamp (the age of the data): a start/stop must not blank the
    /// view, the next flush replaces it.
    fn restamp_live(&self, capabilities: &NetworkCapabilities) {
        write(&self.state).live.capabilities = capabilities.clone();
    }

    fn health(&self) -> CollectorHealth {
        let state = read(&self.state);
        self.selector
            .health(&state.capabilities, state.note.as_deref())
    }

    /// Forwards health transitions to the alert engine.
    fn emit_health(&self) {
        let health = self.health();
        let changed = {
            let mut state = write(&self.state);
            let changed = state.last_health.as_ref() != Some(&health);
            state.last_health = Some(health.clone());
            changed
        };
        if changed {
            self.alerts.emit(AlertInput::CollectorHealth {
                collector: COLLECTOR_NAME.to_string(),
                health,
                ts_unix_ms: unix_now_ms(),
            });
        }
    }

    fn set_capabilities(&self, capabilities: NetworkCapabilities, note: Option<String>) {
        let changed = {
            let mut state = write(&self.state);
            let changed = state.capabilities != capabilities;
            state.capabilities = capabilities.clone();
            state.note = note;
            changed
        };
        if changed {
            let _ = self.events.send(Event::CapabilitiesChanged(capabilities));
        }
    }
}

/// Network collector + backend for Windows.
#[derive(Clone)]
pub struct WindowsNetworkMonitor {
    inner: Arc<Inner>,
}

impl WindowsNetworkMonitor {
    pub fn new(
        ctx: &PillarBuildContext,
        store: Arc<dyn FlowPersistence>,
        options: MonitorOptions,
    ) -> Self {
        let (events, _) = broadcast::channel(1_024);
        let capabilities = NetworkCapabilities::unavailable("not started");
        Self {
            inner: Arc::new(Inner {
                privilege_mode: ctx.privilege_mode,
                etw: EtwSession::new(options.session_name.clone()),
                options,
                store,
                settings_store: Arc::clone(&ctx.settings),
                enricher: Arc::clone(&ctx.enricher),
                alerts: ctx.alerts.for_source(),
                throughput_watch: ctx.throughput_watch.clone(),
                selector: SourceSelector,
                settings: RwLock::new(NetworkSettings::default()),
                state: RwLock::new(State {
                    live: empty_live(&capabilities),
                    capabilities,
                    note: None,
                    last_health: None,
                }),
                events,
                running: AsyncMutex::new(None),
                carried_open: Mutex::new(None),
            }),
        }
    }

    pub fn capabilities(&self) -> NetworkCapabilities {
        read(&self.inner.state).capabilities.clone()
    }

    pub fn live_view(&self) -> LiveView {
        read(&self.inner.state).live.clone()
    }

    pub fn etw_session(&self) -> &Arc<EtwSession> {
        &self.inner.etw
    }

    async fn start_table(
        &self,
        reason: Option<String>,
        events: mpsc::Sender<FlowEvent>,
    ) -> Result<(ActiveSource, NetworkCapabilities), CollectorError> {
        let reason = reason.unwrap_or_else(|| SourceSelector::UNPRIVILEGED_REASON.to_string());
        let table = TableFlowSource::new(reason, self.inner.options.table_poll_interval);
        table
            .start(events)
            .await
            .map_err(|err| CollectorError::StartFailed {
                name: COLLECTOR_NAME.to_string(),
                reason: err.to_string(),
            })?;
        let capabilities = table.capabilities();
        Ok((ActiveSource::Table(table), capabilities))
    }
}

#[async_trait]
impl Collector for WindowsNetworkMonitor {
    fn name(&self) -> &str {
        COLLECTOR_NAME
    }

    fn privilege_mode(&self) -> PrivilegeMode {
        self.inner.privilege_mode
    }

    async fn start(&self) -> Result<(), CollectorError> {
        let inner = &self.inner;
        let mut running = inner.running.lock().await;
        if running.is_some() {
            return Err(CollectorError::StartFailed {
                name: COLLECTOR_NAME.to_string(),
                reason: "already running".to_string(),
            });
        }
        let mut notes = Vec::new();
        let settings = match inner
            .settings_store
            .load_or_default::<NetworkSettings>(&settings_key(PILLAR, "settings"))
            .await
        {
            Ok(settings) => normalize_settings(settings),
            Err(err) => {
                notes.push(format!("settings unavailable, using defaults ({err})"));
                NetworkSettings::default()
            }
        };
        *write(&inner.settings) = settings;
        let known = match inner.store.known_app_ids().await {
            Ok(ids) => ids,
            Err(err) => {
                notes.push(format!("known apps unavailable ({err})"));
                Vec::new()
            }
        };

        let (flow_tx, flow_rx) = mpsc::channel(FLOW_CHANNEL_CAPACITY);
        let (dns_tx, dns_rx) = mpsc::channel(DNS_CHANNEL_CAPACITY);
        let selection = inner.selector.initial(inner.privilege_mode);
        let (source, capabilities) = match selection.kind {
            SourceKind::Etw => {
                let flows = EtwFlowSource::new(Arc::clone(&inner.etw));
                match flows.start(flow_tx.clone()).await {
                    Ok(()) => {
                        let dns = EtwDnsObserver::new(Arc::clone(&inner.etw));
                        if let Err(err) = dns.start(dns_tx.clone()).await {
                            notes.push(format!("DNS-Client observer unavailable ({err})"));
                        }
                        let capabilities = flows.capabilities();
                        (ActiveSource::Etw { flows, dns }, capabilities)
                    }
                    Err(err) => {
                        let fallback = inner.selector.after_etw_failure(&err);
                        self.start_table(fallback.degraded_reason, flow_tx.clone())
                            .await?
                    }
                }
            }
            SourceKind::ConnectionTable => {
                self.start_table(selection.degraded_reason, flow_tx.clone())
                    .await?
            }
        };
        let uses_etw = matches!(source, ActiveSource::Etw { .. });
        let note = (!notes.is_empty()).then(|| notes.join("; "));
        inner.restamp_live(&capabilities);
        inner.set_capabilities(capabilities, note);
        let carried = inner
            .carried_open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .unwrap_or_default();

        let (stop_tx, stop_rx) = watch::channel(false);
        let pump = Pump {
            inner: Arc::clone(inner),
            aggregator: FlowAggregator::default().with_open(carried),
            hosts: HostResolver::default(),
            attributor: Some(AppAttributor::windows(inner.options.resolve_signers)),
            deferred: Vec::new(),
            detector: ActivityDetector::new(known),
            static_notes: notes,
            persist_errors: 0,
            last_persist_error: None,
            uses_etw,
            _keepalive: (flow_tx, dns_tx),
        };
        let handle = tokio::spawn(pump.run(flow_rx, dns_rx, stop_rx));
        *running = Some(Running {
            source,
            stop: stop_tx,
            pump: handle,
        });
        drop(running);
        inner.emit_health();
        Ok(())
    }

    async fn stop(&self) -> Result<(), CollectorError> {
        let Some(running) = self.inner.running.lock().await.take() else {
            return Ok(());
        };
        let mut first_error = None;
        match &running.source {
            ActiveSource::Etw { flows, dns } => {
                if let Err(err) = dns.stop().await {
                    first_error.get_or_insert(err);
                }
                if let Err(err) = flows.stop().await {
                    first_error.get_or_insert(err);
                }
            }
            ActiveSource::Table(table) => {
                if let Err(err) = table.stop().await {
                    first_error.get_or_insert(err);
                }
            }
        }
        let _ = running.stop.send(true);
        let _ = running.pump.await;
        let capabilities = NetworkCapabilities::unavailable("stopped");
        self.inner.restamp_live(&capabilities);
        self.inner.set_capabilities(capabilities, None);
        self.inner.emit_health();
        match first_error {
            None => Ok(()),
            Some(err) => Err(CollectorError::StopFailed {
                name: COLLECTOR_NAME.to_string(),
                reason: err.to_string(),
            }),
        }
    }

    fn health(&self) -> CollectorHealth {
        self.inner.health()
    }
}

#[async_trait]
impl PillarBackend for WindowsNetworkMonitor {
    type Command = Command;
    type Topic = Topic;

    async fn handle(
        &self,
        command: Command,
        _ctx: &BackendContext,
    ) -> Result<Response, RemoteError> {
        let inner = &self.inner;
        match command {
            Command::Read(ReadCommand::Live) => Ok(Response::Live(self.live_view())),
            Command::Read(ReadCommand::Flows {
                query,
                app_identity_id,
            }) => Ok(Response::Flows(
                inner.store.query_flows(query, app_identity_id).await?,
            )),
            Command::Read(ReadCommand::TrafficHistory {
                app_identity_id,
                query,
            }) => Ok(Response::TrafficHistory(
                inner.store.traffic_history(app_identity_id, query).await?,
            )),
            Command::Read(ReadCommand::Apps { query }) => {
                Ok(Response::Apps(inner.store.list_apps(query).await?))
            }
            Command::Read(ReadCommand::Capabilities) => {
                Ok(Response::Capabilities(self.capabilities()))
            }
            Command::Read(ReadCommand::Settings) => {
                Ok(Response::Settings(read(&inner.settings).clone()))
            }
            Command::Configure(ConfigureCommand::SetSettings(settings)) => {
                let settings = normalize_settings(settings);
                inner
                    .settings_store
                    .save_typed(&settings_key(PILLAR, "settings"), &settings)
                    .await?;
                *write(&inner.settings) = settings;
                Ok(Response::Ack)
            }
        }
    }

    async fn subscribe(
        &self,
        topic: Topic,
        _ctx: &BackendContext,
    ) -> Result<mpsc::Receiver<Event>, RemoteError> {
        match topic {
            Topic::Live { interval_ms } => {
                let (tx, rx) = mpsc::channel(4);
                let inner = Arc::clone(&self.inner);
                let period =
                    Duration::from_millis(u64::from(interval_ms.max(MIN_LIVE_INTERVAL_MS)));
                tokio::spawn(async move {
                    let mut tick = tokio::time::interval(period);
                    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
                    loop {
                        tokio::select! {
                            _ = tx.closed() => break,
                            _ = tick.tick() => {
                                let view = read(&inner.state).live.clone();
                                if tx.send(Event::Live(view)).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                });
                Ok(rx)
            }
            Topic::Activity => {
                let (tx, rx) = mpsc::channel(256);
                let mut events = self.inner.events.subscribe();
                tokio::spawn(async move {
                    loop {
                        tokio::select! {
                            _ = tx.closed() => break,
                            received = events.recv() => match received {
                                Ok(event) => {
                                    if tx.send(event).await.is_err() {
                                        break;
                                    }
                                }
                                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                                Err(broadcast::error::RecvError::Closed) => break,
                            },
                        }
                    }
                });
                Ok(rx)
            }
        }
    }
}

/// Single task owning aggregation state.
struct Pump {
    inner: Arc<Inner>,
    aggregator: FlowAggregator,
    hosts: HostResolver,
    /// `None` only while moved into a blocking attribution call.
    attributor: Option<AppAttributor>,
    /// Completed rollup buckets of keys whose attribution is still pending,
    /// held back so their traffic lands on the resolved app.
    deferred: Vec<FlowBucket>,
    detector: ActivityDetector,
    static_notes: Vec<String>,
    persist_errors: u64,
    last_persist_error: Option<String>,
    uses_etw: bool,
    /// Keeps both channels open for the pump's lifetime.
    _keepalive: (mpsc::Sender<FlowEvent>, mpsc::Sender<DnsObservation>),
}

impl Pump {
    fn idle_prune_ms(&self) -> i64 {
        read(&self.inner.settings).live_idle_prune_ms()
    }

    fn intervals(&self) -> (u32, u32) {
        let settings = read(&self.inner.settings);
        (settings.live_interval_ms, settings.rollup_interval_secs)
    }

    async fn run(
        mut self,
        mut flows: mpsc::Receiver<FlowEvent>,
        mut dns: mpsc::Receiver<DnsObservation>,
        mut stop: watch::Receiver<bool>,
    ) {
        let (mut live_ms, mut rollup_secs) = self.intervals();
        // Whatever the source delivered while starting goes into the first,
        // immediate flush.
        while let Ok(event) = flows.try_recv() {
            self.aggregator.record(event);
        }
        let mut live_tick = immediate_interval(Duration::from_millis(u64::from(live_ms)));
        let mut rollup_tick = delayed_interval(Duration::from_secs(u64::from(rollup_secs)));
        let mut window_start = Instant::now();
        loop {
            tokio::select! {
                changed = stop.changed() => {
                    if changed.is_err() || *stop.borrow() {
                        break;
                    }
                }
                Some(event) = flows.recv() => {
                    self.aggregator.record(event);
                    for _ in 0..EVENT_BURST {
                        match flows.try_recv() {
                            Ok(event) => self.aggregator.record(event),
                            Err(_) => break,
                        }
                    }
                }
                Some(observation) = dns.recv() => self.hosts.observe_dns(&observation),
                _ = live_tick.tick() => {
                    let window_ms = u32::try_from(window_start.elapsed().as_millis())
                        .unwrap_or(u32::MAX)
                        .max(1);
                    window_start = Instant::now();
                    self.flush_live(window_ms).await;
                    let (new_live, new_rollup) = self.intervals();
                    if new_live != live_ms {
                        live_ms = new_live;
                        live_tick = delayed_interval(Duration::from_millis(u64::from(live_ms)));
                    }
                    if new_rollup != rollup_secs {
                        rollup_secs = new_rollup;
                        rollup_tick =
                            delayed_interval(Duration::from_secs(u64::from(rollup_secs)));
                    }
                }
                _ = rollup_tick.tick() => self.flush_rollups(false).await,
            }
        }
        while let Ok(event) = flows.try_recv() {
            self.aggregator.record(event);
        }
        self.flush_rollups(true).await;
        *self
            .inner
            .carried_open
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(self.aggregator.take_open());
    }

    fn app_ref(&self, key: &ProcessKey) -> uplink_proto::network::AppRef {
        self.attributor
            .as_ref()
            .and_then(|attributor| attributor.get(key))
            .map(|attribution| attribution.app.clone())
            .unwrap_or_else(|| unknown_app_ref(key))
    }

    /// Attributes unknown keys on a blocking thread and upserts new
    /// identities.
    async fn attribute(&mut self, keys: HashSet<ProcessKey>) {
        let missing: Vec<ProcessKey> = keys
            .into_iter()
            .filter(|key| {
                self.attributor
                    .as_ref()
                    .is_some_and(|attributor| attributor.get(key).is_none())
            })
            .collect();
        if missing.is_empty() {
            return;
        }
        let Some(mut attributor) = self.attributor.take() else {
            return;
        };
        let joined = tokio::task::spawn_blocking(move || {
            let created = attributor.resolve_all(missing, Instant::now());
            (attributor, created)
        })
        .await;
        let created = match joined {
            Ok((attributor, created)) => {
                self.attributor = Some(attributor);
                created
            }
            Err(_) => {
                self.attributor = Some(AppAttributor::windows(self.inner.options.resolve_signers));
                Vec::new()
            }
        };
        for identity in created {
            self.persist_identity(identity).await;
        }
    }

    async fn persist_identity(&mut self, identity: AppIdentity) {
        if let Err(err) = self.inner.store.upsert_identity(identity).await {
            self.note_persist_error(err);
        }
    }

    fn note_persist_error(&mut self, err: PersistError) {
        self.persist_errors += 1;
        self.last_persist_error = Some(err.to_string());
    }

    fn refresh_capabilities(&mut self) -> NetworkCapabilities {
        let mut notes = self.static_notes.clone();
        let mut capabilities = read(&self.inner.state).capabilities.clone();
        if self.uses_etw {
            match self.inner.etw.refresh_stats() {
                Ok(stats) => {
                    capabilities.events_lost = u64::from(stats.events_lost);
                    if stats.real_time_buffers_lost > 0 {
                        notes.push(format!(
                            "ETW real-time buffers lost: {}",
                            stats.real_time_buffers_lost
                        ));
                    }
                }
                Err(err) => notes.push(format!("ETW session stats unavailable ({err})")),
            }
            let counters = self.inner.etw.counters();
            if counters.decode_errors > 0 {
                notes.push(format!("ETW decode errors: {}", counters.decode_errors));
            }
            if counters.channel_dropped > 0 {
                notes.push(format!(
                    "events dropped (queue full): {}",
                    counters.channel_dropped
                ));
            }
            capabilities.dns_names_available = self.inner.etw.dns_attached();
        }
        if self.aggregator.dropped_events() > 0 {
            notes.push(format!(
                "events dropped (flow cap): {}",
                self.aggregator.dropped_events()
            ));
        }
        if self.persist_errors > 0 {
            notes.push(format!(
                "persistence errors: {} (last: {})",
                self.persist_errors,
                self.last_persist_error.as_deref().unwrap_or("")
            ));
        }
        let dropped = self.inner.alerts.take_interval_dropped();
        if dropped > 0 {
            notes.push(format!(
                "alert inputs dropped since the last check: {dropped}"
            ));
        }
        let note = (!notes.is_empty()).then(|| notes.join("; "));
        self.inner.set_capabilities(capabilities.clone(), note);
        capabilities
    }

    async fn flush_live(&mut self, window_ms: u32) {
        let now = unix_now_ms();
        let capabilities = self.refresh_capabilities();
        let measurable = capabilities.byte_counts_available;
        let flows = self
            .aggregator
            .live_snapshot(now, self.idle_prune_ms(), |_| measurable);
        self.attribute(flows.iter().map(|flow| flow.key.process).collect())
            .await;
        self.hosts.purge_expired(now);
        self.hosts
            .sync_enrichment_generation(self.inner.enricher.generation());
        let needs_enrichment = self
            .hosts
            .needs_enrichment(flows.iter().map(|flow| flow.key.remote_ip));
        if !needs_enrichment.is_empty() {
            let results = self.inner.enricher.enrich(&needs_enrichment).await;
            for (ip, result) in needs_enrichment.iter().zip(results) {
                self.hosts.record_enrichment(*ip, result);
            }
        }
        let view = LiveViewBuilder.build_live(
            &flows,
            |key| self.app_ref(key),
            &self.hosts,
            &capabilities,
            window_ms,
            now,
        );
        let settings = read(&self.inner.settings).clone();
        self.detector
            .set_watch_thresholds(self.inner.throughput_watch.thresholds());
        let activity = self.detector.detect(&view, &settings);
        write(&self.inner.state).live = view;
        for event in activity {
            let _ = self.inner.events.send(Event::Activity(event.clone()));
            self.inner.alerts.emit(AlertInput::Network(event));
        }
        self.inner.emit_health();
    }

    async fn flush_rollups(&mut self, all: bool) {
        let now = unix_now_ms();
        let mut buckets = std::mem::take(&mut self.deferred);
        if all {
            buckets.extend(self.aggregator.drain_all());
        } else {
            buckets.extend(self.aggregator.drain_completed(now));
        }
        if buckets.is_empty() {
            return;
        }
        self.attribute(buckets.iter().map(|bucket| bucket.key.process).collect())
            .await;
        // Pending keys resolve or fall back to the unknown identity within
        // the attributor's retry window, which bounds how long buckets wait.
        // The final flush writes everything as currently attributed.
        if !all {
            if let Some(attributor) = &self.attributor {
                let (pending, ready): (Vec<FlowBucket>, Vec<FlowBucket>) = buckets
                    .into_iter()
                    .partition(|bucket| attributor.is_pending(&bucket.key.process));
                self.deferred = pending;
                buckets = ready;
            }
            if buckets.is_empty() {
                return;
            }
        }
        let bytes = read(&self.inner.state).capabilities.byte_counts_available;
        type RowKey = (UnixMs, String, Transport, IpAddr, u16);
        let mut merged: HashMap<RowKey, FlowCounters> = HashMap::new();
        let mut apps: HashMap<String, ProcessKey> = HashMap::new();
        for bucket in &buckets {
            let app_id = self.app_ref(&bucket.key.process).app_identity_id;
            apps.entry(app_id.clone()).or_insert(bucket.key.process);
            merged
                .entry((
                    bucket.bucket_start_unix_ms,
                    app_id,
                    bucket.key.transport,
                    bucket.key.remote_ip,
                    bucket.key.remote_port,
                ))
                .or_default()
                .merge(&bucket.counters);
        }
        let rows: Vec<FlowRollup> = merged
            .into_iter()
            .map(
                |((bucket_start_unix_ms, app_identity_id, transport, ip, port), counters)| {
                    FlowRollup {
                        bucket_start_unix_ms,
                        app_identity_id,
                        transport,
                        remote: self.hosts.endpoint(ip, port, now),
                        bytes_sent: bytes.then_some(counters.bytes_sent),
                        bytes_recv: bytes.then_some(counters.bytes_recv),
                        connection_count: counters.connections,
                    }
                },
            )
            .collect();
        // Identities go first: rows reference them, and a key that is still
        // unattributed (pending at the final flush) maps to the unknown
        // identity, which may not have been persisted yet.
        let seen_at = uplink_core::time::now();
        let identities: Vec<AppIdentity> = apps
            .iter()
            .filter_map(|(app_id, key)| {
                let attributed = self
                    .attributor
                    .as_ref()
                    .and_then(|attributor| attributor.get(key));
                let mut identity = match attributed {
                    Some(attribution) => attribution.identity.clone(),
                    None if AppIdentity::is_unknown_id(app_id) => AppIdentity::unknown(seen_at),
                    None => return None,
                };
                identity.last_seen = seen_at;
                Some(identity)
            })
            .collect();
        for identity in identities {
            self.persist_identity(identity).await;
        }
        if let Err(err) = self.inner.store.record_rollups(rows).await {
            self.note_persist_error(err);
        }
    }
}
