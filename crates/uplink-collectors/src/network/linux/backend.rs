//! Linux network pillar backend + collector: source selection, the event
//! loop (1s live / rollup cadence), persistence and subscriptions.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinHandle;
use uplink_core::collector::{Collector, CollectorError, CollectorHealth, PrivilegeMode};
use uplink_core::identity::AppIdentity;
use uplink_proto::alerts::AlertInput;
use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::network::{
    ActivityEvent, CollectionMode, Command, ConfigureCommand, Event, FlowRollup, LiveView,
    NetworkCapabilities, NetworkSettings, ReadCommand, Response, Topic, MIN_LIVE_INTERVAL_MS,
    PILLAR,
};

use super::dns::capture::RawDnsCapture;
use super::dns::resolved::ResolvedMonitorObserver;
use super::dns::FallbackDnsObserver;
use super::ebpf::{object, EbpfFlowSource};
use super::engine::{LiveClock, NetworkEngine};
use super::identity::{AppResolver, SharedResolver};
use super::now_unix_ms;
use super::probe::{DnsBackend, EnvProbe, FlowBackend, SourcePlan};
use super::procfs::ProcFs;
use super::recovery::SourceRecovery;
use super::sockets::SocketTableSource;
use crate::network::common::{
    forward_activity, ActivityLag, DnsObservation, DnsObserver, FlowEvent, FlowPersistence,
    FlowSource, HeldRowCap, PendingIdentities, PersistHealth, PersistJob, PersistQueue,
    PersistReport, PersistTotals, PERSIST_DRAIN_TIMEOUT, PERSIST_QUEUE_CAPACITY,
};
use crate::network::enrich_worker::{EnrichedBatch, EnrichmentWorker};
use crate::network::live_slot::LiveSlot;
use crate::service::{settings_key, BackendContext, PillarBackend, PillarBuildContext};

pub const COLLECTOR_NAME: &str = "network.linux";

/// Collector health derived from capabilities. `faulted` marks a shortfall
/// with a real fault behind it (a flow source that failed to start,
/// persistence errors); any other shortfall is a limitation of this host -
/// eBPF blocked by the kernel, privileges or build, or an optional hook this
/// kernel lacks - and is reported as unsupported.
pub fn health_from(capabilities: &NetworkCapabilities, faulted: bool) -> CollectorHealth {
    let reason = capabilities.degraded_reason.clone();
    match capabilities.mode {
        CollectionMode::Unavailable => CollectorHealth::Unavailable {
            reason: reason.unwrap_or_else(|| "no network source available".into()),
        },
        CollectionMode::Full if reason.is_none() => CollectorHealth::Healthy,
        _ => {
            let reason = reason.unwrap_or_else(|| "reduced network visibility".into());
            if faulted {
                CollectorHealth::Degraded { reason }
            } else {
                CollectorHealth::unsupported(reason)
            }
        }
    }
}

fn join_reasons(parts: impl IntoIterator<Item = String>) -> Option<String> {
    let parts: Vec<String> = parts.into_iter().filter(|p| !p.is_empty()).collect();
    (!parts.is_empty()).then(|| parts.join("; "))
}

struct Running {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

pub struct Shared {
    ctx: PillarBuildContext,
    store: Arc<dyn FlowPersistence>,
    proc: ProcFs,
    resolver: SharedResolver,
    live: Arc<LiveSlot>,
    capabilities: Mutex<NetworkCapabilities>,
    /// Health of the last published capabilities.
    health: Mutex<CollectorHealth>,
    settings: watch::Sender<NetworkSettings>,
    events: broadcast::Sender<Event>,
    activity_lag: ActivityLag,
    running: tokio::sync::Mutex<Option<Running>>,
}

impl Shared {
    pub fn new(ctx: PillarBuildContext, store: Arc<dyn FlowPersistence>) -> Arc<Self> {
        let capabilities = NetworkCapabilities::unavailable("collector not started");
        Arc::new(Self {
            ctx,
            store,
            proc: ProcFs::default(),
            resolver: AppResolver::default().shared(),
            live: LiveSlot::new(LiveView {
                ts_unix_ms: now_unix_ms(),
                window_ms: 0,
                apps: Vec::new(),
                flows: Vec::new(),
                capabilities: capabilities.clone(),
            }),
            health: Mutex::new(health_from(&capabilities, false)),
            capabilities: Mutex::new(capabilities),
            settings: watch::Sender::new(NetworkSettings::default()),
            events: broadcast::channel(1_024).0,
            activity_lag: ActivityLag::default(),
            running: tokio::sync::Mutex::new(None),
        })
    }

    fn capabilities(&self) -> NetworkCapabilities {
        self.capabilities
            .lock()
            .map(|c| c.clone())
            .unwrap_or_else(|_| NetworkCapabilities::unavailable("state lock poisoned"))
    }

    fn health(&self) -> CollectorHealth {
        self.health
            .lock()
            .map(|h| h.clone())
            .unwrap_or_else(|_| CollectorHealth::Unavailable {
                reason: "state lock poisoned".into(),
            })
    }

