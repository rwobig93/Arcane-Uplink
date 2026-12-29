//! Reachability pillar entry point. The agent integration step
//! calls [`build`]; the degraded UI can call it in-process.
//!
//! - [`ReachabilityEngine`] - targets (persisted under
//!   `settings_key("reachability", "targets")`), the [`ProbeScheduler`], the
//!   [`HopPathAnalyzer`], persistence, batched hop enrichment and event fan-out
//!   to the alert engine ([`AlertSink`]) and subscribers.
//! - [`ReachabilityBackend`] - `PillarBackend` over the engine.
//! - [`ReachabilityCollector`] - owns the scheduler task lifecycle/health.
//! - [`platform_prober`] - trippy-core when privileged (on Windows only for
//!   TCP/UDP; ICMP uses `IcmpSendEcho2`), the OS ICMP-only prober
//!   when degraded.
//!
//! Each run is a ping series followed by a trace when the trace interval has
//! elapsed, on `RunNow`, or whenever the ping series was entirely lost (so
//! outages are always localised).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::sync::{broadcast, mpsc, watch, Notify};
use tokio::task::JoinHandle;
use uplink_core::collector::{Collector, CollectorError, CollectorHealth, PrivilegeMode};
use uplink_core::net_guard::ProxyRouter;
use uplink_core::time::now_unix_ms;
use uplink_proto::alerts::AlertInput;
use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::query::{EventQuery, TimeRange};
use uplink_proto::reachability::{
    Command, ConfigureCommand, Event, HopEnrichment, HopStat, PingSummary, ProbeModes, ProbeRun,
    ReachabilityCapabilities, ReachabilityEvent, ReachabilityEventRecord, ReadCommand, Response,
    Target, TargetStatus, Topic, TraceStrategy, PILLAR,
};

use super::checks::{CheckPlan, WriteOnlyUrl};
use super::common::analysis::{
    destination_reached, incident_summary_named, AnalysedEvent, ReportedOutage,
};
use super::common::limits::{self, ProbeLimits};
use super::common::scheduler::{Jitter, ProbeScheduler, SchedulerConfig};
use super::common::stats::{hop_stat, summarise};
use super::common::{
    resolve_target, AnalyzerConfig, HopPathAnalyzer, PathAnalyzer, PingOptions, PingSeries,
    ProbeError, ProbePersistence, Prober, ResolvedTarget, TraceOptions,
};
use super::consent::ConsentGate;
use crate::health_window::{WindowedTally, HEALTH_WINDOW_MINUTES};
use crate::service::{
    settings_key, AlertSink, BackendContext, BuildError, Enricher, PillarBackend,
    PillarBuildContext, PillarParts, SettingsStore,
};

pub fn build(
    ctx: &PillarBuildContext,
    store: Arc<dyn ProbePersistence>,
) -> Result<PillarParts<Command, Topic>, BuildError> {
    let prober = platform_prober(ctx.privilege_mode)?;
    let engine = ReachabilityEngine::new(
        EngineDeps {
            prober,
            store,
            enricher: Arc::clone(&ctx.enricher),
            alerts: ctx.alerts.for_source(),
            settings: Arc::clone(&ctx.settings),
            proxy: ctx.proxy.clone(),
        },
        EngineConfig::default(),
    );
    let collector = Arc::new(ReachabilityCollector::new(
        Arc::clone(&engine),
        ctx.privilege_mode,
    ));
    Ok(PillarParts::new(ReachabilityBackend::new(engine)).with_collector(collector))
}

/// The prober for this OS and privilege mode.
///
/// Privileged Windows sends ICMP through `IcmpSendEcho2` rather than trippy:
/// the default firewall drops inbound ICMP to trippy's raw socket, which read
/// as 100% loss on every ICMP target (`windows/privileged.rs`).
#[cfg(target_os = "windows")]
pub fn platform_prober(mode: PrivilegeMode) -> Result<Arc<dyn Prober>, BuildError> {
    use super::windows::{IcmpEchoProber, WindowsPrivilegedProber};
    Ok(match mode {
        PrivilegeMode::Privileged => Arc::new(WindowsPrivilegedProber::new()),
        PrivilegeMode::Degraded => Arc::new(IcmpEchoProber::new()),
    })
}

