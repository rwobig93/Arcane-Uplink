//! Linux network pillar backend + collector: source selection, the event
//! loop (1s live / rollup cadence), persistence and subscriptions.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinHandle;
use uplink_core::collector::{Collector, CollectorError, CollectorHealth, PrivilegeMode};
use uplink_proto::alerts::AlertInput;
use uplink_proto::error::RemoteError;
use uplink_proto::network::{
    ActivityEvent, CollectionMode, Command, ConfigureCommand, Event, LiveView, NetworkCapabilities,
    NetworkSettings, ReadCommand, Response, Topic, MIN_LIVE_INTERVAL_MS, PILLAR,
};

use super::dns::capture::RawDnsCapture;
use super::dns::resolved::ResolvedMonitorObserver;
use super::dns::FallbackDnsObserver;
use super::ebpf::{object, EbpfFlowSource};
use super::engine::NetworkEngine;
use super::identity::{AppResolver, SharedResolver};
use super::now_unix_ms;
use super::probe::{DnsBackend, EnvProbe, FlowBackend, SourcePlan};
use super::procfs::ProcFs;
use super::sockets::SocketTableSource;
use crate::network::common::{DnsObserver, FlowPersistence, FlowSource};
use crate::network::enrich_worker::{EnrichedBatch, EnrichmentWorker};
use crate::service::{settings_key, BackendContext, PillarBackend, PillarBuildContext};

pub const COLLECTOR_NAME: &str = "network.linux";

/// Collector health derived from capabilities.
pub fn health_from(capabilities: &NetworkCapabilities) -> CollectorHealth {
    let reason = capabilities.degraded_reason.clone();
    match capabilities.mode {
        CollectionMode::Unavailable => CollectorHealth::Unavailable {
            reason: reason.unwrap_or_else(|| "no network source available".into()),
        },
        CollectionMode::Full if reason.is_none() => CollectorHealth::Healthy,
        _ => CollectorHealth::Degraded {
            reason: reason.unwrap_or_else(|| "reduced network visibility".into()),
        },
    }
}

fn join_reasons(parts: impl IntoIterator<Item = String>) -> Option<String> {
    let parts: Vec<String> = parts.into_iter().filter(|p| !p.is_empty()).collect();
    (!parts.is_empty()).then(|| parts.join("; "))
}

fn normalize(mut settings: NetworkSettings) -> NetworkSettings {
    settings.live_interval_ms = settings.live_interval_ms.max(MIN_LIVE_INTERVAL_MS);
    settings.rollup_interval_secs = settings.rollup_interval_secs.max(1);
    settings.live_idle_prune_secs = settings.clamped_live_idle_prune_secs();
    settings
}

struct Running {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
    flow: Option<Arc<dyn FlowSource>>,
    dns: Arc<FallbackDnsObserver>,
}

