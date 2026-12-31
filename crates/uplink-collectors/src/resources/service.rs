//! Resources pillar entry point plus the generic sampler-driven
//! [`Collector`]/[`PillarBackend`] runtime shared by both OS samplers.
//!
//! `windows::build` and `linux::build` each construct their own
//! `Box<dyn ResourceSampler>` (PDH/NVML or PSI/cgroup/hwmon/amdgpu/DRM
//! fdinfo/NVML respectively - see `docs/architecture/contracts.md`) and hand
//! it to [`build_parts`], which owns the sampling loop, settings, alert
//! emission and command/subscription handling. This keeps `windows/mod.rs`
//! and `linux/mod.rs` limited to *what* to sample, not *how* to run a
//! pillar - avoiding forking backend logic per OS while `resources/common`
//! stays frozen.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use parking_lot::{Mutex, RwLock};
use tokio::sync::{mpsc, watch, Notify};
use tokio::task::JoinHandle;
use uplink_core::collector::{Collector, CollectorError, CollectorHealth, PrivilegeMode};
use uplink_core::time::now_unix_ms;
use uplink_proto::alerts::AlertInput;
use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::resources::{
    Command, ConfigureCommand, CpuSensorStatus, Event, MemoryBreakdown, ProcessIoScope,
    ReadCommand, ResourceSettings, ResourceSnapshot, Response, SeriesHistory, SeriesKey, Topic,
    MAX_PROCESS_LIMIT, MIN_SAMPLE_INTERVAL_MS, PILLAR,
};

use super::common::process_usage::PROCESS_USAGE_TICK;
use super::common::{metric_samples, MetricSink, ProcessUsageAggregator, ResourceSampler};
use crate::service::{
    settings_key, AlertSink, BackendContext, BuildError, PillarBackend, PillarBuildContext,
    PillarParts, SettingsStore,
};

/// Builds the resources pillar's [`PillarParts`] around an OS-specific
/// sampler. `collector_name` should be e.g. `"resources.windows"` /
/// `"resources.linux"`.
pub fn build_parts(
    ctx: &PillarBuildContext,
    metrics: Arc<dyn MetricSink>,
    sampler: Box<dyn ResourceSampler + 'static>,
    collector_name: &'static str,
) -> Result<PillarParts<Command, Topic>, BuildError> {
    let runtime = ResourceRuntime::new(ctx, metrics, sampler, collector_name);
    Ok(PillarParts::new(RuntimeBackend(runtime.clone())).with_collector(runtime))
}

/// Owns the sampler, its cached settings/latest snapshot, and the background
/// sampling task. Implements both [`Collector`] (lifecycle/health) and,
/// through [`RuntimeBackend`], [`PillarBackend`] (commands/subscriptions).
struct ResourceRuntime {
    /// Lets [`Self::ensure_running`] spawn a task holding an owning `Arc`
    /// even when only reachable through `&self` (e.g. from
    /// `Collector::start`, which never sees the original `Arc`).
    self_weak: Weak<ResourceRuntime>,
    name: &'static str,
    privilege_mode: PrivilegeMode,
    sampler: Mutex<Box<dyn ResourceSampler>>,
    metrics: Arc<dyn MetricSink>,
    alerts: AlertSink,
    settings: Arc<dyn SettingsStore>,
    /// Wakes the sampling loop from its wait when the settings are saved.
    settings_changed: Notify,
    /// The sample interval of the settings as last loaded, shared with the
    /// subscription forwarders.
    sample_interval_ms: Arc<AtomicU32>,
    latest: watch::Sender<Option<Arc<ResourceSnapshot>>>,
    /// When `latest` was sampled and whether it carries `top_processes`.
    latest_meta: Mutex<Option<LatestMeta>>,
    /// What the collector reports: [`Self::sampler_health`] unless per-app
    /// usage recording is failing while sampling is fine.
    health: RwLock<CollectorHealth>,
    /// Health as the sampling loop last judged it.
    sampler_health: RwLock<CollectorHealth>,
    /// Why per-app usage is not being recorded, while it is not.
    usage_failure: RwLock<Option<String>>,
    running: AtomicBool,
    task: Mutex<Option<JoinHandle<()>>>,
    usage_task: Mutex<Option<JoinHandle<()>>>,
    /// Count of active [`Topic::Snapshot`] subscriptions with
    /// `include_processes: true`. The background sampling loop gathers
    /// `top_processes` only while this is non-zero, so a subscriber that
    /// opts out (e.g. the widget feed) does not pay for process enumeration
    /// it discards - unless another subscriber still wants it, since the
    /// loop and its cached [`Self::latest`] snapshot are shared.
    process_subscribers: AtomicUsize,
    /// The last forced CPU sensor probe, so a caller that loops on
    /// [`ReadCommand::ProbeCpuSensor`] cannot make the agent hammer the driver.
    cpu_probe: Mutex<Option<(Instant, CpuSensorStatus)>>,
    /// Answers [`ReadCommand::MemoryBreakdown`]; read only when asked.
    memory: Mutex<MemoryBreakdownCache>,
    /// Series names already formatted, so a steady-state tick formats none.
    series_names: Mutex<SeriesNames>,
}

/// Formats each [`SeriesKey`]'s store series name once.
#[derive(Default)]
pub struct SeriesNames(HashMap<SeriesKey, Box<str>>);

impl SeriesNames {
    pub fn name(&mut self, key: &SeriesKey) -> &str {
        if !self.0.contains_key(key) {
            self.0.insert(key.clone(), key.series_name().into());
        }
        &self.0[key]
    }
}

/// A sample slower than this can visibly delay an update.
const SLOW_SAMPLE: Duration = Duration::from_millis(250);

/// Slow samples are logged at most this often.
const SLOW_SAMPLE_LOG_GAP: Duration = Duration::from_secs(60);

/// The deadline one `interval` after `previous`. Deadlines already missed (an
/// overrun or a suspend) are skipped, keeping the phase, so none are made up.
fn next_deadline(
    previous: tokio::time::Instant,
    interval: Duration,
    now: tokio::time::Instant,
) -> tokio::time::Instant {
    let due = previous + interval;
    if due >= now {
        return due;
    }
    let into_period = (now - previous).as_nanos() % interval.as_nanos().max(1);
    now + interval - Duration::from_nanos(u64::try_from(into_period).unwrap_or(0))
}

/// Chooses which samples one subscriber receives.
struct Pacer {
    interval: Duration,
    /// When the next push is due; `None` before the first.
    due: Option<tokio::time::Instant>,
    /// The sample interval `due` was set against, once it follows a fresh
    /// sample's arrival rather than the time of subscribing.
    phase_of: Option<Duration>,
}

impl Pacer {
    fn new(interval: Duration) -> Self {
        Self {
            interval,
            due: None,
            phase_of: None,
        }
    }

    /// Notes the push of an already cached snapshot.
    fn sent_cached(&mut self, now: tokio::time::Instant) {
        self.due = Some(now + self.interval);
    }

    /// Whether the sample arriving at `now` is pushed.
    fn admit(&mut self, now: tokio::time::Instant, sample_interval: Duration) -> bool {
        if self.interval <= sample_interval {
            self.phase_of = None;
            return true;
        }
        // Half a sample of slack, so a slightly early sample is not dropped.
        let slack = sample_interval / 2;
        if self.due.is_some_and(|due| now + slack < due) {
            return false;
        }
        // Counting from the previous deadline keeps the average rate; after a
        // gap or a new sample interval the schedule restarts from this sample.
        self.due = Some(match self.due {
            Some(due)
                if self.phase_of == Some(sample_interval) && now + slack < due + self.interval =>
            {
                due + self.interval
            }
            _ => now + self.interval,
        });
        self.phase_of = Some(sample_interval);
        true
    }
}

/// A probe requested within this window of the previous forced probe gets that probe's status.
const CPU_PROBE_COALESCE: Duration = Duration::from_secs(2);

