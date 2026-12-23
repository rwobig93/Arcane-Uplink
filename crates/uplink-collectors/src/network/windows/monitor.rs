//! [`WindowsNetworkMonitor`]: the network pillar's collector and backend on
//! Windows. Picks a source (see [`super::select`]), folds its events into a
//! [`FlowAggregator`], publishes a [`LiveView`] every `live_interval_ms`,
//! persists 1-minute rollups every `rollup_interval_secs` and emits
//! `AppIdentity` rows plus activity signals.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::sync::{broadcast, mpsc, watch, Mutex as AsyncMutex, Notify};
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
    forward_activity, ActivityLag, DnsObservation, DnsObserver, FlowAggregator, FlowBucket,
    FlowCounters, FlowEvent, FlowPersistence, FlowSource, HeldRowCap, OpenFlows, PendingIdentities,
    PersistHealth, PersistJob, PersistQueue, PersistReport, PersistTotals, PERSIST_DRAIN_TIMEOUT,
    PERSIST_QUEUE_CAPACITY,
};
use super::super::enrich_worker::{EnrichedBatch, EnrichmentWorker};
use super::attribution::{unknown_app_ref, AppAttributor, Attribution};
use super::etw::{EtwDnsObserver, EtwFlowSource, EtwSession, SESSION_NAME};
use super::events::unix_now_ms;
use super::hosts::HostResolver;
use super::live::{ActivityDetector, LiveViewBuilder};
use super::select::{LossTotals, RecentLosses, SourceKind, SourceSelector};
use super::table::TableFlowSource;
use crate::health_window::HEALTH_WINDOW_MINUTES;
use crate::network::throughput_watch::WatchThresholdFeed;
use crate::service::{
    settings_key, AlertSink, BackendContext, Enricher, PillarBackend, PillarBuildContext,
    SettingsStore,
};

pub const COLLECTOR_NAME: &str = "network.windows";

/// Burst headroom for the kernel event queue (about 16 MB worst case).
const FLOW_CHANNEL_CAPACITY: usize = 262_144;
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

/// How long a one-shot live read keeps the pump building full views.
const LIVE_READ_DEMAND_MS: i64 = 5_000;
/// Longest a one-shot live read waits for the pump to build a full view.
const LIVE_READ_WAIT: Duration = Duration::from_secs(3);

/// Decrements the live subscriber count when the push task ends.
struct LiveSubscription(Arc<Inner>);

impl LiveSubscription {
    fn new(inner: &Arc<Inner>) -> Self {
        inner.live_subscribers.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(inner))
    }
}

impl Drop for LiveSubscription {
    fn drop(&mut self) {
        self.0.live_subscribers.fetch_sub(1, Ordering::SeqCst);
    }
}

struct State {
    live: Arc<LiveView>,
    /// `false` until the pump has flushed a real view: `live` is a placeholder
    /// before that and must not reach subscribers.
    live_flushed: bool,
    /// `false` when the last flush skipped the flow rows because nobody
    /// wanted them; such a view must not be served or pushed.
    live_full: bool,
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
    activity_lag: ActivityLag,
    running: AsyncMutex<Option<Running>>,
    /// Open-connection set handed from a stopped pump to the next one.
    carried_open: Mutex<Option<OpenFlows>>,
    /// Open `Topic::Live` streams.
    live_subscribers: AtomicUsize,
    /// Unix ms until which a one-shot live read keeps full views coming.
    live_read_until_ms: AtomicI64,
    /// Signalled after every flush that stored a view.
    live_published: Notify,
}

impl Inner {
    /// Replaces the live view's capabilities but keeps its flows and
    /// timestamp (the age of the data): a start/stop must not blank the
    /// view, the next flush replaces it.
    fn restamp_live(&self, capabilities: &NetworkCapabilities) {
        Arc::make_mut(&mut write(&self.state).live).capabilities = capabilities.clone();
    }

