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

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use parking_lot::{Mutex, RwLock};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use uplink_core::collector::{Collector, CollectorError, CollectorHealth, PrivilegeMode};
use uplink_proto::alerts::AlertInput;
use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::query::UnixMs;
use uplink_proto::resources::{
    Command, ConfigureCommand, Event, ReadCommand, ResourceSettings, ResourceSnapshot, Response,
    SeriesHistory, Topic, MAX_PROCESS_LIMIT, MIN_SAMPLE_INTERVAL_MS, PILLAR,
};

use super::common::{metric_samples, MetricSink, ResourceSampler};
use crate::service::{
    settings_key, AlertSink, BackendContext, BuildError, PillarBackend, PillarBuildContext,
    PillarParts, SettingsStore,
};

fn now_unix_ms() -> UnixMs {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as UnixMs)
        .unwrap_or(0)
}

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
    latest: watch::Sender<Option<Arc<ResourceSnapshot>>>,
    /// When `latest` was sampled and whether it carries `top_processes`.
    latest_meta: Mutex<Option<LatestMeta>>,
    health: RwLock<CollectorHealth>,
    running: AtomicBool,
    task: Mutex<Option<JoinHandle<()>>>,
    /// Count of active [`Topic::Snapshot`] subscriptions with
    /// `include_processes: true`. The background sampling loop gathers
    /// `top_processes` only while this is non-zero, so a subscriber that
    /// opts out (e.g. the widget feed) does not pay for process enumeration
    /// it discards - unless another subscriber still wants it, since the
    /// loop and its cached [`Self::latest`] snapshot are shared.
    process_subscribers: AtomicUsize,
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
            alerts: ctx.alerts.clone(),
            settings: ctx.settings.clone(),
            latest: watch::channel(None).0,
            latest_meta: Mutex::new(None),
            health: RwLock::new(CollectorHealth::Unavailable {
                reason: "not started".into(),
            }),
            running: AtomicBool::new(false),
            task: Mutex::new(None),
            process_subscribers: AtomicUsize::new(0),
        })
    }

    fn settings_key(&self) -> String {
        settings_key(PILLAR, "settings")
    }

    async fn load_settings(&self) -> ResourceSettings {
        let mut settings: ResourceSettings = self
            .settings
            .load_or_default(&self.settings_key())
            .await
            .unwrap_or_default();
        settings.sample_interval_ms = settings.sample_interval_ms.max(MIN_SAMPLE_INTERVAL_MS);
        settings
    }

    /// Whether the background sampling loop should gather `top_processes` on
    /// its next tick: at least one active subscription still wants it.
    fn wants_processes(&self) -> bool {
        self.process_subscribers.load(Ordering::Relaxed) > 0
    }

    /// Runs one blocking sample on the sampler's owning thread, records it,
    /// feeds the alert engine and updates health/latest.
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
        for sample in &samples {
            self.alerts.emit(AlertInput::Metric {
                series: sample.key.series_name(),
                value: sample.value,
                ts_unix_ms: sample.ts_unix_ms,
            });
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
        let _ = self.latest.send_replace(Some(snapshot.clone()));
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
                tracing::error!(collector = self.name, %reason, "resources collector unavailable")
            }
        }
        self.alerts.emit(AlertInput::CollectorHealth {
            collector: self.name.to_string(),
            health,
            ts_unix_ms: now_unix_ms(),
        });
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
        // the Windows sampler (item 4-9). `Starting` rather than
        // `Unavailable` because the collector *is* running and will produce
        // data; it just has no reading yet, and rather than `Degraded`
        // because that transient state is not itself a limitation to
        // recognise by matching a reason string (item 4-10). The first
        // completed tick replaces this with that tick's own outcome.
        self.set_health(CollectorHealth::Starting);
        *task = Some(tokio::spawn(async move {
            loop {
                let settings = runtime.load_settings().await;
                let gather_processes = runtime.wants_processes();
                let interval_ms = settings.sample_interval_ms as u64;
                runtime.sample_once(settings, gather_processes).await;
                tokio::time::sleep(std::time::Duration::from_millis(interval_ms)).await;
            }
        }));
    }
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
        // The mirror image of the startup lie, and the one that never
        // expired: without this the last tick's `Healthy` stood for the life
        // of the process, so a paused (`RunningAgent::pause`) or stopped
        // agent still reported a healthy collector that was sampling nothing.
        self.set_health(CollectorHealth::Unavailable {
            reason: "stopped".into(),
        });
        Ok(())
    }

    fn health(&self) -> CollectorHealth {
        self.health.read().clone()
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
            Command::Read(ReadCommand::Settings) => {
                Ok(Response::Settings(runtime.load_settings().await))
            }
            Command::Configure(ConfigureCommand::SetSettings(mut settings)) => {
                settings.sample_interval_ms =
                    settings.sample_interval_ms.max(MIN_SAMPLE_INTERVAL_MS);
                // Link speed overrides are refused, never clamped: a silently
                // altered speed would mislabel the utilisation it feeds.
                settings
                    .validate()
                    .map_err(|reason| RemoteError::new(ErrorCode::BadRequest, reason))?;
                runtime
                    .settings
                    .save_typed(&runtime.settings_key(), &settings)
                    .await?;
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

        // Immediate first push if a snapshot already exists, then one push
        // per `interval_ms` tick for as long as the receiver stays open.
        if let Some(snapshot) = latest_rx.borrow().clone() {
            let _ = tx.try_send(Event::Snapshot(Box::new((*snapshot).clone())));
        }
        tokio::spawn(async move {
            let _process_demand = process_demand;
            let mut ticker = tokio::time::interval(std::time::Duration::from_millis(interval_ms));
            loop {
                ticker.tick().await;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    use uplink_proto::query::{HistoryQuery, SeriesPoint};
    use uplink_proto::resources::{
        CpuStats, MemoryStats, ProcessSort, ProcessStats, ResourceCapabilities, SeriesDescriptor,
        SeriesKey, SystemStats,
    };

    use crate::error::{PersistError, SourceError};
    use crate::resources::common::MetricSample;

    struct CountingSampler(Arc<AtomicU32>);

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
        // The first read starts the background loop (whose own tick gathers no
        // processes) and samples once itself; the sample interval is far longer
        // than this test, so every later read must come from the cache.
        backend
            .handle(Command::Read(ReadCommand::Snapshot), &ctx)
            .await
            .expect("snapshot");
        tokio::time::sleep(Duration::from_millis(200)).await;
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
}