/// A memory breakdown answers repeated reads for this long.
const MEMORY_BREAKDOWN_TTL: Duration = Duration::from_secs(1);

/// Per-OS reader of the system [`MemoryBreakdown`]. Blocking; the service
/// calls it on `spawn_blocking`. Absent figures are `None`, never an error.
pub trait MemoryBreakdownSource: Send {
    fn read(&mut self) -> MemoryBreakdown;
}

/// The last breakdown read, reused while younger than the TTL so a UI that
/// polls from several views reads the OS once.
struct MemoryBreakdownCache {
    source: Box<dyn MemoryBreakdownSource>,
    last: Option<(Instant, MemoryBreakdown)>,
}

impl MemoryBreakdownCache {
    fn new(source: Box<dyn MemoryBreakdownSource>) -> Self {
        Self { source, last: None }
    }

    fn read(&mut self, ttl: Duration) -> MemoryBreakdown {
        if let Some((at, breakdown)) = self.last {
            if at.elapsed() < ttl {
                return breakdown;
            }
        }
        let breakdown = self.source.read();
        self.last = Some((Instant::now(), breakdown));
        breakdown
    }
}

#[derive(Clone, Copy)]
struct LatestMeta {
    sampled_at: Instant,
    with_processes: bool,
}

impl LatestMeta {
    /// A one-off read may reuse the cached snapshot only while it is younger
    /// than the sample interval and already carries the process table.
    fn serves_read(&self, interval: Duration) -> bool {
        self.with_processes && self.sampled_at.elapsed() < interval
    }
}

/// Registers demand for `top_processes` in the shared sampling loop for as
/// long as it is alive; releases it on drop (subscription end, however that
/// happens).
struct ProcessDemandGuard(Arc<ResourceRuntime>);

impl Drop for ProcessDemandGuard {
    fn drop(&mut self) {
        self.0.process_subscribers.fetch_sub(1, Ordering::Relaxed);
    }
}

impl ResourceRuntime {
    fn new(
        ctx: &PillarBuildContext,
        metrics: Arc<dyn MetricSink>,
        sampler: Box<dyn ResourceSampler + 'static>,
        name: &'static str,
    ) -> Arc<Self> {
        Arc::new_cyclic(|weak| Self {
            self_weak: weak.clone(),
            name,
            privilege_mode: ctx.privilege_mode,
            sampler: Mutex::new(sampler),
            metrics,
            alerts: ctx.alerts.for_source(),
            settings: ctx.settings.clone(),
            settings_changed: Notify::new(),
            sample_interval_ms: Arc::new(AtomicU32::new(
                ResourceSettings::default().sample_interval_ms,
            )),
            latest: watch::channel(None).0,
            latest_meta: Mutex::new(None),
            health: RwLock::new(CollectorHealth::Unavailable {
                reason: "not started".into(),
            }),
            sampler_health: RwLock::new(CollectorHealth::Unavailable {
                reason: "not started".into(),
            }),
            usage_failure: RwLock::new(None),
            running: AtomicBool::new(false),
            task: Mutex::new(None),
            usage_task: Mutex::new(None),
            process_subscribers: AtomicUsize::new(0),
            cpu_probe: Mutex::new(None),
            memory: Mutex::new(MemoryBreakdownCache::new(platform_memory_source())),
            series_names: Mutex::default(),
        })
    }

    fn settings_key(&self) -> String {
        settings_key(PILLAR, "settings")
    }

    async fn load_settings(&self) -> ResourceSettings {
        let settings = self
            .settings
            .load_or_default::<ResourceSettings>(&self.settings_key())
            .await
            .unwrap_or_default()
            .clamped();
        self.sample_interval_ms
            .store(settings.sample_interval_ms, Ordering::Relaxed);
        settings
    }

    /// Waits until one sampling interval after `previous`, the deadline of the
    /// last sample, and returns the deadline reached. A settings change moves
    /// that deadline, so a shorter interval applies at once while repeated
    /// saves never sample more often than the interval.
    async fn wait_for_next_sample(
        &self,
        previous: tokio::time::Instant,
        interval_ms: u32,
    ) -> tokio::time::Instant {
        let interval = Duration::from_millis(u64::from(interval_ms));
        let mut due = next_deadline(previous, interval, tokio::time::Instant::now());
        loop {
            tokio::select! {
                () = tokio::time::sleep_until(due) => return due,
                () = self.settings_changed.notified() => {
                    let interval_ms = self.load_settings().await.sample_interval_ms;
                    // Already past means now, so later deadlines count from now.
                    due = (previous + Duration::from_millis(u64::from(interval_ms)))
                        .max(tokio::time::Instant::now());
                }
            }
        }
    }

    /// Whether the background sampling loop should gather `top_processes` on
    /// its next tick: at least one active subscription still wants it.
    fn wants_processes(&self) -> bool {
        self.process_subscribers.load(Ordering::Relaxed) > 0
    }

    /// Runs one blocking sample on the sampler's owning thread, records it,
    /// feeds the alert engine and updates health/latest. Subscribers are not
    /// woken; the sampling loop does that, so a one-off read pushes nothing.
    ///
    /// Health is set exactly once per tick, from that tick's own outcome
    /// (sampled, panicked, or sampled-but-not-persisted). Setting it once is
    /// what lets [`Self::set_health`] log only real transitions: a mid-tick
    /// `Healthy` followed by a `Degraded` would flip every tick and either
    /// spam the log or (as before) say nothing at all.
    async fn sample_once(
        self: &Arc<Self>,
        settings: ResourceSettings,
        gather_processes: bool,
    ) -> Option<Arc<ResourceSnapshot>> {
        let this = self.clone();
        let result = tokio::task::spawn_blocking(move || {
            let mut sampler = this.sampler.lock();
            sampler.sample(&settings, gather_processes)
        })
        .await;

        let snapshot = match result {
            Ok(Ok(snapshot)) => snapshot,
            Ok(Err(err)) => {
                self.set_health(CollectorHealth::Degraded {
                    reason: err.to_string(),
                });
                return None;
            }
            Err(join_err) => {
                self.set_health(CollectorHealth::Unavailable {
                    reason: format!("sampler task panicked: {join_err}"),
                });
                return None;
            }
        };

        let samples = metric_samples(&snapshot);
        if self.alerts.wants_metrics() {
            let mut names = self.series_names.lock();
            for sample in &samples {
                self.alerts
                    .emit_metric(names.name(&sample.key), sample.value, sample.ts_unix_ms);
            }
        }
        // A sampler that reads the OS fine but whose samples never reach the
        // store leaves every history view permanently empty, which is exactly
        // as broken as not sampling at all - so a failed write is a degraded
        // collector, not merely a log line.
        self.set_health(match self.metrics.record(samples).await {
            Ok(()) => CollectorHealth::Healthy,
            Err(err) => CollectorHealth::Degraded {
                reason: format!("samples not persisted: {err}"),
            },
        });
        let snapshot = Arc::new(snapshot);
        *self.latest_meta.lock() = Some(LatestMeta {
            sampled_at: Instant::now(),
            with_processes: gather_processes,
        });
        self.latest.send_if_modified(|latest| {
            *latest = Some(snapshot.clone());
            false
        });
        Some(snapshot)
    }

    /// Records `health` and, only when it differs from the value already
    /// held, logs it and feeds the alert engine.
    ///
    /// Sampling runs once per `sample_interval_ms` for the whole life of the
    /// agent, so logging every tick would bury the log and logging nothing
    /// (the previous behaviour) hid a sampler that failed on every tick
    /// behind a collector that still looked registered. Logging the
    /// transition reports the reason once when it breaks, and again when it
    /// recovers.
    fn set_health(&self, health: CollectorHealth) {
        *self.sampler_health.write() = health;
        self.publish_health();
    }

    /// Sets or clears the reason per-app usage is not being recorded and
    /// republishes health.
    fn set_usage_failure(&self, failure: Option<String>) {
        *self.usage_failure.write() = failure;
        self.publish_health();
    }