/// The prober for this OS and privilege mode.
#[cfg(target_os = "linux")]
pub fn platform_prober(mode: PrivilegeMode) -> Result<Arc<dyn Prober>, BuildError> {
    use super::linux::{DatagramIcmpProber, TrippyProber};
    Ok(match mode {
        PrivilegeMode::Privileged => Arc::new(TrippyProber::new()),
        PrivilegeMode::Degraded => Arc::new(DatagramIcmpProber::new()),
    })
}

/// The prober for this OS and privilege mode.
#[cfg(not(any(target_os = "windows", target_os = "linux")))]
pub fn platform_prober(mode: PrivilegeMode) -> Result<Arc<dyn Prober>, BuildError> {
    let _ = mode;
    Err(BuildError::UnsupportedPlatform)
}

const COLLECTOR_NAME: &str = "reachability";
const IDLE_WAKEUP: Duration = Duration::from_secs(3_600);

/// Recorded events read back per target to find an outage still under way.
const OUTAGE_EVENTS: u32 = 100;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EngineConfig {
    pub scheduler: SchedulerConfig,
    pub analyzer: AnalyzerConfig,
    /// Per-subscriber event buffer and broadcast capacity.
    pub channel_capacity: usize,
    /// How much traffic a target may make the agent send (finding F3).
    pub limits: ProbeLimits,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            scheduler: SchedulerConfig::default(),
            analyzer: AnalyzerConfig::default(),
            channel_capacity: 256,
            limits: ProbeLimits::DEFAULT,
        }
    }
}

/// Everything the engine talks to.
pub struct EngineDeps {
    pub prober: Arc<dyn Prober>,
    pub store: Arc<dyn ProbePersistence>,
    pub enricher: Arc<dyn Enricher>,
    pub alerts: AlertSink,
    pub settings: Arc<dyn SettingsStore>,
    pub proxy: ProxyRouter,
}

struct EngineState {
    targets: BTreeMap<String, Target>,
    analyzer: HopPathAnalyzer,
    last_runs: HashMap<String, ProbeRun>,
    scheduler: ProbeScheduler,
}

pub struct ReachabilityEngine {
    prober: Arc<dyn Prober>,
    store: Arc<dyn ProbePersistence>,
    enricher: Arc<dyn Enricher>,
    alerts: AlertSink,
    settings: Arc<dyn SettingsStore>,
    proxy: ProxyRouter,
    config: EngineConfig,
    state: Mutex<EngineState>,
    runs: broadcast::Sender<ProbeRun>,
    events: broadcast::Sender<ReachabilityEvent>,
    wake: Notify,
    scheduler_running: AtomicBool,
    persist_failures: WindowedTally,
    forced_traces: ForcedTraceLimiter,
}

/// Spaces the traces a lost ping series forces: a shared outage loses every
/// target's pings on every run, and each would otherwise trace every time.
/// Scheduled and requested traces are never held back, but they count as the
/// target's last trace.
#[derive(Default)]
struct ForcedTraceLimiter {
    last_trace: Mutex<HashMap<String, Instant>>,
}

impl ForcedTraceLimiter {
    /// Forced traces run at most once per `trace_interval / FORCED_TRACE_DIVISOR`.
    const FORCED_TRACE_DIVISOR: u32 = 4;

    /// Whether this run traces, and records it when it does.
    fn admit(&self, target: &Target, requested: bool, all_lost: bool, now: Instant) -> bool {
        if !(requested || all_lost) {
            return false;
        }
        let mut last_trace = self
            .last_trace
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !requested {
            let spacing = Duration::from_secs(u64::from(target.trace_interval_secs.max(1)))
                / Self::FORCED_TRACE_DIVISOR;
            let held_back = last_trace
                .get(&target.id)
                .is_some_and(|last| now.saturating_duration_since(*last) < spacing);
            if held_back {
                return false;
            }
        }
        last_trace.insert(target.id.clone(), now);
        true
    }

    fn forget(&self, target_id: &str) {
        self.last_trace
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(target_id);
    }
}

fn unknown_target(target_id: &str) -> RemoteError {
    RemoteError::new(
        ErrorCode::BadRequest,
        format!("unknown reachability target '{target_id}'"),
    )
}