    /// Publishes `capabilities`; `faulted` is as for [`health_from`].
    fn publish_capabilities(&self, capabilities: NetworkCapabilities, faulted: bool) {
        let caps_changed = match self.capabilities.lock() {
            Ok(mut current) if *current != capabilities => {
                *current = capabilities.clone();
                true
            }
            _ => false,
        };
        let health = health_from(&capabilities, faulted);
        let health_changed = match self.health.lock() {
            Ok(mut current) if *current != health => {
                *current = health.clone();
                true
            }
            _ => false,
        };
        if caps_changed {
            let _ = self
                .events
                .send(Event::CapabilitiesChanged(capabilities.clone()));
        }
        if caps_changed || health_changed {
            self.ctx.alerts.emit(AlertInput::CollectorHealth {
                collector: COLLECTOR_NAME.into(),
                health,
                ts_unix_ms: now_unix_ms(),
            });
        }
    }

    fn publish_activity(&self, activity: ActivityEvent) {
        self.ctx.alerts.emit(AlertInput::Network(activity.clone()));
        let _ = self.events.send(Event::Activity(activity));
    }

    async fn start_flow_source(
        &self,
        plan: &SourcePlan,
        probe: &EnvProbe,
        events: &mpsc::Sender<FlowEvent>,
    ) -> (Option<Arc<dyn FlowSource>>, Vec<String>) {
        let mut failures = Vec::new();
        let mut object = if plan.flow.contains(&FlowBackend::Ebpf) {
            object::locate()
        } else {
            None
        };
        // Root in privileged mode may map every user's sockets.
        let uid_filter = (self.ctx.privilege_mode == PrivilegeMode::Degraded || probe.euid != 0)
            .then_some(probe.euid);
        for backend in &plan.flow {
            let built: Result<Arc<dyn FlowSource>, _> = match backend {
                FlowBackend::Ebpf => match object.take() {
                    Some(obj) => Ok(Arc::new(EbpfFlowSource::new(
                        obj,
                        self.resolver.clone(),
                        self.proc.clone(),
                    )) as Arc<dyn FlowSource>),
                    None => Err(crate::error::SourceError::Unavailable(
                        "eBPF object not available".into(),
                    )),
                },
                FlowBackend::SockDiag => {
                    SocketTableSource::sock_diag(self.proc.clone(), uid_filter)
                        .map(|s| Arc::new(s) as Arc<dyn FlowSource>)
                }
                FlowBackend::ProcNet => SocketTableSource::proc_net(self.proc.clone(), uid_filter)
                    .map(|s| Arc::new(s) as Arc<dyn FlowSource>),
            };
            let started = match built {
                Ok(source) => source.start(events.clone()).await.map(|()| source),
                Err(err) => Err(err),
            };
            match started {
                Ok(source) => return (Some(source), failures),
                Err(err) => failures.push(format!("{backend:?}: {err}")),
            }
        }
        (None, failures)
    }

    /// The capabilities to publish, and whether any reason in them is a fault
    /// rather than a limitation of this host (see [`health_from`]).
    fn compose_capabilities(
        &self,
        plan: &SourcePlan,
        flow: Option<&Arc<dyn FlowSource>>,
        failures: &[String],
        dns_ok: bool,
        dropped: u64,
        fault_notes: &[String],
    ) -> (NetworkCapabilities, bool) {
        let Some(flow) = flow else {
            let caps = NetworkCapabilities::unavailable(
                join_reasons(
                    plan.ebpf_blockers
                        .iter()
                        .cloned()
                        .chain(failures.iter().cloned()),
                )
                .unwrap_or_else(|| "no network source available".into()),
            );
            return (caps, true);
        };
        let mut caps = flow.capabilities();
        let mut reasons = Vec::new();
        let mut faulted = !fault_notes.is_empty();
        if caps.mode != CollectionMode::Full {
            reasons.extend(plan.ebpf_blockers.iter().cloned());
            reasons.extend(failures.iter().cloned());
            faulted |= !failures.is_empty();
        }
        reasons.extend(plan.warnings.iter().cloned());
        reasons.extend(caps.degraded_reason.take());
        reasons.extend(fault_notes.iter().cloned());
        caps.degraded_reason = join_reasons(reasons);
        caps.dns_names_available = dns_ok;
        caps.events_lost = caps.events_lost.saturating_add(dropped);
        (caps, faulted)
    }
}

pub struct LinuxNetworkBackend(Arc<Shared>);

impl LinuxNetworkBackend {
    pub fn new(shared: Arc<Shared>) -> Self {
        Self(shared)
    }
}

#[async_trait]
impl PillarBackend for LinuxNetworkBackend {
    type Command = Command;
    type Topic = Topic;