    /// A healthy sampler with failing per-app recording is degraded; every
    /// other sampler state is reported as it is.
    fn publish_health(&self) {
        let health = match (
            self.sampler_health.read().clone(),
            self.usage_failure.read().clone(),
        ) {
            (CollectorHealth::Healthy, Some(reason)) => CollectorHealth::Degraded { reason },
            (health, _) => health,
        };
        let changed = *self.health.read() != health;
        *self.health.write() = health.clone();
        if !changed {
            return;
        }
        match &health {
            CollectorHealth::Healthy => {
                tracing::info!(collector = self.name, "resources collector healthy")
            }
            CollectorHealth::Starting => {
                tracing::info!(collector = self.name, "resources collector starting")
            }
            CollectorHealth::Degraded { reason } => {
                tracing::warn!(collector = self.name, %reason, "resources collector degraded")
            }
            CollectorHealth::Unavailable { reason } => {
                if unavailable_level(reason) == tracing::Level::INFO {
                    tracing::info!(collector = self.name, "resources collector stopped")
                } else {
                    tracing::error!(collector = self.name, %reason, "resources collector unavailable")
                }
            }
            CollectorHealth::Unsupported { reason } => {
                tracing::info!(collector = self.name, %reason, "resources collector not supported here")
            }
        }
        self.alerts.emit(AlertInput::CollectorHealth {
            collector: self.name.to_string(),
            health,
            ts_unix_ms: now_unix_ms(),
        });
    }

    /// Reads, folds and stores one per-app usage tick when recording is on.
    /// A write or read failure degrades health with its reason until a later
    /// tick succeeds.
    async fn record_usage_once(
        self: &Arc<Self>,
        aggregator: &mut ProcessUsageAggregator,
    ) -> UsageStep {
        if !self.load_settings().await.process_history_enabled {
            // Counters from before the pause would turn the first tick back
            // into one long, misleading interval.
            *aggregator = ProcessUsageAggregator::new();
            self.set_usage_failure(None);
            return UsageStep::Disabled;
        }
        let this = self.clone();
        let read = tokio::task::spawn_blocking(move || this.sampler.lock().process_usage()).await;
        let tick = match read {
            Ok(Ok(Some(tick))) => tick,
            Ok(Ok(None)) => return UsageStep::Unsupported,
            Ok(Err(err)) => {
                self.set_usage_failure(Some(format!("per-app usage not read: {err}")));
                return UsageStep::Failed;
            }
            Err(join_err) => {
                self.set_usage_failure(Some(format!("per-app usage not read: {join_err}")));
                return UsageStep::Failed;
            }
        };
        let Some(rows) = aggregator.observe(tick) else {
            return UsageStep::Warming;
        };
        match self.metrics.record_process_usage(rows).await {
            Ok(()) => {
                self.set_usage_failure(None);
                UsageStep::Recorded
            }
            Err(err) => {
                self.set_usage_failure(Some(format!("per-app usage not persisted: {err}")));
                UsageStep::Failed
            }
        }
    }

    /// Records per-app usage every [`PROCESS_USAGE_TICK`] until the platform
    /// turns out to have no source.
    async fn run_usage_loop(self: Arc<Self>) {
        let mut aggregator = ProcessUsageAggregator::new();
        let mut ticker = tokio::time::interval(PROCESS_USAGE_TICK);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            if self.record_usage_once(&mut aggregator).await == UsageStep::Unsupported {
                return;
            }
        }
    }

    /// How the per-app usage source covers I/O, for labelling charts.
    async fn process_io_scope(self: &Arc<Self>) -> ProcessIoScope {
        if let Some(snapshot) = self.latest.borrow().as_ref() {
            return snapshot.capabilities.process_io;
        }
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.sampler.lock().capabilities().process_io)
            .await
            .unwrap_or_default()
    }

    /// Forces a CPU sensor probe on the sampler's owning thread and returns its status, or the
    /// previous forced probe's status when it is younger than `coalesce`. The cached snapshot is
    /// dropped after a real probe so the next `Snapshot` read samples fresh capabilities.
    async fn probe_cpu_sensor(
        self: &Arc<Self>,
        coalesce: Duration,
    ) -> Result<CpuSensorStatus, RemoteError> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            // Held across the probe so concurrent callers queue and then coalesce.
            let mut last = this.cpu_probe.lock();
            if let Some((at, status)) = last.as_ref() {
                if at.elapsed() < coalesce {
                    return Ok(status.clone());
                }
            }
            let status = this.sampler.lock().probe_cpu_sensor().ok_or_else(|| {
                RemoteError::new(
                    ErrorCode::Unimplemented,
                    "The CPU package sensor check exists on Windows only",
                )
            })?;
            *last = Some((Instant::now(), status.clone()));
            *this.latest_meta.lock() = None;
            Ok(status)
        })
        .await
        .map_err(|err| RemoteError::new(ErrorCode::Internal, err.to_string()))?
    }

    async fn memory_breakdown(self: &Arc<Self>) -> Result<MemoryBreakdown, RemoteError> {
        let this = self.clone();
        // The lock is held across the read so concurrent callers share it.
        tokio::task::spawn_blocking(move || this.memory.lock().read(MEMORY_BREAKDOWN_TTL))
            .await
            .map_err(|err| RemoteError::new(ErrorCode::Internal, err.to_string()))
    }

    /// Spawns the sampling loop if it isn't already running. Idempotent, and
    /// called from both [`Collector::start`] (privileged agent lifecycle)
    /// and every [`RuntimeBackend`] command/subscription (degraded in-process
    /// mode, where nothing ever calls `start`) - either path gets data
    /// flowing into the store/alert engine at `sample_interval_ms`.
    fn ensure_running(&self) {
        let mut task = self.task.lock();
        if task.is_some() {
            return;
        }
        let Some(runtime) = self.self_weak.upgrade() else {
            return;
        };
        // Set *before* spawning, and only on the path that actually spawns:
        // from here on the loop exists and its samples are on their way to
        // the sink, so the initial "not started" would be a lie - it was
        // read as one by `cargo xtask smoke` for the whole ~2s first tick of
        // the Windows sampler. `Starting` rather than
        // `Unavailable` because the collector *is* running and will produce
        // data; it just has no reading yet, and rather than `Degraded`
        // because that transient state is not itself a limitation to
        // recognise by matching a reason string. The first
        // completed tick replaces this with that tick's own outcome.
        self.set_health(CollectorHealth::Starting);
        let usage_runtime = runtime.clone();
        *task = Some(tokio::spawn(async move {
            let mut deadline = tokio::time::Instant::now();
            let mut slow_logged: Option<tokio::time::Instant> = None;
            loop {
                let settings = runtime.load_settings().await;
                let gather_processes = runtime.wants_processes();
                let interval_ms = settings.sample_interval_ms;
                let started = tokio::time::Instant::now();
                if runtime
                    .sample_once(settings, gather_processes)
                    .await
                    .is_some()
                {
                    runtime.latest.send_modify(|_| {});
                }
                let took = started.elapsed();
                if took > SLOW_SAMPLE
                    && slow_logged.is_none_or(|at| at.elapsed() >= SLOW_SAMPLE_LOG_GAP)
                {
                    tracing::debug!(collector = runtime.name, ?took, "slow resource sample");
                    slow_logged = Some(tokio::time::Instant::now());
                }
                deadline = runtime.wait_for_next_sample(deadline, interval_ms).await;
            }
        }));
        *self.usage_task.lock() = Some(tokio::spawn(usage_runtime.run_usage_loop()));
    }
}

/// Outcome of one per-app usage tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UsageStep {
    /// Recording is switched off.
    Disabled,
    /// The platform has no per-app usage source.
    Unsupported,
    /// A first reading, which has nothing to compare against yet.
    Warming,
    Recorded,
    Failed,
}

#[async_trait]
impl Collector for ResourceRuntime {
    fn name(&self) -> &str {
        self.name
    }