impl ReachabilityEngine {
    pub fn new(deps: EngineDeps, config: EngineConfig) -> Arc<Self> {
        let capacity = config.channel_capacity.max(1);
        Arc::new(Self {
            prober: deps.prober,
            store: deps.store,
            enricher: deps.enricher,
            alerts: deps.alerts,
            settings: deps.settings,
            proxy: deps.proxy,
            config,
            state: Mutex::new(EngineState {
                targets: BTreeMap::new(),
                analyzer: HopPathAnalyzer::new(config.analyzer),
                last_runs: HashMap::new(),
                scheduler: ProbeScheduler::new(config.scheduler, Jitter::from_clock()),
            }),
            runs: broadcast::channel(capacity).0,
            events: broadcast::channel(capacity).0,
            wake: Notify::new(),
            scheduler_running: AtomicBool::new(false),
            persist_failures: WindowedTally::new(),
            forced_traces: ForcedTraceLimiter::default(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, EngineState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn targets_key() -> String {
        settings_key(PILLAR, "targets")
    }

    pub fn capabilities(&self) -> ReachabilityCapabilities {
        self.prober.capabilities()
    }

    /// Runs and events that failed to persist since start.
    pub fn persist_failures(&self) -> u64 {
        self.persist_failures.total()
    }

    /// Runs and events that failed to persist within the health window
    /// ending at `now`.
    pub fn recent_persist_failures(&self, now: Instant) -> u64 {
        self.persist_failures.recent(now)
    }

    /// Loads persisted targets into the schedule, resuming the outages under
    /// way when the agent stopped so their end is still reported.
    pub async fn load_targets(&self) -> Result<(), RemoteError> {
        let targets: Vec<Target> = self.settings.load_or_default(&Self::targets_key()).await?;
        let mut outages = Vec::new();
        for target in targets.iter().filter(|target| target.enabled) {
            if let Some(outage) = self.reported_outage(target).await {
                outages.push((target.id.clone(), outage));
            }
        }
        {
            let now = Instant::now();
            let mut state = self.lock();
            for (target_id, outage) in outages {
                state.analyzer.resume_outage(&target_id, outage);
            }
            for target in targets {
                state.scheduler.upsert(&target, now);
                state.targets.insert(target.id.clone(), target);
            }
        }
        self.wake.notify_one();
        Ok(())
    }

    /// The outage last recorded for `target`, when none of its latest checks
    /// got an answer; a store that cannot tell counts as no outage.
    async fn reported_outage(&self, target: &Target) -> Option<ReportedOutage> {
        let newest = |limit| EventQuery::new(TimeRange::new(0, i64::MAX), limit);
        let failures = target.thresholds.consecutive_failures.max(1);
        let runs = self
            .store
            .query_runs(&target.id, newest(failures))
            .await
            .ok()?;
        let mut latest = runs.iter().take(failures as usize).peekable();
        if latest.peek().is_none() || latest.any(|run| run.destination_reached) {
            return None;
        }
        let events = self
            .store
            .query_events(Some(&target.id), newest(OUTAGE_EVENTS))
            .await
            .ok()?;
        ReportedOutage::from_events(events.iter().map(|record| &record.event))
    }

    async fn save_targets(&self, targets: Vec<Target>) -> Result<(), RemoteError> {
        self.settings
            .save_typed(&Self::targets_key(), &targets)
            .await
            .map_err(RemoteError::from)
    }

    pub async fn upsert_target(&self, mut target: Target) -> Result<(), RemoteError> {
        if target.id.trim().is_empty() || target.host.trim().is_empty() {
            return Err(RemoteError::new(
                ErrorCode::BadRequest,
                "reachability targets need a non-empty id and host",
            ));
        }
        // Read responses never carry a check's full URL, so an
        // edit that left it untouched says so with `url_set`, and the stored
        // URL is restored before anything validates or persists the target.
        if let Some(check) = &mut target.check {
            let stored = self.target(&target.id).and_then(|stored| stored.check);
            check.keep_stored_url(stored.as_ref())?;
        }
        // Probe volume is bounded here, at the configure boundary, for *every*
        // target - a plain ping/trace target was previously validated nowhere
        // (finding F3). An out-of-range value is refused with `BadRequest`,
        // never clamped, so a user who chose a number is told it was rejected
        // instead of quietly getting a different one.
        self.config
            .limits
            .validate(&target)
            .map_err(limits::refused)?;
        // Refuse an unusable service check here rather than scheduling a
        // target that could never pass: bad conditions, an out-of-range
        // interval/timeout and a destination the egress guard rejects all
        // become `BadRequest` (security review finding F3).
        CheckPlan::compile(&target)?;
        let targets = {
            let mut state = self.lock();
            let is_new = !state.targets.contains_key(&target.id);
            self.config
                .limits
                .check_capacity(state.targets.len(), is_new)
                .map_err(limits::refused)?;
            state.scheduler.upsert(&target, Instant::now());
            let turned_on_or_off = state
                .targets
                .get(&target.id)
                .is_some_and(|stored| stored.enabled != target.enabled);
            if turned_on_or_off {
                // An outage under way counts as reported; turned back on, the
                // target has to report it again.
                state.analyzer.forget(&target.id);
            }
            state.targets.insert(target.id.clone(), target);
            state.targets.values().cloned().collect()
        };
        self.save_targets(targets).await?;
        self.wake.notify_one();
        Ok(())
    }

    /// `false` when the target did not exist.
    pub async fn remove_target(&self, target_id: &str) -> Result<bool, RemoteError> {
        let targets = {
            let mut state = self.lock();
            if state.targets.remove(target_id).is_none() {
                return Ok(false);
            }
            state.scheduler.remove(target_id);
            state.analyzer.forget(target_id);
            state.last_runs.remove(target_id);
            self.forced_traces.forget(target_id);
            state.targets.values().cloned().collect()
        };
        self.save_targets(targets).await?;
        Ok(true)
    }

    pub fn target(&self, target_id: &str) -> Option<Target> {
        self.lock().targets.get(target_id).cloned()
    }

    /// The display name incident text uses for `target_id`; the id itself
    /// once the target no longer exists or has no name.
    pub fn target_name(&self, target_id: &str) -> String {
        self.lock()
            .targets
            .get(target_id)
            .map(|target| target.name.trim())
            .filter(|name| !name.is_empty())
            .unwrap_or(target_id)
            .to_string()
    }

    /// A target's `Read`-tier status. Its service check URL is redacted here,
    /// at the only place a status is built, so no reader - IPC, the local REST
    /// API or an in-process consumer - can receive it in full.
    /// Execution reads the unredacted target through [`Self::target`].
    fn status_of(state: &EngineState, target: &Target) -> TargetStatus {
        let mut status = TargetStatus {
            target: target.clone(),
            state: state.analyzer.state(&target.id),
            consecutive_failures: state.analyzer.consecutive_failures(&target.id),
            last_run: state.last_runs.get(&target.id).cloned(),
        };
        if let Some(check) = &mut status.target.check {
            check.redact_for_read();
        }
        status
    }

    pub fn statuses(&self) -> Vec<TargetStatus> {
        let state = self.lock();
        state
            .targets
            .values()
            .map(|target| Self::status_of(&state, target))
            .collect()
    }

    pub fn status(&self, target_id: &str) -> Option<TargetStatus> {
        let state = self.lock();
        state
            .targets
            .get(target_id)
            .map(|target| Self::status_of(&state, target))
    }

    /// Rolling per-hop statistics for a target.
    pub fn rolling_hops(&self, target_id: &str) -> Vec<HopStat> {
        self.lock().analyzer.rolling_hops(target_id)
    }

    pub fn subscribe_runs(&self) -> broadcast::Receiver<ProbeRun> {
        self.runs.subscribe()
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<ReachabilityEvent> {
        self.events.subscribe()
    }

    /// Probes a configured target once, records the run and returns it with
    /// the events it triggered.
    pub async fn run_target(
        &self,
        target_id: &str,
        with_trace: bool,
    ) -> Result<(ProbeRun, Vec<ReachabilityEvent>), RemoteError> {
        let target = self
            .target(target_id)
            .ok_or_else(|| unknown_target(target_id))?;
        let run = self.probe(&target, with_trace).await;
        let events = self.record(&target, run.clone()).await;
        Ok((run, events))
    }

    /// Queues an immediate run (through the scheduler when it is running).
    pub fn request_run(self: &Arc<Self>, target_id: &str) -> Result<(), RemoteError> {
        if self.target(target_id).is_none() {
            return Err(unknown_target(target_id));
        }
        if self.scheduler_running.load(Ordering::Relaxed) {
            self.lock().scheduler.request_now(target_id);
            self.wake.notify_one();
        } else {
            let engine = Arc::clone(self);
            let target_id = target_id.to_string();
            tokio::spawn(async move {
                let _ = engine.run_target(&target_id, true).await;
            });
        }
        Ok(())
    }

    /// Ping series plus (when due, or when every ping was lost) a trace.
    pub async fn probe(&self, target: &Target, with_trace: bool) -> ProbeRun {
        let started = now_unix_ms();
        let mut run = ProbeRun {
            target_id: target.id.clone(),
            started_unix_ms: started,
            finished_unix_ms: started,
            resolved_address: None,
            protocol: target.protocol,
            mode: self.prober.mode(),
            ping: PingSummary::default(),
            hops: Vec::new(),
            destination_reached: false,
            failure: None,
        };
        if let Err(err) = self.probe_into(target, with_trace, &mut run).await {
            run.failure = Some(err.to_failure());
        }
        run.destination_reached = destination_reached(&run.ping, &run.hops, run.resolved_address);
        run.finished_unix_ms = now_unix_ms();
        run
    }

    async fn probe_into(
        &self,
        target: &Target,
        with_trace: bool,
        run: &mut ProbeRun,
    ) -> Result<(), ProbeError> {
        if target.check.is_some() {
            return self.run_check(target, run).await;
        }
        let modes = self.prober.probe_modes();
        if !modes.supports(target.protocol) {
            return Err(ProbeError::Unsupported(target.protocol));
        }
        let resolved = resolve_target(target).await?;
        run.resolved_address = Some(resolved.address);
        // The last gate before packets leave: a target that reached the
        // prober another way - persisted by an older build, or written
        // straight into the settings store - is refused here too (F3).
        let ping_options = PingOptions::for_target(target, self.config.limits)?;
        let (series, beyond_limit) = match self.prober.ping(&resolved, &ping_options).await {
            Ok(series) => (series, Ok(())),
            Err(err @ ProbeError::HopLimit(_)) => {
                let unanswered = PingSeries {
                    rtts_ms: vec![None; ping_options.count as usize],
                };
                (unanswered, Err(err))
            }
            Err(err) => return Err(err),
        };
        run.ping = summarise(&series);
        // The route up to the limit is still worth a trace: it shows whether
        // the target is far away or the packets go round in a loop.
        let traced = self
            .trace_into(target, &resolved, modes, with_trace, run)
            .await;
        beyond_limit.and(traced)
    }

    async fn trace_into(
        &self,
        target: &Target,
        resolved: &ResolvedTarget,
        modes: ProbeModes,
        with_trace: bool,
        run: &mut ProbeRun,
    ) -> Result<(), ProbeError> {
        if !modes.trace
            || !self
                .forced_traces
                .admit(target, with_trace, run.ping.received == 0, Instant::now())
        {
            return Ok(());
        }
        let mut options = TraceOptions::for_target(target, self.config.limits)?;
        if !modes.ecmp_strategies {
            options.strategy = TraceStrategy::Classic;
        }
        match self.prober.trace(resolved, &options).await {
            Ok(hops) => {
                let mut stats: Vec<HopStat> = hops.iter().map(hop_stat).collect();
                self.enrich(&mut stats).await;
                run.hops = stats;
                Ok(())
            }
            // A failed trace of a target that answers pings is not a run failure.
            Err(_) if run.ping.received > 0 => Ok(()),
            Err(err) => Err(err),
        }
    }

    /// Runs a service check in place of the ping/trace series.
    ///
    /// The synthesized [`PingSummary`] is the point of the design: a failed
    /// check then travels the same analyzer, threshold and event path as a
    /// failed ping, so every existing alert rule and notification channel
    /// fires for check targets unmodified. Checks open ordinary sockets, so
    /// they also work in degraded (unprivileged) mode.
    async fn run_check(&self, target: &Target, run: &mut ProbeRun) -> Result<(), ProbeError> {
        let plan = CheckPlan::compile(target)
            .map_err(|err| ProbeError::Io(err.to_string()))?
            .ok_or_else(|| ProbeError::Io("target has no service check".into()))?;
        let outcome = plan.execute(&self.proxy).await;
        run.resolved_address = outcome.context.ip;
        if let Some(error) = &outcome.error {
            return Err(error.clone());
        }
        let rtt_ms = outcome
            .response_time()
            .map(|elapsed| elapsed.as_secs_f64() * 1_000.0);
        let passed = outcome.passed();
        run.ping = PingSummary {
            sent: 1,
            received: u32::from(passed),
            loss_pct: if passed { 0.0 } else { 100.0 },
            rtt_min_ms: rtt_ms,
            rtt_avg_ms: rtt_ms,
            rtt_max_ms: rtt_ms,
            jitter_ms: None,
        };
        run.failure = outcome.failure();
        Ok(())
    }

    /// One batched enrichment call per trace.
    async fn enrich(&self, hops: &mut [HopStat]) {
        let addresses: Vec<IpAddr> = hops
            .iter()
            .filter_map(|hop| hop.address)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if addresses.is_empty() {
            return;
        }
        let results = self.enricher.enrich(&addresses).await;
        let by_address: HashMap<IpAddr, HopEnrichment> =
            addresses.into_iter().zip(results).collect();
        for hop in hops {
            hop.enrichment = hop
                .address
                .and_then(|address| by_address.get(&address).cloned());
        }
    }

    /// Persists a run, feeds the analyzer, then persists and fans out the
    /// resulting events.
    pub async fn record(&self, target: &Target, run: ProbeRun) -> Vec<ReachabilityEvent> {
        if self.store.record_run(&run).await.is_err() {
            self.persist_failures.record();
        }
        let events = {
            let mut state = self.lock();
            if !state.targets.contains_key(&target.id) {
                return Vec::new();
            }
            let analysed = state.analyzer.ingest_analysed(target, &run);
            state.last_runs.insert(target.id.clone(), run.clone());
            analysed
        };
        let _ = self.runs.send(run);
        let mut emitted = Vec::with_capacity(events.len());
        for AnalysedEvent { event, analysis } in events {
            let name = if target.name.trim().is_empty() {
                target.id.as_str()
            } else {
                target.name.as_str()
            };
            if self.store.record_event(&event, name).await.is_err() {
                self.persist_failures.record();
            }
            if let Some(analysis) = &analysis {
                if self.store.record_analysis(&event, analysis).await.is_err() {
                    self.persist_failures.record();
                }
            }
            self.alerts.emit(AlertInput::Reachability(event.clone()));
            let _ = self.events.send(event.clone());
            emitted.push(event);
        }
        emitted
    }

    /// Scheduler loop; returns when `shutdown` turns `true` or its sender drops.
    pub async fn run_scheduler(self: Arc<Self>, mut shutdown: watch::Receiver<bool>) {
        self.scheduler_running.store(true, Ordering::Relaxed);
        while !*shutdown.borrow() {
            let now = Instant::now();
            let (due, wake_at) = {
                let mut state = self.lock();
                let due = state.scheduler.take_due(now);
                (due, state.scheduler.next_wakeup(now))
            };
            for run in due {
                let engine = Arc::clone(&self);
                tokio::spawn(async move {
                    let traced = match engine.run_target(&run.target_id, run.with_trace).await {
                        Ok((probe, _)) => run.with_trace || !probe.hops.is_empty(),
                        Err(_) => run.with_trace,
                    };
                    engine
                        .lock()
                        .scheduler
                        .complete(&run.target_id, Instant::now(), traced);
                    engine.wake.notify_one();
                });
            }
            // Due-but-capped targets wait for a completion notification.
            let sleep = match wake_at {
                Some(at) if at > now => at - now,
                _ => IDLE_WAKEUP,
            };
            tokio::select! {
                () = tokio::time::sleep(sleep) => {}
                () = self.wake.notified() => {}
                changed = shutdown.changed() => {
                    if changed.is_err() {
                        break;
                    }
                }
            }
        }
        self.scheduler_running.store(false, Ordering::Relaxed);
    }
}

/// `PillarBackend` for the reachability pillar.
pub struct ReachabilityBackend {
    engine: Arc<ReachabilityEngine>,
}

impl ReachabilityBackend {
    pub fn new(engine: Arc<ReachabilityEngine>) -> Self {
        Self { engine }
    }
}

fn forward<T, E>(
    mut source: broadcast::Receiver<T>,
    sink: mpsc::Sender<E>,
    map: impl Fn(T) -> Option<E> + Send + 'static,
) where
    T: Clone + Send + 'static,
    E: Send + 'static,
{
    tokio::spawn(async move {
        loop {
            match source.recv().await {
                Ok(item) => {
                    let Some(event) = map(item) else {
                        continue;
                    };
                    if sink.send(event).await.is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });
}

#[async_trait]
impl PillarBackend for ReachabilityBackend {
    type Command = Command;
    type Topic = Topic;

    async fn handle(
        &self,
        command: Command,
        ctx: &BackendContext,
    ) -> Result<Response, RemoteError> {
        let engine = &self.engine;
        match command {
            Command::Read(ReadCommand::Targets) => Ok(Response::Targets(engine.statuses())),
            Command::Read(ReadCommand::Target { target_id }) => engine
                .status(&target_id)
                .map(|status| Response::Target(Box::new(status)))
                .ok_or_else(|| unknown_target(&target_id)),
            Command::Read(ReadCommand::Runs { target_id, query }) => Ok(Response::Runs(
                engine.store.query_runs(&target_id, query).await?,
            )),
            Command::Read(ReadCommand::LatencyHistory { target_id, query }) => Ok(
                Response::LatencyHistory(engine.store.latency_history(&target_id, query).await?),
            ),
            Command::Read(ReadCommand::RollingHops { target_id }) => {
                Ok(Response::RollingHops(engine.rolling_hops(&target_id)))
            }
            Command::Read(ReadCommand::Capabilities) => {
                Ok(Response::Capabilities(engine.capabilities()))
            }
            Command::Read(ReadCommand::Events { target_id, query }) => Ok(Response::Events(
                engine
                    .store
                    .query_events(target_id.as_deref(), query)
                    .await?,
            )),
            Command::Read(ReadCommand::IncidentAnalysis {
                target_id,
                kind,
                ts_unix_ms,
            }) => Ok(Response::IncidentAnalysis(
                engine
                    .store
                    .query_analysis(&target_id, kind, ts_unix_ms)
                    .await?,
            )),
            Command::Read(ReadCommand::HopBlameHistory {
                target_id,
                address,
                ttl,
                query,
            }) => {
                // A hop is named by its address, or by target and TTL when it never answered;
                // anything looser would scan every incident.
                if address.is_none() && (target_id.is_none() || ttl.is_none()) {
                    return Err(RemoteError::new(
                        ErrorCode::BadRequest,
                        "a blame history needs an address, or a target and a hop number",
                    ));
                }
                let mut records = engine
                    .store
                    .query_blame_history(address, target_id.as_deref(), ttl, query)
                    .await?;
                for record in &mut records {
                    record.target_name = engine.target_name(&record.target_id);
                }
                Ok(Response::HopBlameHistory(records))
            }
            Command::Read(ReadCommand::IncidentReport { .. }) => Err(RemoteError::new(
                ErrorCode::Unimplemented,
                "incident reports are rendered by the agent runtime, not the engine",
            )),
            Command::Configure(command) => {
                // A second, narrower gate than the tier check: on Windows a
                // command that makes the LocalSystem agent probe needs an
                // interactive caller (findings F3/F4), and
                // `ProbeLimits` bounds what it can send. Linux already paid
                // for it at the polkit prompt, and an unidentified in-process
                // caller fails closed.
                ConsentGate::check_reachability(ctx.peer.as_ref(), &command)?;
                match command {
                    ConfigureCommand::UpsertTarget(target) => {
                        engine.upsert_target(target).await?;
                        Ok(Response::Ack)
                    }
                    ConfigureCommand::RemoveTarget { target_id } => {
                        if engine.remove_target(&target_id).await? {
                            Ok(Response::Ack)
                        } else {
                            Err(unknown_target(&target_id))
                        }
                    }
                    ConfigureCommand::RunNow { target_id } => {
                        engine.request_run(&target_id)?;
                        Ok(Response::Ack)
                    }
                }
            }
        }
    }

    async fn subscribe(
        &self,
        topic: Topic,
        _ctx: &BackendContext,
    ) -> Result<mpsc::Receiver<Event>, RemoteError> {
        let (tx, rx) = mpsc::channel(self.engine.config.channel_capacity.max(1));
        match topic {
            Topic::Runs { target_id } => {
                forward(self.engine.subscribe_runs(), tx, move |run: ProbeRun| {
                    target_id
                        .as_ref()
                        .is_none_or(|id| *id == run.target_id)
                        .then(|| Event::Run(Box::new(run)))
                });
            }
            Topic::Events => {
                let engine = Arc::clone(&self.engine);
                forward(self.engine.subscribe_events(), tx, move |event| {
                    // Stream the same summary the persisted record carries,
                    // so a live subscriber appends the incident directly
                    // instead of refetching history just for its text.
                    let name = engine.target_name(event.target_id());
                    Some(Event::Incident(Box::new(ReachabilityEventRecord {
                        summary: incident_summary_named(&event, &name),
                        event,
                    })))
                });
            }
        }
        Ok(rx)
    }
}

type SchedulerTask = (watch::Sender<bool>, JoinHandle<()>);

/// Registry-managed lifecycle of the scheduler loop.
pub struct ReachabilityCollector {
    engine: Arc<ReachabilityEngine>,
    mode: PrivilegeMode,
    task: Mutex<Option<SchedulerTask>>,
}

impl ReachabilityCollector {
    pub fn new(engine: Arc<ReachabilityEngine>, mode: PrivilegeMode) -> Self {
        Self {
            engine,
            mode,
            task: Mutex::new(None),
        }
    }

    fn task(&self) -> MutexGuard<'_, Option<SchedulerTask>> {
        self.task.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// [`Collector::health`] as of `now`. Persist failures and alert queue
    /// drops only count while they sit in the health window, and reading
    /// them never resets them.
    pub fn health_at(&self, now: Instant) -> CollectorHealth {
        if self.task().is_none() {
            return CollectorHealth::Unavailable {
                reason: "not started".into(),
            };
        }
        if let Some(reason) = self.engine.prober.degraded_reason() {
            return CollectorHealth::Degraded { reason };
        }
        let persist_failures = self.engine.recent_persist_failures(now);
        if persist_failures > 0 {
            return CollectorHealth::Degraded {
                reason: format!(
                    "{persist_failures} probe runs or events failed to persist in the last {HEALTH_WINDOW_MINUTES} min"
                ),
            };
        }
        let dropped = self.engine.alerts.recent_dropped(now);
        if dropped > 0 {
            return CollectorHealth::Degraded {
                reason: format!(
                    "{dropped} reachability events dropped by a full alert queue in the last {HEALTH_WINDOW_MINUTES} min"
                ),
            };
        }
        CollectorHealth::Healthy
    }
}

#[async_trait]
impl Collector for ReachabilityCollector {
    fn name(&self) -> &str {
        COLLECTOR_NAME
    }

    fn privilege_mode(&self) -> PrivilegeMode {
        self.mode
    }

    async fn start(&self) -> Result<(), CollectorError> {
        let failed = |reason: String| CollectorError::StartFailed {
            name: COLLECTOR_NAME.into(),
            reason,
        };
        if self.task().is_some() {
            return Err(failed("already running".into()));
        }
        self.engine
            .load_targets()
            .await
            .map_err(|err| failed(err.message))?;
        let (shutdown, receiver) = watch::channel(false);
        let handle = tokio::spawn(Arc::clone(&self.engine).run_scheduler(receiver));
        *self.task() = Some((shutdown, handle));
        Ok(())
    }

    async fn stop(&self) -> Result<(), CollectorError> {
        let task = self.task().take();
        if let Some((shutdown, handle)) = task {
            let _ = shutdown.send(true);
            handle.await.map_err(|err| CollectorError::StopFailed {
                name: COLLECTOR_NAME.into(),
                reason: err.to_string(),
            })?;
        }
        Ok(())
    }

    fn health(&self) -> CollectorHealth {
        self.health_at(Instant::now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(id: &str, trace_interval_secs: u32) -> Target {
        let mut target = Target::new(id, "192.0.2.1");
        target.trace_interval_secs = trace_interval_secs;
        target
    }

    #[test]
    fn forced_traces_are_spaced_to_a_quarter_of_the_trace_interval() {
        let limiter = ForcedTraceLimiter::default();
        let a = target("a", 400);
        let now = Instant::now();
        let after = |secs| now + Duration::from_secs(secs);

        assert!(
            limiter.admit(&a, false, true, now),
            "the first forced trace runs"
        );
        assert!(!limiter.admit(&a, false, true, after(99)));
        assert!(limiter.admit(&a, false, true, after(100)));
        assert!(
            !limiter.admit(&a, false, true, after(150)),
            "spacing counts from the last trace"
        );
        assert!(
            limiter.admit(&target("b", 400), false, true, after(150)),
            "targets are limited independently"
        );
    }

    #[test]
    fn requested_traces_always_run_and_reset_the_forced_spacing() {
        let limiter = ForcedTraceLimiter::default();
        let a = target("a", 400);
        let now = Instant::now();

        assert!(limiter.admit(&a, false, true, now));
        assert!(limiter.admit(&a, true, false, now + Duration::from_secs(1)));
        assert!(!limiter.admit(&a, false, true, now + Duration::from_secs(100)));
        assert!(!limiter.admit(&a, false, false, now + Duration::from_secs(1_000)));
        limiter.forget("a");
        assert!(limiter.admit(&a, false, true, now + Duration::from_secs(101)));
    }
}