    async fn handle(
        &self,
        command: Command,
        _ctx: &BackendContext,
    ) -> Result<Response, RemoteError> {
        let shared = &self.0;
        Ok(match command {
            Command::Read(ReadCommand::Live) => {
                Response::Live(shared.live.read(now_unix_ms()).await)
            }
            Command::Read(ReadCommand::Flows {
                query,
                app_identity_id,
            }) => Response::Flows(shared.store.query_flows(query, app_identity_id).await?),
            Command::Read(ReadCommand::TrafficHistory {
                app_identity_id,
                query,
            }) => Response::TrafficHistory(
                shared.store.traffic_history(app_identity_id, query).await?,
            ),
            Command::Read(ReadCommand::Apps { query }) => {
                Response::Apps(shared.store.list_apps(query).await?)
            }
            Command::Read(ReadCommand::MapSnapshot { query }) => {
                Response::MapSnapshot(shared.store.map_snapshot(query).await?)
            }
            Command::Read(ReadCommand::MapActivity { query }) => {
                Response::MapActivity(shared.store.map_activity(query).await?)
            }
            Command::Read(ReadCommand::FlowTable { query }) => {
                Response::FlowTable(shared.store.flow_table(query).await?)
            }
            Command::Read(ReadCommand::Capabilities) => {
                Response::Capabilities(shared.capabilities())
            }
            Command::Read(ReadCommand::Settings) => {
                Response::Settings(shared.settings.borrow().clone())
            }
            Command::Configure(ConfigureCommand::SetSettings(settings)) => {
                settings
                    .validate()
                    .map_err(|reason| RemoteError::new(ErrorCode::BadRequest, reason))?;
                let settings = settings.clamped();
                shared
                    .ctx
                    .settings
                    .save_typed(&settings_key(PILLAR, "settings"), &settings)
                    .await?;
                shared.settings.send_replace(settings);
                Response::Ack
            }
        })
    }

    async fn subscribe(
        &self,
        topic: Topic,
        _ctx: &BackendContext,
    ) -> Result<mpsc::Receiver<Event>, RemoteError> {
        let shared = self.0.clone();
        Ok(match topic {
            Topic::Live { interval_ms } => {
                let period =
                    Duration::from_millis(u64::from(interval_ms.max(MIN_LIVE_INTERVAL_MS)));
                shared.live.subscribe(period)
            }
            Topic::Activity => {
                let (tx, rx) = mpsc::channel(64);
                let events = shared.events.subscribe();
                tokio::spawn(async move {
                    forward_activity(events, tx, &shared.activity_lag, || shared.capabilities())
                        .await;
                });
                rx
            }
        })
    }
}

pub struct LinuxNetworkCollector(Arc<Shared>);

impl LinuxNetworkCollector {
    pub fn new(shared: Arc<Shared>) -> Self {
        Self(shared)
    }
}

#[async_trait]
impl Collector for LinuxNetworkCollector {
    fn name(&self) -> &str {
        COLLECTOR_NAME
    }

    fn privilege_mode(&self) -> PrivilegeMode {
        self.0.ctx.privilege_mode
    }

    async fn start(&self) -> Result<(), CollectorError> {
        let shared = self.0.clone();
        let mut running = shared.running.lock().await;
        if running.is_some() {
            return Err(CollectorError::StartFailed {
                name: COLLECTOR_NAME.into(),
                reason: "already running".into(),
            });
        }
        let settings = shared
            .ctx
            .settings
            .load_or_default::<NetworkSettings>(&settings_key(PILLAR, "settings"))
            .await
            .unwrap_or_default()
            .clamped();
        shared.settings.send_replace(settings.clone());
        let known = shared.store.known_app_ids().await.unwrap_or_default();

        let object_available = object::embedded()
            || (cfg!(debug_assertions) && std::env::var_os(object::OBJECT_ENV).is_some())
            || std::path::Path::new(object::INSTALLED_OBJECT).exists();
        let probe = EnvProbe::gather(&shared.proc, object_available);
        let plan = SourcePlan::select(&probe, shared.ctx.privilege_mode);
        for blocker in &plan.ebpf_blockers {
            tracing::warn!(%blocker, "eBPF network source not used");
        }

        let (flow_tx, flow_rx) = mpsc::channel(FLOW_CHANNEL_CAPACITY);
        let (flow, failures) = shared.start_flow_source(&plan, &probe, &flow_tx).await;
        drop(flow_tx);

        let dns = Arc::new(FallbackDnsObserver::new(
            plan.dns
                .iter()
                .map(|backend| match backend {
                    DnsBackend::ResolvedMonitor => {
                        Box::new(ResolvedMonitorObserver::default()) as Box<dyn DnsObserver>
                    }
                    DnsBackend::RawCapture => Box::new(RawDnsCapture::default()),
                })
                .collect(),
        ));
        let (dns_tx, dns_rx) = mpsc::channel(DNS_CHANNEL_CAPACITY);
        let dns_ok = dns.start(dns_tx).await.is_ok();

        let (capabilities, faulted) =
            shared.compose_capabilities(&plan, flow.as_ref(), &failures, dns_ok, 0, &[]);
        shared.publish_capabilities(capabilities.clone(), faulted);
        let engine = NetworkEngine::new(settings, known, capabilities);

        let (stop_tx, stop_rx) = watch::channel(false);
        let task = tokio::spawn(run_loop(
            shared.clone(),
            engine,
            RunInputs {
                plan,
                probe,
                failures,
                dns_ok,
                flow,
                flow_rx,
                dns,
                dns_rx,
                stop: stop_rx,
            },
        ));
        *running = Some(Running {
            stop: stop_tx,
            task,
        });
        Ok(())
    }