    fn privilege_mode(&self) -> PrivilegeMode {
        self.privilege_mode
    }

    async fn start(&self) -> Result<(), CollectorError> {
        if self.running.swap(true, Ordering::SeqCst) {
            return Err(CollectorError::StartFailed {
                name: self.name.to_string(),
                reason: "already started".into(),
            });
        }
        self.ensure_running();
        Ok(())
    }

    async fn stop(&self) -> Result<(), CollectorError> {
        self.running.store(false, Ordering::SeqCst);
        if let Some(handle) = self.task.lock().take() {
            handle.abort();
        }
        if let Some(handle) = self.usage_task.lock().take() {
            handle.abort();
        }
        // The mirror image of the startup lie, and the one that never
        // expired: without this the last tick's `Healthy` stood for the life
        // of the process, so a paused (`RunningAgent::pause`) or stopped
        // agent still reported a healthy collector that was sampling nothing.
        self.set_health(CollectorHealth::Unavailable {
            reason: STOPPED_REASON.into(),
        });
        Ok(())
    }

    fn health(&self) -> CollectorHealth {
        self.health.read().clone()
    }
}

/// Health reason of a collector that was stopped on purpose. Clients receive
/// it and the agent's service health compares against this exact text.
const STOPPED_REASON: &str = "stopped";

/// How loudly an unavailable collector is logged: a deliberate stop is not a
/// fault.
fn unavailable_level(reason: &str) -> tracing::Level {
    if reason == STOPPED_REASON {
        tracing::Level::INFO
    } else {
        tracing::Level::ERROR
    }
}

/// [`PillarBackend`] adapter over [`ResourceRuntime`]. A separate type
/// because `PillarBackend` and `Collector` have different object-safety
/// requirements (`Arc<dyn Collector>` vs `Arc<dyn PillarBackend<..>>`).
struct RuntimeBackend(Arc<ResourceRuntime>);

#[async_trait]
impl PillarBackend for RuntimeBackend {
    type Command = Command;
    type Topic = Topic;

    async fn handle(
        &self,
        command: Command,
        _ctx: &BackendContext,
    ) -> Result<Response, RemoteError> {
        self.0.ensure_running();
        let runtime = &self.0;
        match command {
            Command::Read(ReadCommand::Snapshot) => {
                let settings = runtime.load_settings().await;
                let interval = Duration::from_millis(settings.sample_interval_ms as u64);
                let meta = *runtime.latest_meta.lock();
                let cached = meta
                    .filter(|meta| meta.serves_read(interval))
                    .and_then(|_| runtime.latest.borrow().clone());
                let snapshot = match cached {
                    Some(snapshot) => snapshot,
                    // An explicit one-off read always gets the full snapshot -
                    // only the background loop feeding subscribers is demand
                    // gated (see `wants_processes`). The result is cached for
                    // the next read within the interval.
                    None => runtime.sample_once(settings, true).await.ok_or_else(|| {
                        RemoteError::new(ErrorCode::Internal, "no resource snapshot available yet")
                    })?,
                };
                Ok(Response::Snapshot(Box::new((*snapshot).clone())))
            }
            Command::Read(ReadCommand::ListSeries) => {
                Ok(Response::Series(runtime.metrics.list_series().await?))
            }
            Command::Read(ReadCommand::History { series, query }) => {
                let points = runtime.metrics.history(&series, query).await?;
                Ok(Response::History(SeriesHistory {
                    key: series,
                    points,
                }))
            }
            Command::Read(ReadCommand::Processes { sort, limit }) => {
                let limit = limit.min(MAX_PROCESS_LIMIT);
                let runtime = runtime.clone();
                let processes = tokio::task::spawn_blocking(move || {
                    runtime.sampler.lock().processes(sort, limit)
                })
                .await
                .map_err(|err| RemoteError::new(ErrorCode::Internal, err.to_string()))??;
                Ok(Response::Processes(processes))
            }
            Command::Read(ReadCommand::ProcessHistory(query)) => {
                query
                    .validate()
                    .map_err(|reason| RemoteError::new(ErrorCode::BadRequest, reason))?;
                let mut history = runtime.metrics.process_history(query).await?;
                history.io_scope = runtime.process_io_scope().await;
                history.recording = runtime.load_settings().await.process_history_enabled;
                Ok(Response::ProcessHistory(history))
            }
            Command::Read(ReadCommand::Settings) => {
                Ok(Response::Settings(runtime.load_settings().await))
            }
            Command::Read(ReadCommand::ProbeCpuSensor) => Ok(Response::CpuSensor(
                runtime.probe_cpu_sensor(CPU_PROBE_COALESCE).await?,
            )),
            Command::Read(ReadCommand::MemoryBreakdown) => {
                Ok(Response::MemoryBreakdown(runtime.memory_breakdown().await?))
            }
            Command::Configure(ConfigureCommand::SetSettings(settings)) => {
                // Values over a bound are refused rather than altered; an
                // interval under the minimum is raised to it.
                settings
                    .validate()
                    .map_err(|reason| RemoteError::new(ErrorCode::BadRequest, reason))?;
                runtime
                    .settings
                    .save_typed(&runtime.settings_key(), &settings.clamped())
                    .await?;
                runtime.settings_changed.notify_one();
                Ok(Response::Ack)
            }
        }
    }