    /// Whether the next flush must build the flow rows.
    fn wants_full_live(&self, now_ms: i64) -> bool {
        self.live_subscribers.load(Ordering::SeqCst) > 0
            || now_ms < self.live_read_until_ms.load(Ordering::SeqCst)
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
                    live: Arc::new(empty_live(&capabilities)),
                    live_flushed: false,
                    live_full: true,
                    capabilities,
                    note: None,
                    last_health: None,
                }),
                events,
                activity_lag: ActivityLag::default(),
                running: AsyncMutex::new(None),
                carried_open: Mutex::new(None),
                live_subscribers: AtomicUsize::new(0),
                live_read_until_ms: AtomicI64::new(0),
                live_published: Notify::new(),
            }),
        }
    }

    pub fn capabilities(&self) -> NetworkCapabilities {
        read(&self.inner.state).capabilities.clone()
    }

    /// The latest full view. When the pump has been skipping flow rows, this
    /// asks it for a full view and waits (bounded) for the next flush.
    pub async fn live_view(&self) -> LiveView {
        let inner = &self.inner;
        let started = unix_now_ms();
        inner
            .live_read_until_ms
            .store(started + LIVE_READ_DEMAND_MS, Ordering::SeqCst);
        let deadline = tokio::time::Instant::now() + LIVE_READ_WAIT;
        loop {
            let published = inner.live_published.notified();
            tokio::pin!(published);
            published.as_mut().enable();
            {
                let state = read(&inner.state);
                if state.live_full || !state.live_flushed {
                    return state.live.as_ref().clone();
                }
            }
            if tokio::time::timeout_at(deadline, published).await.is_err() {
                return read(&inner.state).live.as_ref().clone();
            }
        }
    }

    /// The flushed full live view unless it equals the one last sent.
    fn unsent_live(
        inner: &Inner,
        last_sent: &Option<(UnixMs, NetworkCapabilities)>,
    ) -> Option<Arc<LiveView>> {
        let state = read(&inner.state);
        let unchanged = last_sent.as_ref().is_some_and(|(ts, capabilities)| {
            *ts == state.live.ts_unix_ms && *capabilities == state.live.capabilities
        });
        (state.live_flushed && state.live_full && !unchanged).then(|| Arc::clone(&state.live))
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

        let (stop_tx, stop_rx) = watch::channel(false);
        let pump = Pump::new(
            Arc::clone(inner),
            AppAttributor::windows(inner.options.resolve_signers),
            known,
            notes,
            uses_etw,
            PersistQueue::spawn(Arc::clone(&inner.store), PERSIST_QUEUE_CAPACITY),
            (flow_tx, dns_tx),
        );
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
            Command::Read(ReadCommand::Live) => Ok(Response::Live(self.live_view().await)),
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
            Command::Read(ReadCommand::MapSnapshot { query }) => Ok(Response::MapSnapshot(
                inner.store.map_snapshot(query).await?,
            )),
            Command::Read(ReadCommand::MapActivity { query }) => Ok(Response::MapActivity(
                inner.store.map_activity(query).await?,
            )),
            Command::Read(ReadCommand::FlowTable { query }) => {
                Ok(Response::FlowTable(inner.store.flow_table(query).await?))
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
                let subscription = LiveSubscription::new(&inner);
                let period =
                    Duration::from_millis(u64::from(interval_ms.max(MIN_LIVE_INTERVAL_MS)));
                tokio::spawn(async move {
                    let _subscription = subscription;
                    let mut tick = tokio::time::interval(period);
                    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
                    // Sent only when the pump produced something new, so a
                    // stalled pump reads as silence, not as fresh data.
                    let mut last_sent: Option<(UnixMs, NetworkCapabilities)> = None;
                    loop {
                        tokio::select! {
                            _ = tx.closed() => break,
                            _ = tick.tick() => {
                                let Some(view) = Self::unsent_live(&inner, &last_sent) else {
                                    continue;
                                };
                                last_sent = Some((view.ts_unix_ms, view.capabilities.clone()));
                                if tx.send(Event::Live(view.as_ref().clone())).await.is_err() {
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
                let events = self.inner.events.subscribe();
                let inner = Arc::clone(&self.inner);
                tokio::spawn(async move {
                    forward_activity(events, tx, &inner.activity_lag, || {
                        read(&inner.state).capabilities.clone()
                    })
                    .await;
                });
                Ok(rx)
            }
        }
    }
}

/// Result of one background attribution run; the attributor travels with it
/// because the blocking thread owns it while it works.
struct AttributionOutcome {
    attributor: AppAttributor,
    created: Vec<AppIdentity>,
    resolved: Vec<(ProcessKey, Attribution)>,
    /// Every key the run looked at, attributed or still pending.
    attempted: Vec<ProcessKey>,
    elapsed: Duration,
}

/// Single task owning aggregation state.
struct Pump {
    inner: Arc<Inner>,
    aggregator: FlowAggregator,
    hosts: HostResolver,
    enrichment: EnrichmentWorker,
    /// `None` only while moved into a background attribution run.
    attributor: Option<AppAttributor>,
    attribution: Option<JoinHandle<AttributionOutcome>>,
    /// Every attribution the pump has received, readable while the
    /// attributor is away; keys missing here show as the unknown process.
    resolved: HashMap<ProcessKey, Attribution>,
    /// Keys an attribution run has looked at. A live flow whose key is in
    /// neither map is new and joins the view once the run answers, rather
    /// than showing as the unknown process first.
    attempted: HashSet<ProcessKey>,
    /// `true` until this pump has published a view.
    first_flush: bool,
    /// Completed rollup buckets whose attribution has not resolved yet, held
    /// back so their traffic lands on the resolved app, plus buckets the
    /// queue had no room for. Bounded by `held_cap`.
    deferred: Vec<FlowBucket>,
    held_cap: HeldRowCap,
    detector: ActivityDetector,
    static_notes: Vec<String>,
    /// Store writes run on the queue's writer task, never on the drain path.
    persist: PersistQueue,
    persist_report: Arc<PersistReport>,
    persist_health: PersistHealth,
    /// Identities the queue had no room for; they are pushed ahead of any
    /// later batch so rows never commit before the identities they reference.
    pending_identities: PendingIdentities,
    /// Loss counters over a trailing window; only recent loss degrades health.
    recent_losses: RecentLosses,
    uses_etw: bool,
    /// Keeps both channels open for the pump's lifetime.
    _keepalive: (mpsc::Sender<FlowEvent>, mpsc::Sender<DnsObservation>),
}

impl Pump {
    /// How long a new pump's first flush waits for attribution so that its
    /// view is complete instead of replacing the previous one with fewer flows.
    const FIRST_ATTRIBUTION_WAIT: Duration = Duration::from_secs(1);

    /// Takes over the open set a previous pump left in `inner`.
    fn new(
        inner: Arc<Inner>,
        attributor: AppAttributor,
        known: Vec<String>,
        static_notes: Vec<String>,
        uses_etw: bool,
        persist: PersistQueue,
        keepalive: (mpsc::Sender<FlowEvent>, mpsc::Sender<DnsObservation>),
    ) -> Self {
        let carried = inner
            .carried_open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .unwrap_or_default();
        let now = Instant::now();
        let persist_report = persist.report();
        let recent_losses = RecentLosses::new(
            now,
            LossTotals {
                queue_dropped: if uses_etw {
                    inner.etw.counters().channel_dropped
                } else {
                    0
                },
                ..LossTotals::default()
            },
        );
        Self {
            aggregator: FlowAggregator::default().with_open(carried),
            hosts: HostResolver::default(),
            enrichment: EnrichmentWorker::spawn(Arc::clone(&inner.enricher)),
            attributor: Some(attributor),
            attribution: None,
            resolved: HashMap::new(),
            attempted: HashSet::new(),
            first_flush: true,
            deferred: Vec::new(),
            held_cap: HeldRowCap::default(),
            detector: ActivityDetector::new(known),
            static_notes,
            persist_health: PersistHealth::new(now, PersistTotals::read(&persist_report)),
            persist,
            persist_report,
            pending_identities: PendingIdentities::default(),
            recent_losses,
            uses_etw,
            _keepalive: keepalive,
            inner,
        }
    }

    fn idle_prune_ms(&self) -> i64 {
        read(&self.inner.settings).live_idle_prune_ms()
    }

    fn intervals(&self) -> (u32, u32) {
        let settings = read(&self.inner.settings);
        (settings.live_interval_ms, settings.rollup_interval_secs)
    }

    /// Duration past which a flush or background job is logged as slow.
    fn slow_threshold(&self) -> Duration {
        Duration::from_millis(u64::from(self.intervals().0) * 2)
    }

    /// Resolves when the running attribution finishes; never while none runs.
    async fn attribution_finished(
        job: &mut Option<JoinHandle<AttributionOutcome>>,
    ) -> Result<AttributionOutcome, tokio::task::JoinError> {
        match job {
            Some(handle) => handle.await,
            None => std::future::pending().await,
        }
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
                Some(batch) = self.enrichment.recv() => self.apply_enrichment(batch),
                joined = Self::attribution_finished(&mut self.attribution) => {
                    self.attribution = None;
                    self.apply_attribution(joined);
                    self.write_deferred();
                }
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
                _ = rollup_tick.tick() => self.flush_rollups(),
            }
        }
        while let Ok(event) = flows.try_recv() {
            self.aggregator.record(event);
        }
        let deadline = tokio::time::Instant::now() + PERSIST_DRAIN_TIMEOUT;
        self.flush_final(deadline).await;
        *self
            .inner
            .carried_open
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(self.aggregator.take_open());
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if !self.persist.close_and_drain(remaining).await {
            tracing::warn!(
                timeout_ms = PERSIST_DRAIN_TIMEOUT.as_millis() as u64,
                "network store writes still queued at stop were abandoned"
            );
        }
    }

    fn app_ref(&self, key: &ProcessKey) -> uplink_proto::network::AppRef {
        self.resolved
            .get(key)
            .map(|attribution| attribution.app.clone())
            .unwrap_or_else(|| unknown_app_ref(key))
    }

    /// Starts attributing the unknown keys among `keys` on a blocking
    /// thread. Does nothing while a run is active; the keys are offered
    /// again by the next flush.
    fn request_attribution(&mut self, keys: impl IntoIterator<Item = ProcessKey>) {
        if self.attribution.is_some() {
            return;
        }
        let missing: Vec<ProcessKey> = keys
            .into_iter()
            .filter(|key| !self.resolved.contains_key(key))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        if missing.is_empty() {
            return;
        }
        let Some(mut attributor) = self.attributor.take() else {
            return;
        };
        self.attribution = Some(tokio::task::spawn_blocking(move || {
            let started = Instant::now();
            let created = attributor.resolve_all(missing.iter().copied(), started);
            let resolved = missing
                .iter()
                .filter_map(|key| attributor.get(key).map(|found| (*key, found.clone())))
                .collect();
            AttributionOutcome {
                attributor,
                created,
                resolved,
                attempted: missing,
                elapsed: started.elapsed(),
            }
        }));
    }

    /// Takes a finished attribution run's results and queues the new
    /// identities.
    fn apply_attribution(&mut self, joined: Result<AttributionOutcome, tokio::task::JoinError>) {
        let outcome = match joined {
            Ok(outcome) => outcome,
            Err(err) => {
                tracing::warn!(%err, "network attribution task failed");
                self.attributor = Some(AppAttributor::windows(self.inner.options.resolve_signers));
                return;
            }
        };
        tracing::debug!(
            keys = outcome.resolved.len(),
            elapsed_ms = outcome.elapsed.as_millis() as u64,
            "network attribution finished"
        );
        if outcome.elapsed > self.slow_threshold() {
            tracing::warn!(
                elapsed_ms = outcome.elapsed.as_millis() as u64,
                "slow network attribution"
            );
        }
        self.attributor = Some(outcome.attributor);
        if self.resolved.len() + outcome.resolved.len() > AppAttributor::MAX_PROCESSES {
            self.resolved.clear();
        }
        self.resolved.extend(outcome.resolved);
        if self.attempted.len() + outcome.attempted.len() > AppAttributor::MAX_PROCESSES {
            self.attempted.clear();
        }
        self.attempted.extend(outcome.attempted);
        self.pending_identities.extend(outcome.created);
        self.push_pending_identities();
    }

    /// Waits for a running attribution and applies it.
    async fn settle_attribution(&mut self) {
        if let Some(handle) = self.attribution.take() {
            self.apply_attribution(handle.await);
        }
    }

    fn apply_enrichment(&mut self, batch: EnrichedBatch) {
        tracing::debug!(
            ips = batch.ips.len(),
            elapsed_ms = batch.elapsed.as_millis() as u64,
            "network enrichment finished"
        );
        if batch.elapsed > self.slow_threshold() {
            tracing::warn!(
                ips = batch.ips.len(),
                elapsed_ms = batch.elapsed.as_millis() as u64,
                "slow network enrichment"
            );
        }
        for (ip, result) in batch.ips.iter().zip(batch.results) {
            self.hosts.record_enrichment(*ip, result);
        }
    }

    /// Hands every pending identity to the writer as one job. `false` while
    /// the queue is full; they stay pending for the next attempt.
    fn push_pending_identities(&mut self) -> bool {
        if self.pending_identities.is_empty() {
            return true;
        }
        let identities = self.pending_identities.take();
        match self.persist.try_push(PersistJob::Batch {
            identities,
            rows: Vec::new(),
        }) {
            Ok(()) => true,
            Err(job) => {
                if let PersistJob::Batch { identities, .. } = job {
                    self.pending_identities.restore(identities);
                }
                false
            }
        }
    }

    fn refresh_capabilities(&mut self) -> NetworkCapabilities {
        let mut notes = self.static_notes.clone();
        let mut capabilities = read(&self.inner.state).capabilities.clone();
        let mut totals = LossTotals {
            flow_cap_dropped: self.aggregator.dropped_events(),
            ..LossTotals::default()
        };
        if self.uses_etw {
            match self.inner.etw.refresh_stats() {
                Ok(stats) => {
                    capabilities.events_lost = u64::from(stats.events_lost);
                    totals.events_lost = capabilities.events_lost;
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
            totals.queue_dropped = counters.channel_dropped;
            capabilities.dns_names_available = self.inner.etw.dns_attached();
        }
        let now = Instant::now();
        notes.extend(self.recent_losses.observe(now, totals).notes());
        notes.extend(self.persist_health.notes(now, &self.persist_report));
        notes.extend(self.inner.activity_lag.note(now));
        let dropped = self.inner.alerts.recent_dropped(now);
        if dropped > 0 {
            notes.push(format!(
                "alert inputs dropped in the last {HEALTH_WINDOW_MINUTES} minutes: {dropped}"
            ));
        }
        let note = (!notes.is_empty()).then(|| notes.join("; "));
        self.inner.set_capabilities(capabilities.clone(), note);
        capabilities
    }

    async fn flush_live(&mut self, window_ms: u32) {
        let started = Instant::now();
        let now = unix_now_ms();
        let capabilities = self.refresh_capabilities();
        let measurable = capabilities.byte_counts_available;
        let mut flows = self
            .aggregator
            .live_snapshot(now, self.idle_prune_ms(), |_| measurable);
        let keys: HashSet<ProcessKey> = flows
            .iter()
            .map(|flow| flow.key.process)
            .chain(self.deferred.iter().map(|bucket| bucket.key.process))
            .collect();
        self.request_attribution(keys);
        if self.first_flush {
            if let Some(job) = self.attribution.as_mut() {
                match tokio::time::timeout(Self::FIRST_ATTRIBUTION_WAIT, job).await {
                    Ok(joined) => {
                        self.attribution = None;
                        self.apply_attribution(joined);
                    }
                    Err(_) => return,
                }
            }
            self.first_flush = false;
        }
        flows.retain(|flow| {
            self.resolved.contains_key(&flow.key.process)
                || self.attempted.contains(&flow.key.process)
        });
        self.hosts.purge_expired(now);
        self.hosts
            .sync_enrichment_generation(self.inner.enricher.generation());
        let needs_enrichment = self
            .hosts
            .needs_enrichment(flows.iter().map(|flow| flow.key.remote_ip));
        if !needs_enrichment.is_empty() {
            self.hosts.mark_in_flight(&needs_enrichment);
            if let Err(rejected) = self.enrichment.submit(needs_enrichment) {
                self.hosts.release_in_flight(&rejected);
            }
        }
        let full = self.inner.wants_full_live(now);
        let mut view = if full {
            LiveViewBuilder.build_live(
                &flows,
                |key| self.app_ref(key),
                &self.hosts,
                &capabilities,
                window_ms,
                now,
            )
        } else {
            let detector = &self.detector;
            LiveViewBuilder.build_totals(
                &flows,
                |key| self.app_ref(key),
                &self.hosts,
                &capabilities,
                window_ms,
                now,
                |app| detector.is_new_app(&app.app_identity_id),
            )
        };
        let settings = read(&self.inner.settings).clone();
        self.detector
            .set_watch_thresholds(self.inner.throughput_watch.thresholds());
        let activity = self.detector.detect(&view, &settings);
        if !full {
            view.flows = Vec::new();
        }
        {
            let mut state = write(&self.inner.state);
            state.live = Arc::new(view);
            state.live_flushed = true;
            state.live_full = full;
        }
        self.inner.live_published.notify_waiters();
        for event in activity {
            let _ = self.inner.events.send(Event::Activity(event.clone()));
            self.inner.alerts.emit(AlertInput::Network(event));
        }
        self.inner.emit_health();
        let elapsed = started.elapsed();
        tracing::debug!(
            flows = flows.len(),
            elapsed_ms = elapsed.as_millis() as u64,
            "network live flush"
        );
        if elapsed > self.slow_threshold() {
            tracing::warn!(
                flows = flows.len(),
                elapsed_ms = elapsed.as_millis() as u64,
                "slow network live flush"
            );
        }
    }

    /// Moves completed buckets to the held set and queues the ready ones.
    fn flush_rollups(&mut self) {
        self.deferred
            .extend(self.aggregator.drain_completed(unix_now_ms()));
        if self.deferred.is_empty() {
            self.push_pending_identities();
            return;
        }
        let keys: Vec<ProcessKey> = self
            .deferred
            .iter()
            .map(|bucket| bucket.key.process)
            .collect();
        self.request_attribution(keys);
        self.write_deferred();
    }

    /// Shutdown flush: settles attribution and queues every bucket, waiting
    /// for queue room until `deadline`.
    async fn flush_final(&mut self, deadline: tokio::time::Instant) {
        self.settle_attribution().await;
        self.deferred.extend(self.aggregator.drain_all());
        if !self.deferred.is_empty() {
            let keys: Vec<ProcessKey> = self
                .deferred
                .iter()
                .map(|bucket| bucket.key.process)
                .collect();
            self.request_attribution(keys);
            self.settle_attribution().await;
        }
        // One job carries the held identities and every row, so no identity
        // is written twice.
        let rows = match self.take_batch(true) {
            Some((PersistJob::Batch { identities, rows }, _)) => {
                self.pending_identities.extend(identities);
                rows
            }
            _ => Vec::new(),
        };
        let identities = self.pending_identities.take();
        if identities.is_empty() && rows.is_empty() {
            return;
        }
        self.persist
            .push_until(PersistJob::Batch { identities, rows }, deadline)
            .await;
    }

    /// Queues the held-back buckets whose keys are attributed. When the
    /// queue is full they stay held (and the pending identities pending), so
    /// the next tick retries them merged with newer buckets; past the held
    /// cap the oldest buckets are dropped.
    fn write_deferred(&mut self) {
        self.push_deferred();
        self.held_cap.enforce(
            &mut self.deferred,
            |bucket| bucket.bucket_start_unix_ms,
            &self.persist_report,
        );
    }

    fn push_deferred(&mut self) {
        // Identities queued earlier must commit before rows that reference them.
        if !self.push_pending_identities() {
            return;
        }
        let Some((job, buckets)) = self.take_batch(false) else {
            return;
        };
        if self.persist.try_push(job).is_err() {
            self.deferred.extend(buckets);
        }
    }

    /// Takes the held-back buckets whose keys are attributed (all of them
    /// when `all`, unattributed keys as the unknown process) out of the held
    /// set and builds their store job; the buckets come back too so a
    /// refused job can be held again. Pending keys resolve or fall back to
    /// the unknown identity within the attributor's retry window, which
    /// bounds how long buckets wait.
    fn take_batch(&mut self, all: bool) -> Option<(PersistJob, Vec<FlowBucket>)> {
        let now = unix_now_ms();
        let held = std::mem::take(&mut self.deferred);
        let buckets = if all {
            held
        } else {
            let (ready, waiting): (Vec<FlowBucket>, Vec<FlowBucket>) = held
                .into_iter()
                .partition(|bucket| self.resolved.contains_key(&bucket.key.process));
            self.deferred = waiting;
            ready
        };
        if buckets.is_empty() {
            return None;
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
                let mut identity = match self.resolved.get(key) {
                    Some(attribution) => attribution.identity.clone(),
                    None if AppIdentity::is_unknown_id(app_id) => AppIdentity::unknown(seen_at),
                    None => return None,
                };
                identity.last_seen = seen_at;
                Some(identity)
            })
            .collect();
        Some((PersistJob::Batch { identities, rows }, buckets))
    }
}

#[cfg(test)]
mod tests;