    async fn stop(&self) -> Result<(), CollectorError> {
        let Some(running) = self.0.running.lock().await.take() else {
            return Ok(());
        };
        let _ = running.stop.send(true);
        let _ = running.task.await;
        self.0
            .publish_capabilities(NetworkCapabilities::unavailable("collector stopped"), false);
        Ok(())
    }

    fn health(&self) -> CollectorHealth {
        self.0.health()
    }
}

const FLOW_CHANNEL_CAPACITY: usize = 16_384;
const DNS_CHANNEL_CAPACITY: usize = 4_096;

struct RunInputs {
    plan: SourcePlan,
    probe: EnvProbe,
    failures: Vec<String>,
    /// Whether the DNS observer is running now.
    dns_ok: bool,
    flow: Option<Arc<dyn FlowSource>>,
    flow_rx: mpsc::Receiver<FlowEvent>,
    dns: Arc<FallbackDnsObserver>,
    dns_rx: mpsc::Receiver<DnsObservation>,
    stop: watch::Receiver<bool>,
}

/// The sources' receivers and restart schedules while the loop runs. A
/// source that stops while running closes its channel; one that never
/// started is left alone.
struct Sources {
    flow_open: bool,
    dns_open: bool,
    flow: SourceRecovery,
    dns: SourceRecovery,
}

impl Sources {
    fn new(inputs: &RunInputs) -> Self {
        Self {
            flow_open: inputs.flow.is_some(),
            dns_open: inputs.dns_ok,
            flow: SourceRecovery::default(),
            dns: SourceRecovery::default(),
        }
    }

    fn flow_stopped(&mut self, now: Instant) {
        tracing::warn!("network flow source stopped; restarting");
        self.flow_open = false;
        self.flow.stopped(now);
    }

    fn dns_stopped(&mut self, inputs: &mut RunInputs, now: Instant) {
        tracing::warn!("DNS name source stopped; restarting");
        self.dns_open = false;
        inputs.dns_ok = false;
        self.dns.stopped(now);
    }

    fn notes(&self, now: Instant) -> impl Iterator<Item = String> + use<'_> {
        [
            (&self.flow, "network flow source stopped unexpectedly"),
            (&self.dns, "DNS name source stopped unexpectedly"),
        ]
        .into_iter()
        .filter(move |(recovery, _)| recovery.is_faulted(now))
        .map(|(_, note)| note.to_string())
    }

    async fn restart_due(&mut self, shared: &Shared, inputs: &mut RunInputs, now: Instant) {
        if self.flow.is_due(now) {
            if let Some(old) = &inputs.flow {
                let _ = old.stop().await;
            }
            let (tx, rx) = mpsc::channel(FLOW_CHANNEL_CAPACITY);
            let (flow, failures) = shared
                .start_flow_source(&inputs.plan, &inputs.probe, &tx)
                .await;
            match flow {
                Some(flow) => {
                    inputs.flow = Some(flow);
                    inputs.flow_rx = rx;
                    inputs.failures = failures;
                    self.flow_open = true;
                    self.flow.restarted(now);
                }
                None => self.flow.stopped(now),
            }
        }
        if self.dns.is_due(now) {
            let _ = inputs.dns.stop().await;
            let (tx, rx) = mpsc::channel(DNS_CHANNEL_CAPACITY);
            if inputs.dns.start(tx).await.is_ok() {
                inputs.dns_rx = rx;
                inputs.dns_ok = true;
                self.dns_open = true;
                self.dns.restarted(now);
            } else {
                self.dns.stopped(now);
            }
        }
    }
}

fn record_flow(shared: &Shared, engine: &Mutex<NetworkEngine>, event: FlowEvent) {
    // The resolver stays locked while the engine borrows the app from it.
    let activity = {
        let Ok(mut resolver) = shared.resolver.lock() else {
            return;
        };
        let app = resolver.observe(event.key.process, None);
        engine
            .lock()
            .ok()
            .and_then(|mut e| e.record_flow(event, app))
    };
    if let Some(activity) = activity {
        shared.publish_activity(activity);
    }
}

/// Completed (or, with `flush_all`, every) rollup row and the identities
/// active since the last call. The engine lock is released on return.
fn drain_engine(
    engine: &Mutex<NetworkEngine>,
    flush_all: bool,
) -> (Vec<FlowRollup>, Vec<AppIdentity>) {
    match engine.lock() {
        Ok(mut e) => (
            e.drain_rollups(now_unix_ms(), flush_all),
            e.take_identities(uplink_core::time::now()),
        ),
        Err(_) => (Vec::new(), Vec::new()),
    }
}

/// Hands rollups and identities to the store writer task without ever
/// waiting on the store. Whatever the queue has no room for stays held and
/// goes with the next tick, identities ahead of rows; past the held cap the
/// oldest rows are dropped.
struct Persister {
    queue: PersistQueue,
    report: Arc<PersistReport>,
    health: PersistHealth,
    pending_identities: PendingIdentities,
    held: Vec<FlowRollup>,
    cap: HeldRowCap,
}