    async fn subscribe(
        &self,
        topic: Topic,
        _ctx: &BackendContext,
    ) -> Result<mpsc::Receiver<Event>, RemoteError> {
        self.0.ensure_running();
        let Topic::Snapshot {
            interval_ms,
            include_processes,
        } = topic;
        let interval_ms = interval_ms.max(MIN_SAMPLE_INTERVAL_MS) as u64;
        let mut latest_rx = self.0.latest.subscribe();
        let (tx, rx) = mpsc::channel(4);

        // Registers this subscription's demand for `top_processes` for as
        // long as its forwarding task below is alive; `None` when it opted
        // out, so it never keeps the shared loop gathering processes alone.
        let process_demand = include_processes.then(|| {
            self.0.process_subscribers.fetch_add(1, Ordering::Relaxed);
            ProcessDemandGuard(self.0.clone())
        });

        // Immediate first push if a snapshot already exists, then the samples
        // the pacer admits for as long as the receiver stays open.
        let mut pacer = Pacer::new(Duration::from_millis(interval_ms));
        if let Some(snapshot) = latest_rx.borrow_and_update().clone() {
            let _ = tx.try_send(Event::Snapshot(Box::new((*snapshot).clone())));
            pacer.sent_cached(tokio::time::Instant::now());
        }
        let sample_interval_ms = self.0.sample_interval_ms.clone();
        tokio::spawn(async move {
            let _process_demand = process_demand;
            loop {
                tokio::select! {
                    () = tx.closed() => break,
                    changed = latest_rx.changed() => if changed.is_err() {
                        break;
                    },
                }
                let sample_interval =
                    Duration::from_millis(u64::from(sample_interval_ms.load(Ordering::Relaxed)));
                if !pacer.admit(tokio::time::Instant::now(), sample_interval) {
                    continue;
                }
                let Some(snapshot) = latest_rx.borrow_and_update().clone() else {
                    continue;
                };
                if tx
                    .send(Event::Snapshot(Box::new((*snapshot).clone())))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });
        Ok(rx)
    }
}

/// Pillar entry point called by the agent integration step (frozen
/// signature - see `docs/architecture/contracts.md`). Builds the
/// platform-appropriate sampler and wires it into the shared runtime above.
pub fn build(
    ctx: &PillarBuildContext,
    metrics: Arc<dyn MetricSink>,
) -> Result<PillarParts<Command, Topic>, BuildError> {
    let (sampler, name) = platform_sampler(ctx)?;
    build_parts(ctx, metrics, sampler, name)
}

#[cfg(target_os = "windows")]
fn platform_sampler(
    ctx: &PillarBuildContext,
) -> Result<(Box<dyn ResourceSampler>, &'static str), BuildError> {
    let sampler = super::windows::WindowsResourceSampler::new(ctx)?;
    Ok((Box::new(sampler), "resources.windows"))
}

#[cfg(target_os = "linux")]
fn platform_sampler(
    ctx: &PillarBuildContext,
) -> Result<(Box<dyn ResourceSampler>, &'static str), BuildError> {
    let sampler = super::linux::LinuxResourceSampler::new(ctx)?;
    Ok((Box::new(sampler), "resources.linux"))
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn platform_sampler(
    _ctx: &PillarBuildContext,
) -> Result<(Box<dyn ResourceSampler>, &'static str), BuildError> {
    Err(BuildError::UnsupportedPlatform)
}

#[cfg(target_os = "windows")]
fn platform_memory_source() -> Box<dyn MemoryBreakdownSource> {
    Box::new(super::windows::WindowsMemoryBreakdown::new())
}

#[cfg(target_os = "linux")]
fn platform_memory_source() -> Box<dyn MemoryBreakdownSource> {
    Box::new(super::linux::LinuxMemoryBreakdown::new())
}

/// Total and free memory only, so the command answers where no OS reader
/// fills the rest of the breakdown.
#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn platform_memory_source() -> Box<dyn MemoryBreakdownSource> {
    struct TotalsOnlyMemory(Option<sysinfo::System>);

    impl MemoryBreakdownSource for TotalsOnlyMemory {
        fn read(&mut self) -> MemoryBreakdown {
            let system = self.0.get_or_insert_with(sysinfo::System::new);
            system.refresh_memory();
            MemoryBreakdown {
                total: system.total_memory(),
                free: Some(system.free_memory()),
                sampled_unix_ms: now_unix_ms(),
                ..MemoryBreakdown::default()
            }
        }
    }

    Box::new(TotalsOnlyMemory(None))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    use uplink_proto::query::{HistoryQuery, SeriesPoint, TimeRange};
    use uplink_proto::resources::{
        CpuStats, MemoryStats, ProcessHistory, ProcessHistoryQuery, ProcessSort, ProcessStats,
        ResourceCapabilities, SeriesDescriptor, SeriesKey, SystemStats, UsageMetric,
        MAX_SAMPLE_INTERVAL_MS,
    };

    use crate::error::{PersistError, SourceError};
    use crate::resources::common::{
        AppKey, AppKind, MetricSample, ProcessUsageRow, ProcessUsageTick, UsageTickRows,
    };

    #[test]
    fn only_a_deliberate_stop_is_logged_below_error() {
        assert_eq!(unavailable_level(STOPPED_REASON), tracing::Level::INFO);
        assert_eq!(
            unavailable_level("sampler panicked: stopped"),
            tracing::Level::ERROR
        );
    }

    struct CountingSampler(Arc<AtomicU32>);

    /// Answers the CPU sensor probe with a status numbered by how many probes ran.
    struct ProbingSampler {
        probes: Arc<AtomicU32>,
        supported: bool,
    }

    impl ResourceSampler for ProbingSampler {
        fn capabilities(&self) -> ResourceCapabilities {
            ResourceCapabilities::default()
        }

        fn sample(
            &mut self,
            settings: &ResourceSettings,
            gather_processes: bool,
        ) -> Result<ResourceSnapshot, SourceError> {
            CountingSampler(Arc::new(AtomicU32::new(0))).sample(settings, gather_processes)
        }

        fn processes(
            &mut self,
            _sort: ProcessSort,
            _limit: u32,
        ) -> Result<Vec<ProcessStats>, SourceError> {
            Ok(vec![])
        }

        fn probe_cpu_sensor(&mut self) -> Option<CpuSensorStatus> {
            let n = self.probes.fetch_add(1, Ordering::SeqCst) + 1;
            self.supported.then(|| CpuSensorStatus {
                detail: format!("probe {n}"),
                ..CpuSensorStatus::default()
            })
        }
    }

    impl ResourceSampler for CountingSampler {
        fn capabilities(&self) -> ResourceCapabilities {
            ResourceCapabilities::default()
        }

        fn sample(
            &mut self,
            _settings: &ResourceSettings,
            _gather_processes: bool,
        ) -> Result<ResourceSnapshot, SourceError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(ResourceSnapshot {
                ts_unix_ms: 0,
                cpu: CpuStats {
                    total_pct: 1.0,
                    per_core_pct: vec![],
                    frequency_mhz: None,
                    physical_cores: None,
                },
                memory: MemoryStats::default(),
                disks: vec![],
                interfaces: vec![],
                gpus: vec![],
                top_processes: vec![],
                system: SystemStats {
                    uptime_secs: 1,
                    load_average: None,
                },
                pressure: None,
                temperatures: vec![],
                capabilities: ResourceCapabilities::default(),
            })
        }

        fn processes(
            &mut self,
            _sort: ProcessSort,
            _limit: u32,
        ) -> Result<Vec<ProcessStats>, SourceError> {
            Ok(vec![])
        }
    }

    struct NullSink;

    #[async_trait]
    impl MetricSink for NullSink {
        async fn record(&self, _samples: Vec<MetricSample>) -> Result<(), PersistError> {
            Ok(())
        }

        async fn list_series(&self) -> Result<Vec<SeriesDescriptor>, PersistError> {
            Ok(vec![])
        }

        async fn history(
            &self,
            _key: &SeriesKey,
            _query: HistoryQuery,
        ) -> Result<Vec<SeriesPoint>, PersistError> {
            Ok(vec![])
        }
    }

    fn runtime(calls: &Arc<AtomicU32>) -> Arc<ResourceRuntime> {
        let ctx = PillarBuildContext::in_memory(PrivilegeMode::Privileged);
        ResourceRuntime::new(
            &ctx,
            Arc::new(NullSink),
            Box::new(CountingSampler(calls.clone())),
            "resources.test",
        )
    }

    #[tokio::test]
    async fn a_sample_is_cached_without_any_subscriber() {
        let calls = Arc::new(AtomicU32::new(0));
        let runtime = runtime(&calls);
        assert!(runtime.latest.borrow().is_none());

        let settings = runtime.load_settings().await;
        runtime.sample_once(settings, true).await.expect("sampled");

        assert!(runtime.latest.borrow().is_some());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn read_snapshot_serves_the_cache_until_the_interval_passes() {
        let calls = Arc::new(AtomicU32::new(0));
        let runtime = runtime(&calls);
        let backend = RuntimeBackend(runtime.clone());
        let ctx = BackendContext::in_process();
        // Saving starts the background loop, whose own tick gathers no processes.
        // Once that tick is done the first read samples with processes, and the
        // interval is far longer than this test, so every later read must come
        // from the cache.
        save(&runtime, MAX_SAMPLE_INTERVAL_MS).await.unwrap();
        wait_for_first_sample(&runtime).await;
        backend
            .handle(Command::Read(ReadCommand::Snapshot), &ctx)
            .await
            .expect("snapshot");
        let baseline = calls.load(Ordering::SeqCst);

        for _ in 0..3 {
            backend
                .handle(Command::Read(ReadCommand::Snapshot), &ctx)
                .await
                .expect("snapshot");
        }
        assert_eq!(
            calls.load(Ordering::SeqCst),
            baseline,
            "fresh reads must not sample"
        );
    }

    fn probing_runtime(probes: &Arc<AtomicU32>, supported: bool) -> Arc<ResourceRuntime> {
        let ctx = PillarBuildContext::in_memory(PrivilegeMode::Privileged);
        ResourceRuntime::new(
            &ctx,
            Arc::new(NullSink),
            Box::new(ProbingSampler {
                probes: probes.clone(),
                supported,
            }),
            "resources.test",
        )
    }

    /// Answers with a breakdown whose `total` is the number of reads so far.
    struct CountingMemory(Arc<AtomicU32>);

    impl MemoryBreakdownSource for CountingMemory {
        fn read(&mut self) -> MemoryBreakdown {
            let reads = self.0.fetch_add(1, Ordering::SeqCst) + 1;
            MemoryBreakdown {
                total: u64::from(reads),
                free: Some(1),
                ..MemoryBreakdown::default()
            }
        }
    }

    async fn save(
        runtime: &Arc<ResourceRuntime>,
        sample_interval_ms: u32,
    ) -> Result<Response, RemoteError> {
        let settings = ResourceSettings {
            sample_interval_ms,
            ..ResourceSettings::default()
        };
        RuntimeBackend(runtime.clone())
            .handle(
                Command::Configure(ConfigureCommand::SetSettings(settings)),
                &BackendContext::in_process(),
            )
            .await
    }

    #[tokio::test]
    async fn an_interval_over_the_maximum_is_refused_and_a_stored_one_is_clamped() {
        let ctx = PillarBuildContext::in_memory(PrivilegeMode::Degraded);
        let sampler = Box::new(CountingSampler(Arc::default()));
        let runtime = ResourceRuntime::new(&ctx, Arc::new(NullSink), sampler, "test");

        let err = save(&runtime, u32::MAX).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::BadRequest);

        let stored = ResourceSettings {
            sample_interval_ms: u32::MAX,
            process_interval_ms: u32::MAX,
            top_n_processes: u32::MAX,
            process_history_enabled: false,
            ..ResourceSettings::default()
        };
        ctx.settings
            .save_typed(&runtime.settings_key(), &stored)
            .await
            .unwrap();
        let loaded = runtime.load_settings().await;
        assert_eq!(loaded.sample_interval_ms, MAX_SAMPLE_INTERVAL_MS);
        assert_eq!(loaded.process_interval_ms, MAX_SAMPLE_INTERVAL_MS);
        assert_eq!(loaded.top_n_processes, MAX_PROCESS_LIMIT);
        assert!(!loaded.process_history_enabled, "other settings survive");
        runtime.stop().await.unwrap();
    }