pub struct Shared {
    ctx: PillarBuildContext,
    store: Arc<dyn FlowPersistence>,
    proc: ProcFs,
    resolver: SharedResolver,
    latest: Mutex<LiveView>,
    /// Set once the run loop has published a real view; `latest` is a
    /// placeholder before that and must not reach subscribers.
    primed: AtomicBool,
    capabilities: Mutex<NetworkCapabilities>,
    settings: watch::Sender<NetworkSettings>,
    events: broadcast::Sender<Event>,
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
            latest: Mutex::new(LiveView {
                ts_unix_ms: now_unix_ms(),
                window_ms: 0,
                apps: Vec::new(),
                flows: Vec::new(),
                capabilities: capabilities.clone(),
            }),
            primed: AtomicBool::new(false),
            capabilities: Mutex::new(capabilities),
            settings: watch::Sender::new(NetworkSettings::default()),
            events: broadcast::channel(1_024).0,
            running: tokio::sync::Mutex::new(None),
        })
    }

    fn capabilities(&self) -> NetworkCapabilities {
        self.capabilities
            .lock()
            .map(|c| c.clone())
            .unwrap_or_else(|_| NetworkCapabilities::unavailable("state lock poisoned"))
    }

    fn publish_capabilities(&self, capabilities: NetworkCapabilities) {
        let changed = match self.capabilities.lock() {
            Ok(mut current) if *current != capabilities => {
                *current = capabilities.clone();
                true
            }
            _ => false,
        };
        if changed {
            let _ = self
                .events
                .send(Event::CapabilitiesChanged(capabilities.clone()));
            self.ctx.alerts.emit(AlertInput::CollectorHealth {
                collector: COLLECTOR_NAME.into(),
                health: health_from(&capabilities),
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
        events: &mpsc::Sender<crate::network::common::FlowEvent>,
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

    fn compose_capabilities(
        &self,
        plan: &SourcePlan,
        flow: Option<&Arc<dyn FlowSource>>,
        failures: &[String],
        dns_ok: bool,
        dropped: u64,
    ) -> NetworkCapabilities {
        let Some(flow) = flow else {
            return NetworkCapabilities::unavailable(
                join_reasons(
                    plan.ebpf_blockers
                        .iter()
                        .cloned()
                        .chain(failures.iter().cloned()),
                )
                .unwrap_or_else(|| "no network source available".into()),
            );
        };
        let mut caps = flow.capabilities();
        let mut reasons = Vec::new();
        if caps.mode != CollectionMode::Full {
            reasons.extend(plan.ebpf_blockers.iter().cloned());
            reasons.extend(failures.iter().cloned());
        }
        reasons.extend(plan.warnings.iter().cloned());
        reasons.extend(caps.degraded_reason.take());
        caps.degraded_reason = join_reasons(reasons);
        caps.dns_names_available = dns_ok;
        caps.events_lost = caps.events_lost.saturating_add(dropped);
        caps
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
                Response::Live(shared.latest.lock().map(|l| l.clone()).map_err(|_| {
                    RemoteError::from(crate::error::PersistError("live view lock poisoned".into()))
                })?)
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
                let settings = normalize(settings);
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
        let (tx, rx) = mpsc::channel(64);
        let shared = self.0.clone();
        match topic {
            Topic::Live { interval_ms } => {
                let period =
                    Duration::from_millis(u64::from(interval_ms.max(MIN_LIVE_INTERVAL_MS)));
                tokio::spawn(async move {
                    let mut ticker = tokio::time::interval(period);
                    // Sent only when the loop produced something new, so a
                    // stalled loop reads as silence, not as fresh data.
                    let mut last_sent = None;
                    loop {
                        ticker.tick().await;
                        if !shared.primed.load(Ordering::Acquire) {
                            continue;
                        }
                        let Ok(view) = shared.latest.lock().map(|l| l.clone()) else {
                            break;
                        };
                        let stamp = (view.ts_unix_ms, view.capabilities.clone());
                        if last_sent.as_ref() == Some(&stamp) {
                            continue;
                        }
                        last_sent = Some(stamp);
                        if tx.send(Event::Live(view)).await.is_err() {
                            break;
                        }
                    }
                });
            }
            Topic::Activity => {
                let mut events = shared.events.subscribe();
                tokio::spawn(async move {
                    loop {
                        match events.recv().await {
                            Ok(event) => {
                                if tx.send(event).await.is_err() {
                                    break;
                                }
                            }
                            Err(broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(broadcast::error::RecvError::Closed) => break,
                        }
                    }
                });
            }
        }
        Ok(rx)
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
        let settings = normalize(
            shared
                .ctx
                .settings
                .load_or_default::<NetworkSettings>(&settings_key(PILLAR, "settings"))
                .await
                .unwrap_or_default(),
        );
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

        let (flow_tx, flow_rx) = mpsc::channel(16_384);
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
        let (dns_tx, dns_rx) = mpsc::channel(4_096);
        let dns_ok = dns.start(dns_tx).await.is_ok();

        let capabilities = shared.compose_capabilities(&plan, flow.as_ref(), &failures, dns_ok, 0);
        shared.publish_capabilities(capabilities.clone());
        let engine = NetworkEngine::new(settings, known, capabilities);

        let (stop_tx, stop_rx) = watch::channel(false);
        let task = tokio::spawn(run_loop(
            shared.clone(),
            engine,
            RunInputs {
                plan,
                failures,
                dns_ok,
                flow: flow.clone(),
                flow_rx,
                dns_rx,
                stop: stop_rx,
            },
        ));
        *running = Some(Running {
            stop: stop_tx,
            task,
            flow,
            dns,
        });
        Ok(())
    }

    async fn stop(&self) -> Result<(), CollectorError> {
        let Some(running) = self.0.running.lock().await.take() else {
            return Ok(());
        };
        if let Some(flow) = &running.flow {
            let _ = flow.stop().await;
        }
        let _ = running.dns.stop().await;
        let _ = running.stop.send(true);
        let _ = running.task.await;
        self.0
            .publish_capabilities(NetworkCapabilities::unavailable("collector stopped"));
        Ok(())
    }

    fn health(&self) -> CollectorHealth {
        health_from(&self.0.capabilities())
    }
}

struct RunInputs {
    plan: SourcePlan,
    failures: Vec<String>,
    dns_ok: bool,
    flow: Option<Arc<dyn FlowSource>>,
    flow_rx: mpsc::Receiver<crate::network::common::FlowEvent>,
    dns_rx: mpsc::Receiver<crate::network::common::DnsObservation>,
    stop: watch::Receiver<bool>,
}

async fn persist(shared: &Shared, engine: &Mutex<NetworkEngine>, flush_all: bool) {
    let (rows, identities) = match engine.lock() {
        Ok(mut e) => (
            e.drain_rollups(now_unix_ms(), flush_all),
            e.take_identities(uplink_core::time::now()),
        ),
        Err(_) => return,
    };
    for identity in identities {
        let _ = shared.store.upsert_identity(identity).await;
    }
    if !rows.is_empty() {
        let _ = shared.store.record_rollups(rows).await;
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
        let mut live = tokio::time::interval(Duration::from_millis(u64::from(s.live_interval_ms)));
        let mut rollup =
            tokio::time::interval(Duration::from_secs(u64::from(s.rollup_interval_secs)));
        live.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        rollup.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        (live, rollup)
    };
    let initial = shared.settings.borrow().clone();
    let (mut live, mut rollup) = intervals(&initial);
    let mut window_ms = initial.live_interval_ms;
    let mut flow_open = true;
    let mut dns_open = true;
    let mut enrichment = EnrichmentWorker::spawn(Arc::clone(&shared.ctx.enricher));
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
            event = inputs.flow_rx.recv(), if flow_open => match event {
                Some(event) => {
                    let app = match shared.resolver.lock() {
                        Ok(mut r) => r.observe(event.key.process, None).clone(),
                        Err(_) => continue,
                    };
                    let activity = engine.lock().ok().and_then(|mut e| e.record_flow(event, &app));
                    if let Some(activity) = activity {
                        shared.publish_activity(activity);
                    }
                }
                None => flow_open = false,
            },
            observation = inputs.dns_rx.recv(), if dns_open => match observation {
                Some(observation) => {
                    if let Ok(mut e) = engine.lock() { e.record_dns(&observation); }
                }
                None => dns_open = false,
            },
            Some(batch) = enrichment.recv() => {
                log_enrichment(&batch, window_ms);
                if let Ok(mut e) = engine.lock() { e.apply_enrichment(&batch.ips, batch.results); }
            }
            _ = live.tick() => {
                let started = Instant::now();
                let tick = {
                    let Ok(mut e) = engine.lock() else { break };
                    let caps = shared.compose_capabilities(
                        &inputs.plan,
                        inputs.flow.as_ref(),
                        &inputs.failures,
                        inputs.dns_ok,
                        e.dropped_events(),
                    );
                    e.set_capabilities(caps);
                    e.set_watch_thresholds(shared.ctx.throughput_watch.thresholds());
                    e.sync_enrichment_generation(shared.ctx.enricher.generation());
                    e.tick_live(now_unix_ms(), window_ms)
                };
                shared.publish_capabilities(tick.view.capabilities.clone());
                if let Ok(mut latest) = shared.latest.lock() { *latest = tick.view; }
                shared.primed.store(true, Ordering::Release);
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
            _ = rollup.tick() => persist(&shared, &engine, false).await,
        }
    }
    persist(&shared, &engine, true).await;
}