impl Persister {
    fn new(queue: PersistQueue, now: Instant) -> Self {
        let report = queue.report();
        Self {
            health: PersistHealth::new(now, PersistTotals::read(&report)),
            queue,
            report,
            pending_identities: PendingIdentities::default(),
            held: Vec::new(),
            cap: HeldRowCap::default(),
        }
    }

    fn submit(&mut self, rows: Vec<FlowRollup>, identities: Vec<AppIdentity>) {
        self.pending_identities.extend(identities);
        self.held.extend(rows);
        if let Some(job) = self.take_job() {
            if let Err(job) = self.queue.try_push(job) {
                self.put_back(job);
            }
        }
        self.cap
            .enforce(&mut self.held, |row| row.bucket_start_unix_ms, &self.report);
    }

    /// One batch with every pending identity ahead of every held row.
    fn take_job(&mut self) -> Option<PersistJob> {
        if self.pending_identities.is_empty() && self.held.is_empty() {
            return None;
        }
        Some(PersistJob::Batch {
            identities: self.pending_identities.take(),
            rows: std::mem::take(&mut self.held),
        })
    }

    fn put_back(&mut self, job: PersistJob) {
        if let PersistJob::Batch { identities, rows } = job {
            self.pending_identities.restore(identities);
            let newer = std::mem::replace(&mut self.held, rows);
            self.held.extend(newer);
        }
    }

    /// Health notes for the store writes within the trailing window.
    fn notes(&mut self, now: Instant) -> Vec<String> {
        self.health.notes(now, &self.report)
    }