    async fn settle(samples: &AtomicU32, expected: u32) {
        for _ in 0..20_000 {
            if samples.load(Ordering::SeqCst) >= expected {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
            tokio::task::yield_now().await;
        }
        assert_eq!(samples.load(Ordering::SeqCst), expected);
    }

    /// Waits for the background loop to finish its first tick, which is what
    /// takes the health out of `Starting`.
    async fn wait_for_first_sample(runtime: &ResourceRuntime) {
        // Real sleeps, so a paused clock does not move while waiting.
        for _ in 0..20_000 {
            if runtime.health() != CollectorHealth::Starting {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
            tokio::task::yield_now().await;
        }
        assert_ne!(runtime.health(), CollectorHealth::Starting);
    }

    #[tokio::test(start_paused = true)]
    async fn a_shorter_interval_applies_at_once_without_extra_samples() {
        let ctx = PillarBuildContext::in_memory(PrivilegeMode::Degraded);
        let samples = Arc::new(AtomicU32::new(0));
        let sampler = Box::new(CountingSampler(samples.clone()));
        let runtime = ResourceRuntime::new(&ctx, Arc::new(NullSink), sampler, "test");

        save(&runtime, MAX_SAMPLE_INTERVAL_MS).await.unwrap();
        runtime.start().await.unwrap();
        settle(&samples, 1).await;
        // Let the loop reach its wait before the clock moves.
        wait_for_first_sample(&runtime).await;

        tokio::time::advance(Duration::from_secs(5)).await;
        save(&runtime, 1_000).await.unwrap();
        settle(&samples, 2).await;

        // Saving again inside the interval does not sample early.
        for _ in 0..5 {
            save(&runtime, 1_000).await.unwrap();
        }
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        assert_eq!(samples.load(Ordering::SeqCst), 2);
        runtime.stop().await.unwrap();
    }

    /// Numbers every reading in `ts_unix_ms`, so a repeated or skipped snapshot shows.
    struct NumberingSampler(i64);

    impl ResourceSampler for NumberingSampler {
        fn capabilities(&self) -> ResourceCapabilities {
            ResourceCapabilities::default()
        }

        fn sample(
            &mut self,
            settings: &ResourceSettings,
            gather_processes: bool,
        ) -> Result<ResourceSnapshot, SourceError> {
            let mut snapshot =
                CountingSampler(Arc::default()).sample(settings, gather_processes)?;
            self.0 += 1;
            snapshot.ts_unix_ms = self.0;
            Ok(snapshot)
        }

        fn processes(
            &mut self,
            _sort: ProcessSort,
            _limit: u32,
        ) -> Result<Vec<ProcessStats>, SourceError> {
            Ok(vec![])
        }
    }

    /// Takes the next of its delays to store each tick, standing in for the work of a sample.
    struct SlowSink {
        delays_ms: &'static [u64],
        ticks: AtomicUsize,
    }

    #[async_trait]
    impl MetricSink for SlowSink {
        async fn record(&self, _samples: Vec<MetricSample>) -> Result<(), PersistError> {
            let tick = self.ticks.fetch_add(1, Ordering::SeqCst);
            let delay = self.delays_ms[tick % self.delays_ms.len()];
            tokio::time::sleep(Duration::from_millis(delay)).await;
            Ok(())
        }

        async fn list_series(&self) -> Result<Vec<SeriesDescriptor>, PersistError> {
            Ok(vec![])
        }

        async fn history(
            &self,
            _key: &SeriesKey,
            _query: HistoryQuery,
        ) -> Result<Vec<SeriesPoint>, PersistError> {
            Ok(vec![])
        }
    }

    async fn numbering_runtime(
        sample_interval_ms: u32,
        delays_ms: &'static [u64],
    ) -> Arc<ResourceRuntime> {
        let ctx = PillarBuildContext::in_memory(PrivilegeMode::Degraded);
        let sink = SlowSink {
            delays_ms,
            ticks: AtomicUsize::new(0),
        };
        let runtime =
            ResourceRuntime::new(&ctx, Arc::new(sink), Box::new(NumberingSampler(0)), "test");
        let settings = ResourceSettings {
            sample_interval_ms,
            ..ResourceSettings::default()
        };
        ctx.settings
            .save_typed(&runtime.settings_key(), &settings)
            .await
            .unwrap();
        runtime
    }

    async fn subscribe(
        runtime: &Arc<ResourceRuntime>,
        interval_ms: u32,
        include_processes: bool,
    ) -> mpsc::Receiver<Event> {
        let topic = Topic::Snapshot {
            interval_ms,
            include_processes,
        };
        RuntimeBackend(runtime.clone())
            .subscribe(topic, &BackendContext::in_process())
            .await
            .expect("subscribed")
    }

    /// The next snapshot's sample number and when it arrived.
    async fn next_snapshot(rx: &mut mpsc::Receiver<Event>) -> (i64, tokio::time::Instant) {
        let Some(Event::Snapshot(snapshot)) = rx.recv().await else {
            panic!("expected a snapshot");
        };
        (snapshot.ts_unix_ms, tokio::time::Instant::now())
    }

    /// Asserts that `count` pushes are `step` samples apart and arrive
    /// `interval_ms` apart, give or take `tolerance_ms`.
    async fn assert_steady(
        rx: &mut mpsc::Receiver<Event>,
        count: usize,
        step: i64,
        interval_ms: u64,
        tolerance_ms: u64,
    ) {
        let (mut number, mut at) = next_snapshot(rx).await;
        for push in 1..count {
            let (next_number, next_at) = next_snapshot(rx).await;
            assert_eq!(next_number - number, step, "samples at push {push}");
            let gap = (next_at - at).as_millis() as u64;
            assert!(
                gap.abs_diff(interval_ms) <= tolerance_ms,
                "push {push} came after {gap} ms"
            );
            (number, at) = (next_number, next_at);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn every_sample_reaches_a_subscriber_at_the_sample_interval() {
        let runtime = numbering_runtime(1_000, &[25]).await;
        let mut rx = subscribe(&runtime, 1_000, false).await;
        assert_steady(&mut rx, 200, 1, 1_000, 5).await;
        runtime.stop().await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_slower_subscriber_is_spaced_at_its_own_interval() {
        // Sampler and subscriber intervals, with uneven work that jitters each arrival.
        for (sample_ms, interval_ms) in [250, 500, 1_000]
            .into_iter()
            .flat_map(|sample| [1_000, 2_000, 5_000].map(|interval| (sample, interval)))
        {
            let runtime = numbering_runtime(sample_ms, &[5, 90, 25, 60]).await;
            let mut rx = subscribe(&runtime, interval_ms, false).await;
            let step = i64::from(interval_ms / sample_ms);
            assert_steady(&mut rx, 40, step, u64::from(interval_ms), 90).await;
            runtime.stop().await.unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_one_off_read_is_not_pushed_and_the_cached_snapshot_is_pushed_once() {
        let runtime = numbering_runtime(MAX_SAMPLE_INTERVAL_MS, &[0]).await;
        runtime.start().await.unwrap();
        wait_for_first_sample(&runtime).await;
        let mut equal = subscribe(&runtime, MAX_SAMPLE_INTERVAL_MS, false).await;
        let mut faster = subscribe(&runtime, 1_000, false).await;
        assert_eq!(next_snapshot(&mut equal).await.0, 1);
        assert_eq!(next_snapshot(&mut faster).await.0, 1);

        let settings = runtime.load_settings().await;
        let read = runtime.sample_once(settings, true).await.expect("sampled");
        assert_eq!(read.ts_unix_ms, 2);
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(equal.try_recv().is_err());
        assert!(faster.try_recv().is_err());

        assert_eq!(next_snapshot(&mut equal).await.0, 3);
        assert_eq!(next_snapshot(&mut faster).await.0, 3);
        runtime.stop().await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn closing_a_subscription_releases_its_demand_while_nothing_is_sampled() {
        let runtime = numbering_runtime(1_000, &[0]).await;
        let rx = subscribe(&runtime, 60_000, true).await;
        runtime.stop().await.unwrap();
        drop(rx);
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        assert_eq!(runtime.process_subscribers.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn missed_sample_deadlines_are_skipped_without_a_burst() {
        let start = tokio::time::Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let next = |now| next_deadline(start, Duration::from_millis(1_000), at(now));
        assert_eq!(next(25), at(1_000));
        assert_eq!(next(1_000), at(1_000));
        assert_eq!(next(1_100), at(2_000));
        assert_eq!(next(3_600_300), at(3_601_000));
    }

    #[test]
    fn a_stalled_subscriber_schedule_restarts_without_a_burst() {
        let start = tokio::time::Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let sample = Duration::from_millis(1_000);
        let mut pacer = Pacer::new(Duration::from_millis(2_000));
        assert!(pacer.admit(at(0), sample));
        assert!(!pacer.admit(at(1_000), sample));
        assert!(pacer.admit(at(2_000), sample));
        assert!(pacer.admit(at(60_000), sample));
        assert!(!pacer.admit(at(61_000), sample));
        assert!(pacer.admit(at(62_000), sample));
    }

    #[tokio::test]
    async fn memory_breakdown_reads_within_a_second_share_one_read() {
        let probes = Arc::new(AtomicU32::new(0));
        let runtime = probing_runtime(&probes, true);
        let reads = Arc::new(AtomicU32::new(0));
        *runtime.memory.lock() = MemoryBreakdownCache::new(Box::new(CountingMemory(reads.clone())));
        let backend = RuntimeBackend(runtime.clone());
        let ctx = BackendContext::in_process();
        let ask = || backend.handle(Command::Read(ReadCommand::MemoryBreakdown), &ctx);

        let first = ask().await.expect("breakdown");
        let second = ask().await.expect("breakdown");
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        let Response::MemoryBreakdown(breakdown) = first else {
            panic!("expected a memory breakdown, got {first:?}");
        };
        assert_eq!(breakdown.total, 1);
        assert_eq!(second, Response::MemoryBreakdown(breakdown));
    }

    #[test]
    fn an_expired_memory_breakdown_is_read_again() {
        let reads = Arc::new(AtomicU32::new(0));
        let mut cache = MemoryBreakdownCache::new(Box::new(CountingMemory(reads.clone())));
        assert_eq!(cache.read(Duration::from_secs(60)).total, 1);
        assert_eq!(cache.read(Duration::from_secs(60)).total, 1);
        assert_eq!(cache.read(Duration::ZERO).total, 2);
        assert_eq!(reads.load(Ordering::SeqCst), 2);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn the_platform_memory_breakdown_answers_the_command() {
        let probes = Arc::new(AtomicU32::new(0));
        let backend = RuntimeBackend(probing_runtime(&probes, true));
        let reply = backend
            .handle(
                Command::Read(ReadCommand::MemoryBreakdown),
                &BackendContext::in_process(),
            )
            .await
            .expect("breakdown");
        let Response::MemoryBreakdown(breakdown) = reply else {
            panic!("expected a memory breakdown, got {reply:?}");
        };
        assert!(breakdown.total > 0);
        assert!(breakdown.kernel_paged.is_some());
    }

    #[tokio::test]
    async fn cpu_sensor_probes_inside_the_window_share_one_probe() {
        let probes = Arc::new(AtomicU32::new(0));
        let runtime = probing_runtime(&probes, true);
        let window = Duration::from_secs(60);

        let first = runtime.probe_cpu_sensor(window).await.expect("probe");
        let second = runtime.probe_cpu_sensor(window).await.expect("probe");
        assert_eq!(probes.load(Ordering::SeqCst), 1);
        assert_eq!(first, second);

        // An empty window has always passed.
        let third = runtime
            .probe_cpu_sensor(Duration::ZERO)
            .await
            .expect("probe");
        assert_eq!(probes.load(Ordering::SeqCst), 2);
        assert_eq!(third.detail, "probe 2");
    }

    #[tokio::test]
    async fn a_forced_probe_drops_the_cached_snapshot_meta() {
        let probes = Arc::new(AtomicU32::new(0));
        let runtime = probing_runtime(&probes, true);
        let settings = runtime.load_settings().await;
        runtime.sample_once(settings, true).await.expect("sampled");
        assert!(runtime.latest_meta.lock().is_some());

        runtime
            .probe_cpu_sensor(Duration::ZERO)
            .await
            .expect("probe");
        assert!(runtime.latest_meta.lock().is_none());
    }

    #[tokio::test]
    async fn a_sampler_without_a_cpu_sensor_answers_unsupported() {
        let probes = Arc::new(AtomicU32::new(0));
        let backend = RuntimeBackend(probing_runtime(&probes, false));
        let err = backend
            .handle(
                Command::Read(ReadCommand::ProbeCpuSensor),
                &BackendContext::in_process(),
            )
            .await
            .expect_err("unsupported");
        assert_eq!(err.code, ErrorCode::Unimplemented);
        assert!(err.message.contains("Windows only"));
    }

    #[tokio::test]
    async fn the_default_sampler_has_no_cpu_sensor() {
        let calls = Arc::new(AtomicU32::new(0));
        let mut sampler = CountingSampler(calls);
        assert_eq!(sampler.probe_cpu_sensor(), None);
    }

    #[test]
    fn a_cached_snapshot_serves_reads_only_when_fresh_and_complete() {
        let interval = Duration::from_secs(60);
        let fresh = LatestMeta {
            sampled_at: Instant::now(),
            with_processes: true,
        };
        assert!(fresh.serves_read(interval));
        assert!(!LatestMeta {
            with_processes: false,
            ..fresh
        }
        .serves_read(interval));
        assert!(!fresh.serves_read(Duration::ZERO));
    }

    /// Reports one process whose counters advance on every reading.
    struct UsageSampler {
        readings: i64,
        supported: bool,
    }

    impl ResourceSampler for UsageSampler {
        fn capabilities(&self) -> ResourceCapabilities {
            ResourceCapabilities {
                process_io: ProcessIoScope::Disk,
                ..ResourceCapabilities::default()
            }
        }

        fn sample(
            &mut self,
            settings: &ResourceSettings,
            gather_processes: bool,
        ) -> Result<ResourceSnapshot, SourceError> {
            CountingSampler(Arc::new(AtomicU32::new(0))).sample(settings, gather_processes)
        }

        fn processes(
            &mut self,
            _sort: ProcessSort,
            _limit: u32,
        ) -> Result<Vec<ProcessStats>, SourceError> {
            Ok(vec![])
        }

        fn process_usage(&mut self) -> Result<Option<ProcessUsageTick>, SourceError> {
            if !self.supported {
                return Ok(None);
            }
            self.readings += 1;
            let app = Arc::new(AppKey::derive(
                "work",
                AppKind::App,
                Some("C:\\bin\\work.exe".into()),
                None,
                None,
            ));
            Ok(Some(ProcessUsageTick {
                ts_unix_ms: self.readings * 10_000,
                logical_cpus: 4,
                rows: vec![ProcessUsageRow {
                    pid: 1,
                    start_time_ticks: 1,
                    app,
                    cpu_time_ns: self.readings as u64 * 5_000_000_000,
                    memory_bytes: 100,
                    io_read_bytes: Some(0),
                    io_write_bytes: Some(0),
                    gpu_pct: None,
                    gpu_memory_bytes: None,
                }],
                memory_used_bytes: 1_000,
                io_scope: ProcessIoScope::Disk,
                gpu: None,
            }))
        }
    }

    #[derive(Default)]
    struct UsageSink {
        recorded: Mutex<Vec<UsageTickRows>>,
        failing: AtomicBool,
    }

    #[async_trait]
    impl MetricSink for UsageSink {
        async fn record(&self, _samples: Vec<MetricSample>) -> Result<(), PersistError> {
            Ok(())
        }

        async fn list_series(&self) -> Result<Vec<SeriesDescriptor>, PersistError> {
            Ok(vec![])
        }

        async fn history(
            &self,
            _key: &SeriesKey,
            _query: HistoryQuery,
        ) -> Result<Vec<SeriesPoint>, PersistError> {
            Ok(vec![])
        }

        async fn record_process_usage(&self, rows: UsageTickRows) -> Result<(), PersistError> {
            if self.failing.load(Ordering::SeqCst) {
                return Err(PersistError("disk full".into()));
            }
            self.recorded.lock().push(rows);
            Ok(())
        }

        async fn process_history(
            &self,
            query: ProcessHistoryQuery,
        ) -> Result<ProcessHistory, PersistError> {
            Ok(ProcessHistory {
                metric: query.metric,
                bucket_ms: 10_000,
                buckets: vec![query.range.start_unix_ms],
                apps: vec![],
                other: vec![None],
                total: vec![None],
                io_scope: ProcessIoScope::Unavailable,
                recording: false,
            })
        }
    }

    fn usage_runtime(supported: bool) -> (Arc<ResourceRuntime>, Arc<UsageSink>) {
        let ctx = PillarBuildContext::in_memory(PrivilegeMode::Privileged);
        let sink = Arc::new(UsageSink::default());
        let runtime = ResourceRuntime::new(
            &ctx,
            sink.clone(),
            Box::new(UsageSampler {
                readings: 0,
                supported,
            }),
            "resources.test",
        );
        (runtime, sink)
    }

    async fn set_recording(runtime: &Arc<ResourceRuntime>, on: bool) {
        let settings = ResourceSettings {
            process_history_enabled: on,
            ..ResourceSettings::default()
        };
        runtime
            .settings
            .save_typed(&runtime.settings_key(), &settings)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn usage_ticks_record_rows_after_the_first_reading() {
        let (runtime, sink) = usage_runtime(true);
        let mut aggregator = ProcessUsageAggregator::new();

        assert_eq!(
            runtime.record_usage_once(&mut aggregator).await,
            UsageStep::Warming
        );
        assert_eq!(
            runtime.record_usage_once(&mut aggregator).await,
            UsageStep::Recorded
        );
        let recorded = sink.recorded.lock();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].ts_unix_ms, 20_000);
        assert!(!recorded[0].rows.is_empty());
    }

    #[tokio::test]
    async fn usage_recording_off_records_nothing() {
        let (runtime, sink) = usage_runtime(true);
        set_recording(&runtime, false).await;
        let mut aggregator = ProcessUsageAggregator::new();

        for _ in 0..3 {
            assert_eq!(
                runtime.record_usage_once(&mut aggregator).await,
                UsageStep::Disabled
            );
        }
        assert!(sink.recorded.lock().is_empty());
    }

    #[tokio::test]
    async fn a_failing_usage_write_degrades_health_until_a_write_succeeds() {
        let (runtime, sink) = usage_runtime(true);
        let settings = runtime.load_settings().await;
        runtime.sample_once(settings, false).await.expect("sampled");
        assert_eq!(runtime.health(), CollectorHealth::Healthy);
        let mut aggregator = ProcessUsageAggregator::new();
        runtime.record_usage_once(&mut aggregator).await;

        sink.failing.store(true, Ordering::SeqCst);
        assert_eq!(
            runtime.record_usage_once(&mut aggregator).await,
            UsageStep::Failed
        );
        let CollectorHealth::Degraded { reason } = runtime.health() else {
            panic!("expected degraded, got {:?}", runtime.health());
        };
        assert!(
            reason.starts_with("per-app usage not persisted:"),
            "{reason}"
        );
        assert!(reason.contains("disk full"), "{reason}");

        // A later sampler tick must not paper over the failure.
        let settings = runtime.load_settings().await;
        runtime.sample_once(settings, false).await.expect("sampled");
        assert!(matches!(runtime.health(), CollectorHealth::Degraded { .. }));

        sink.failing.store(false, Ordering::SeqCst);
        assert_eq!(
            runtime.record_usage_once(&mut aggregator).await,
            UsageStep::Recorded
        );
        assert_eq!(runtime.health(), CollectorHealth::Healthy);
    }

    #[tokio::test]
    async fn a_sampler_without_usage_stops_the_cadence_and_keeps_health() {
        let (runtime, _sink) = usage_runtime(false);
        let settings = runtime.load_settings().await;
        runtime.sample_once(settings, false).await.expect("sampled");
        let mut aggregator = ProcessUsageAggregator::new();

        assert_eq!(
            runtime.record_usage_once(&mut aggregator).await,
            UsageStep::Unsupported
        );
        assert_eq!(runtime.health(), CollectorHealth::Healthy);
        tokio::time::timeout(Duration::from_secs(5), runtime.clone().run_usage_loop())
            .await
            .expect("the loop ends by itself");
    }

    #[tokio::test]
    async fn process_history_refuses_out_of_range_queries_and_labels_the_answer() {
        let (runtime, _sink) = usage_runtime(true);
        let backend = RuntimeBackend(runtime);
        let ctx = BackendContext::in_process();
        let query = |max_buckets, top, range| {
            Command::Read(ReadCommand::ProcessHistory(ProcessHistoryQuery {
                metric: UsageMetric::Cpu,
                range,
                max_buckets,
                top,
            }))
        };
        let valid = TimeRange::new(0, 60_000);
        for bad in [
            query(0, 10, valid),
            query(1_001, 10, valid),
            query(100, 0, valid),
            query(100, 21, valid),
            query(100, 10, TimeRange::new(60_000, 0)),
        ] {
            let err = backend.handle(bad, &ctx).await.expect_err("refused");
            assert_eq!(err.code, ErrorCode::BadRequest);
        }

        let response = backend.handle(query(100, 10, valid), &ctx).await.unwrap();
        let Response::ProcessHistory(history) = response else {
            panic!("wrong response");
        };
        assert!(history.recording, "recording defaults to on");
        assert_eq!(history.io_scope, ProcessIoScope::Disk);
        assert_eq!(history.buckets, vec![0]);
    }
}