    /// Final flush: queues everything still held, waiting for room, then
    /// waits for the writer, all within [`PERSIST_DRAIN_TIMEOUT`].
    async fn finish(mut self, rows: Vec<FlowRollup>, identities: Vec<AppIdentity>) {
        let deadline = tokio::time::Instant::now() + PERSIST_DRAIN_TIMEOUT;
        self.pending_identities.extend(identities);
        self.held.extend(rows);
        if let Some(job) = self.take_job() {
            self.queue.push_until(job, deadline).await;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if !self.queue.close_and_drain(remaining).await {
            tracing::warn!(
                timeout_ms = PERSIST_DRAIN_TIMEOUT.as_millis() as u64,
                "network store writes still queued at stop were abandoned"
            );
        }
    }
}

/// Logs how long a background enrichment batch took, warning when it exceeded
/// twice the live interval.
fn log_enrichment(batch: &EnrichedBatch, live_ms: u32) {
    let elapsed_ms = batch.elapsed.as_millis() as u64;
    tracing::debug!(
        ips = batch.ips.len(),
        elapsed_ms,
        "network enrichment finished"
    );
    if batch.elapsed > Duration::from_millis(u64::from(live_ms) * 2) {
        tracing::warn!(ips = batch.ips.len(), elapsed_ms, "slow network enrichment");
    }
}

async fn run_loop(shared: Arc<Shared>, engine: NetworkEngine, mut inputs: RunInputs) {
    let engine = Mutex::new(engine);
    let mut settings_rx = shared.settings.subscribe();
    let intervals = |s: &NetworkSettings| {
        let mut live = tokio::time::interval(LiveClock::period(s.live_interval_ms));
        let mut rollup =
            tokio::time::interval(Duration::from_secs(u64::from(s.rollup_interval_secs)));
        live.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        rollup.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        (live, rollup)
    };
    let initial = shared.settings.borrow().clone();
    let (mut live, mut rollup) = intervals(&initial);
    let mut window_ms = initial.live_interval_ms;
    let mut clock = LiveClock::new(Instant::now());
    let mut sources = Sources::new(&inputs);
    let mut enrichment = EnrichmentWorker::spawn(Arc::clone(&shared.ctx.enricher));
    let mut persister = Persister::new(
        PersistQueue::spawn(Arc::clone(&shared.store), PERSIST_QUEUE_CAPACITY),
        Instant::now(),
    );
    loop {
        tokio::select! {
            _ = inputs.stop.changed() => break,
            changed = settings_rx.changed() => {
                if changed.is_err() { break; }
                let settings = settings_rx.borrow_and_update().clone();
                (live, rollup) = intervals(&settings);
                window_ms = settings.live_interval_ms;
                if let Ok(mut e) = engine.lock() { e.set_settings(settings); }
            }
            event = inputs.flow_rx.recv(), if sources.flow_open => match event {
                Some(event) => record_flow(&shared, &engine, event),
                None => sources.flow_stopped(Instant::now()),
            },
            observation = inputs.dns_rx.recv(), if sources.dns_open => match observation {
                Some(observation) => {
                    if let Ok(mut e) = engine.lock() { e.record_dns(&observation); }
                }
                None => sources.dns_stopped(&mut inputs, Instant::now()),
            },
            Some(batch) = enrichment.recv() => {
                log_enrichment(&batch, window_ms);
                if let Ok(mut e) = engine.lock() { e.apply_enrichment(&batch.ips, batch.results); }
            }
            _ = live.tick() => {
                let started = Instant::now();
                sources.restart_due(&shared, &mut inputs, started).await;
                // What already arrived belongs to the window being closed,
                // not to the next one.
                for _ in 0..inputs.flow_rx.len() {
                    let Ok(event) = inputs.flow_rx.try_recv() else { break };
                    record_flow(&shared, &engine, event);
                }
                let elapsed_window_ms = clock.close(Instant::now());
                let mut fault_notes = persister.notes(started);
                fault_notes.extend(shared.activity_lag.note(started));
                fault_notes.extend(sources.notes(started));
                let now = now_unix_ms();
                let full = shared.live.wants_rows(now);
                let (tick, faulted) = {
                    let Ok(mut e) = engine.lock() else { break };
                    let (caps, faulted) = shared.compose_capabilities(
                        &inputs.plan,
                        inputs.flow.as_ref(),
                        &inputs.failures,
                        inputs.dns_ok,
                        e.dropped_events(),
                        &fault_notes,
                    );
                    e.set_capabilities(caps);
                    e.set_watch_thresholds(shared.ctx.throughput_watch.thresholds());
                    e.sync_enrichment_generation(shared.ctx.enricher.generation());
                    (e.tick(now, elapsed_window_ms, full), faulted)
                };
                shared.publish_capabilities(tick.view.capabilities.clone(), faulted);
                shared.live.publish(tick.view, full);
                for activity in tick.activities {
                    shared.publish_activity(activity);
                }
                if !tick.enrich.is_empty() {
                    if let Err(rejected) = enrichment.submit(tick.enrich) {
                        if let Ok(mut e) = engine.lock() { e.release_enrichment(&rejected); }
                    }
                }
                let elapsed = started.elapsed();
                tracing::debug!(elapsed_ms = elapsed.as_millis() as u64, "network live flush");
                if elapsed > Duration::from_millis(u64::from(window_ms) * 2) {
                    tracing::warn!(elapsed_ms = elapsed.as_millis() as u64, "slow network live flush");
                }
            }
            _ = rollup.tick() => {
                let (rows, identities) = drain_engine(&engine, false);
                persister.submit(rows, identities);
            }
        }
    }
    if let Some(flow) = &inputs.flow {
        let _ = flow.stop().await;
    }
    let _ = inputs.dns.stop().await;
    // Unblocks a source waiting for room before the final store flush.
    inputs.flow_rx.close();
    inputs.dns_rx.close();
    let (rows, identities) = drain_engine(&engine, true);
    persister.finish(rows, identities).await;
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use tokio::sync::Semaphore;
    use uplink_proto::network::{HostSource, RemoteEndpoint, Transport};

    use super::*;
    use crate::error::SourceError;
    use crate::network::common::test_store::TestStore;
    use crate::network::common::{FlowActivity, FlowEvent, FlowKey, HEALTH_WINDOW};

    /// A source with full visibility, so only persistence can degrade health.
    struct FullSource;

    #[async_trait]
    impl FlowSource for FullSource {
        fn name(&self) -> &str {
            "network.test"
        }

        fn capabilities(&self) -> NetworkCapabilities {
            NetworkCapabilities {
                mode: CollectionMode::Full,
                byte_counts_available: true,
                all_processes_visible: true,
                dns_names_available: true,
                service_attribution_available: true,
                degraded_reason: None,
                ..NetworkCapabilities::unavailable("")
            }
        }

        async fn start(&self, _: mpsc::Sender<FlowEvent>) -> Result<(), SourceError> {
            Ok(())
        }

        async fn stop(&self) -> Result<(), SourceError> {
            Ok(())
        }
    }

    fn health_with(shared: &Shared, persist_notes: &[String]) -> CollectorHealth {
        let plan = SourcePlan {
            flow: Vec::new(),
            dns: Vec::new(),
            ebpf_blockers: Vec::new(),
            warnings: Vec::new(),
        };
        let source: Arc<dyn FlowSource> = Arc::new(FullSource);
        let (caps, faulted) =
            shared.compose_capabilities(&plan, Some(&source), &[], true, 0, persist_notes);
        health_from(&caps, faulted)
    }

    /// The socket-table fallback: own sockets, no eBPF.
    struct SocketSource;

    #[async_trait]
    impl FlowSource for SocketSource {
        fn name(&self) -> &str {
            "network.test.sockets"
        }

        fn capabilities(&self) -> NetworkCapabilities {
            NetworkCapabilities {
                mode: CollectionMode::OwnUserSockets,
                byte_counts_available: true,
                all_processes_visible: true,
                dns_names_available: false,
                service_attribution_available: true,
                degraded_reason: None,
                ..NetworkCapabilities::unavailable("")
            }
        }

        async fn start(&self, _: mpsc::Sender<FlowEvent>) -> Result<(), SourceError> {
            Ok(())
        }

        async fn stop(&self) -> Result<(), SourceError> {
            Ok(())
        }
    }

    fn fallback_health(shared: &Shared, failures: &[String]) -> CollectorHealth {
        let plan = SourcePlan {
            flow: vec![FlowBackend::SockDiag],
            dns: Vec::new(),
            ebpf_blockers: vec!["no kernel BTF at /sys/kernel/btf/vmlinux".into()],
            warnings: Vec::new(),
        };
        let source: Arc<dyn FlowSource> = Arc::new(SocketSource);
        let (caps, faulted) =
            shared.compose_capabilities(&plan, Some(&source), failures, true, 0, &[]);
        health_from(&caps, faulted)
    }

    #[test]
    fn a_kernel_without_ebpf_is_unsupported_but_a_failed_source_is_degraded() {
        let shared = Shared::new(
            PillarBuildContext::in_memory(PrivilegeMode::Privileged),
            Arc::new(TestStore::default()) as Arc<dyn FlowPersistence>,
        );
        assert_eq!(
            fallback_health(&shared, &[]),
            CollectorHealth::unsupported("no kernel BTF at /sys/kernel/btf/vmlinux")
        );
        assert!(matches!(
            fallback_health(&shared, &["SockDiag: netlink refused".into()]),
            CollectorHealth::Degraded { reason } if reason.contains("netlink refused")
        ));
    }

    #[test]
    fn published_health_follows_the_fault_flag() {
        let shared = Shared::new(
            PillarBuildContext::in_memory(PrivilegeMode::Privileged),
            Arc::new(TestStore::default()) as Arc<dyn FlowPersistence>,
        );
        let reduced = SocketSource.capabilities();
        shared.publish_capabilities(reduced.clone(), false);
        assert!(matches!(
            shared.health(),
            CollectorHealth::Unsupported { .. }
        ));
        shared.publish_capabilities(reduced, true);
        assert!(matches!(shared.health(), CollectorHealth::Degraded { .. }));
    }

    fn identity(id: &str) -> AppIdentity {
        AppIdentity {
            id: id.into(),
            exe_path: format!("/usr/bin/{id}"),
            file_hash: None,
            signer: None,
            windows_service: None,
            systemd_unit: None,
            cgroup_path: None,
            first_seen: time::OffsetDateTime::UNIX_EPOCH,
            last_seen: time::OffsetDateTime::UNIX_EPOCH,
        }
    }

    fn row(app: &str, minute: i64) -> FlowRollup {
        FlowRollup {
            bucket_start_unix_ms: minute * 60_000,
            app_identity_id: app.into(),
            transport: Transport::Tcp,
            remote: RemoteEndpoint::new([10, 0, 0, 1].into(), 443, None, HostSource::None),
            bytes_sent: None,
            bytes_recv: None,
            connection_count: 1,
        }
    }

    async fn wait_until(done: impl Fn() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            if Instant::now() > deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        true
    }

    /// A persister whose writer has taken a first job and hangs in the
    /// store, with the queue's single slot filled by a second job.
    async fn stalled(store: &Arc<TestStore>, start: Instant) -> Persister {
        let mut persister = Persister::new(
            PersistQueue::spawn(Arc::clone(store) as Arc<dyn FlowPersistence>, 1),
            start,
        );
        persister.submit(vec![row("a", 0)], vec![identity("a")]);
        assert!(wait_until(|| store.entered.load(Ordering::SeqCst) > 0).await);
        persister.submit(vec![row("b", 1)], vec![identity("b")]);
        assert!(persister.held.is_empty() && persister.pending_identities.is_empty());
        persister
    }

    #[tokio::test]
    async fn without_a_subscriber_rows_are_built_only_for_a_one_shot_read() {
        let store = Arc::new(TestStore::default());
        let shared = Shared::new(
            PillarBuildContext::in_memory(PrivilegeMode::Privileged),
            Arc::clone(&store) as Arc<dyn FlowPersistence>,
        );
        let (flow_tx, flow_rx) = mpsc::channel(4);
        let (_dns_tx, dns_rx) = mpsc::channel(4);
        let (stop_tx, stop_rx) = watch::channel(false);
        let inputs = RunInputs {
            plan: SourcePlan {
                flow: Vec::new(),
                dns: Vec::new(),
                ebpf_blockers: Vec::new(),
                warnings: Vec::new(),
            },
            probe: EnvProbe::gather(&shared.proc, false),
            failures: Vec::new(),
            dns_ok: false,
            flow: Some(Arc::new(FullSource)),
            flow_rx,
            dns: Arc::new(FallbackDnsObserver::new(Vec::new())),
            dns_rx,
            stop: stop_rx,
        };
        let engine = NetworkEngine::new(
            NetworkSettings::default(),
            Vec::new(),
            FullSource.capabilities(),
        );
        let task = tokio::spawn(run_loop(Arc::clone(&shared), engine, inputs));
        flow_tx
            .send(FlowEvent {
                key: FlowKey {
                    process: uplink_core::identity::ProcessKey {
                        pid: std::process::id(),
                        start_time_ticks: 0,
                    },
                    transport: Transport::Tcp,
                    direction: uplink_proto::network::Direction::Outbound,
                    remote_ip: [10, 0, 0, 1].into(),
                    remote_port: 443,
                },
                activity: FlowActivity::Connected,
                ts_unix_ms: now_unix_ms(),
            })
            .await
            .unwrap();
        assert!(wait_until(|| !shared.live.latest().0.apps.is_empty()).await);
        let (view, full) = shared.live.latest();
        assert!(!full);
        assert_eq!((view.apps.len(), view.flows.len()), (1, 0));

        let response = LinuxNetworkBackend::new(Arc::clone(&shared))
            .handle(
                Command::Read(ReadCommand::Live),
                &BackendContext::in_process(),
            )
            .await
            .unwrap();
        let Response::Live(view) = response else {
            panic!("expected a live view");
        };
        assert_eq!((view.apps.len(), view.flows.len()), (1, 1));

        stop_tx.send(true).unwrap();
        task.await.unwrap();
        assert_eq!(store.rows().len(), 1, "history does not need a subscriber");
    }

    #[tokio::test]
    async fn persist_errors_degrade_health_until_the_window_passes() {
        let store = Arc::new(TestStore::failing());
        let start = Instant::now();
        let mut persister = Persister::new(
            PersistQueue::spawn(Arc::clone(&store) as Arc<dyn FlowPersistence>, 4),
            start,
        );
        let report = Arc::clone(&persister.report);
        persister.submit(vec![row("a", 0)], vec![identity("a")]);
        assert!(wait_until(|| report.persist_errors() == 2).await);

        let notes = persister.notes(start + Duration::from_secs(1));
        assert_eq!(
            notes,
            ["persistence errors in the last 10 min: 2 (last: persistence error: disk full)"]
        );
        let shared = Shared::new(
            PillarBuildContext::in_memory(PrivilegeMode::Privileged),
            Arc::clone(&store) as Arc<dyn FlowPersistence>,
        );
        match health_with(&shared, &notes) {
            CollectorHealth::Degraded { reason } => {
                assert!(reason.contains("persistence errors in the last 10 min: 2"))
            }
            other => panic!("expected degraded health, got {other:?}"),
        }

        let later = persister.notes(start + HEALTH_WINDOW + Duration::from_secs(60));
        assert!(later.is_empty(), "{later:?}");
        assert_eq!(health_with(&shared, &later), CollectorHealth::Healthy);
        persister.finish(Vec::new(), Vec::new()).await;
    }

    #[tokio::test]
    async fn a_full_queue_holds_the_data_and_commits_it_in_order_later() {
        let gate = Arc::new(Semaphore::new(0));
        let store = Arc::new(TestStore::gated(Arc::clone(&gate)));
        let start = Instant::now();
        let mut persister = stalled(&store, start).await;

        persister.submit(vec![row("a", 2)], vec![identity("a")]);
        persister.submit(vec![row("c", 3)], vec![identity("c"), identity("a")]);
        assert_eq!(persister.report.deferrals(), 2);
        assert_eq!(persister.held.len(), 2);
        assert_eq!(persister.pending_identities.len(), 2);
        assert_eq!(
            persister.notes(start + Duration::from_secs(1)),
            ["persistence backlog: 2 writes deferred in the last 10 min"]
        );
        assert!(store.log().is_empty());

        gate.add_permits(1);
        persister.finish(vec![row("c", 4)], Vec::new()).await;
        assert_eq!(
            store.log(),
            ["id:a", "rows:a", "id:b", "rows:b", "id:c", "rows:a,c,c"]
        );
        assert_eq!(store.rows().len(), 5);
    }

    #[tokio::test]
    async fn a_hanging_store_sheds_the_oldest_held_rows_past_the_cap() {
        const CAP: usize = 4;
        let gate = Arc::new(Semaphore::new(0));
        let store = Arc::new(TestStore::gated(Arc::clone(&gate)));
        let start = Instant::now();
        let mut persister = stalled(&store, start).await;
        persister.cap = HeldRowCap::new(CAP);

        for minute in 2..12 {
            persister.submit(vec![row("a", minute)], vec![identity("a")]);
        }
        assert_eq!(persister.report.dropped_rows(), 6);
        let held: Vec<i64> = persister
            .held
            .iter()
            .map(|row| row.bucket_start_unix_ms / 60_000)
            .collect();
        assert_eq!(held, [8, 9, 10, 11], "the newest rows stay held");
        assert_eq!(
            persister.pending_identities.len(),
            1,
            "the identity the held rows reference stays"
        );
        let notes = persister.notes(start + Duration::from_secs(1));
        assert!(
            notes.contains(&"persistence backlog: 6 rows dropped in the last 10 min".to_string()),
            "{notes:?}"
        );

        gate.add_permits(1);
        persister.finish(Vec::new(), Vec::new()).await;
        let mut landed: Vec<i64> = store
            .rows()
            .iter()
            .map(|row| row.bucket_start_unix_ms / 60_000)
            .collect();
        landed.sort_unstable();
        assert_eq!(landed, [0, 1, 8, 9, 10, 11]);
        assert_eq!(store.log().first().map(String::as_str), Some("id:a"));
    }
}
