//! Shared runtime wiring against a temp SQLite store and fake collectors,
//! driven over the real in-process IPC transport.
#![allow(clippy::unwrap_used)]

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use tempfile::TempDir;
use uplink_agent::alerts::secrets::FileSecretStore;
use uplink_agent::authz::{Authorizer, AuthzDecision};
use uplink_agent::host::AgentHost;
use uplink_agent::runtime::{PillarFactories, RunningRuntime, Runtime, RuntimeConfig};
use uplink_collectors::error::{PersistError, SourceError};
use uplink_collectors::reachability::common::{
    HopSeries, PingOptions, PingSeries, ProbeError, ProbeMode, ProbeModes, Prober, ResolvedTarget,
    TraceOptions,
};
use uplink_collectors::reachability::service::{
    EngineConfig, EngineDeps, ReachabilityBackend, ReachabilityCollector, ReachabilityEngine,
};
use uplink_collectors::resources::common::{
    AppKey, AppKind, MetricSample, MetricSink, ProcessUsageRow, ProcessUsageTick, ResourceSampler,
};
use uplink_collectors::resources::service::build_parts;
use uplink_collectors::service::{BuildError, PillarBuildContext, PillarParts};
use uplink_core::action::{Action, ActionOutcome};
use uplink_core::collector::{Collector, CollectorError, CollectorHealth, PrivilegeMode};
use uplink_core::tier::PermissionTier;
use uplink_proto::alerts::{
    self, AlertRecord, AlertState, ChannelConfig, ChannelKind, Comparison, Rule, RuleKind, Severity,
};
use uplink_proto::client::{ClientError, Connection, ConnectionConfig};
use uplink_proto::error::ErrorCode;
use uplink_proto::pillar::{PillarCommand, PillarTopic};
use uplink_proto::query::{EventQuery, HistoryQuery, SeriesPoint, TimeRange};
use uplink_proto::resources::{
    CpuStats, MemoryStats, ProcessSort, ProcessStats, ResourceCapabilities, ResourceSettings,
    ResourceSnapshot, SeriesDescriptor, SeriesKey, SystemStats,
};
use uplink_proto::transport::{
    Endpoint, PeerCredentials, PlatformTransport, ServerTrust, Transport, TransportOptions,
};
use uplink_proto::{agent, installs, network, reachability, resources};
use uplink_store::StoreConfig;

const TIMEOUT: Duration = Duration::from_secs(20);
const CPU_SERIES: &str = "resources.cpu.total_pct";
/// Every series [`HotCpuSampler`]'s snapshot flattens to, in `series_name`
/// order. Memory and swap are plain `u64`s that `metric_samples` always
/// emits, so a broken persistence path cannot hide behind an optional
/// metric legitimately being absent.
const EXPECTED_SERIES: [&str; 3] = [
    "resources.cpu.total_pct",
    "resources.memory.used_bytes",
    "resources.swap.used_bytes",
];
/// Reason [`FailingSampler`] fails with; asserted on in collector health.
const SAMPLER_FAILURE: &str = "pdh query handle is closed";
/// Reason [`FailingSink`] fails with; asserted on in collector health.
const SINK_FAILURE: &str = "store writer is closed";

struct ConfigureTier;

#[async_trait]
impl Authorizer for ConfigureTier {
    async fn admit(&self, _peer: &PeerCredentials) -> AuthzDecision {
        AuthzDecision::Allow
    }

    async fn authorize(&self, _peer: &PeerCredentials, required: PermissionTier) -> AuthzDecision {
        if PermissionTier::Configure.satisfies(required) {
            AuthzDecision::Allow
        } else {
            AuthzDecision::deny("configure tier only")
        }
    }
}

struct HotCpuSampler;

impl ResourceSampler for HotCpuSampler {
    fn capabilities(&self) -> ResourceCapabilities {
        ResourceCapabilities::default()
    }

    fn sample(
        &mut self,
        _settings: &ResourceSettings,
        _gather_processes: bool,
    ) -> Result<ResourceSnapshot, SourceError> {
        Ok(ResourceSnapshot {
            ts_unix_ms: (uplink_core::time::now().unix_timestamp_nanos() / 1_000_000) as i64,
            cpu: CpuStats {
                total_pct: 95.0,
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

/// Fails on every tick, the way a sampler whose OS facility has gone away
/// does. Only the sampling path is broken - the pillar still builds and
/// registers, which is exactly what made this failure mode invisible.
struct FailingSampler;

impl ResourceSampler for FailingSampler {
    fn capabilities(&self) -> ResourceCapabilities {
        ResourceCapabilities::default()
    }

    fn sample(
        &mut self,
        _settings: &ResourceSettings,
        _gather_processes: bool,
    ) -> Result<ResourceSnapshot, SourceError> {
        Err(SourceError::Unavailable(SAMPLER_FAILURE.into()))
    }

    fn processes(
        &mut self,
        _sort: ProcessSort,
        _limit: u32,
    ) -> Result<Vec<ProcessStats>, SourceError> {
        Ok(vec![])
    }
}

/// Samples fine, but refuses every write - like a store whose writer task
/// has gone away. Reads still answer, so only persistence is broken.
struct FailingSink;

#[async_trait]
impl MetricSink for FailingSink {
    async fn record(&self, _samples: Vec<MetricSample>) -> Result<(), PersistError> {
        Err(PersistError(SINK_FAILURE.into()))
    }

    async fn list_series(&self) -> Result<Vec<SeriesDescriptor>, PersistError> {
        Ok(Vec::new())
    }

    async fn history(
        &self,
        _key: &SeriesKey,
        _query: HistoryQuery,
    ) -> Result<Vec<SeriesPoint>, PersistError> {
        Ok(Vec::new())
    }
}

struct FakeCollector(&'static str);

#[async_trait]
impl Collector for FakeCollector {
    fn name(&self) -> &str {
        self.0
    }

    fn privilege_mode(&self) -> PrivilegeMode {
        PrivilegeMode::Degraded
    }

    async fn start(&self) -> Result<(), CollectorError> {
        Ok(())
    }

    async fn stop(&self) -> Result<(), CollectorError> {
        Ok(())
    }

    fn health(&self) -> CollectorHealth {
        CollectorHealth::Healthy
    }
}

fn fake_parts<C: PillarCommand, T: PillarTopic>(
    name: &'static str,
) -> Result<PillarParts<C, T>, BuildError> {
    Ok(PillarParts::unimplemented().with_collector(Arc::new(FakeCollector(name))))
}

fn factories() -> PillarFactories {
    PillarFactories {
        resources: Box::new(|ctx: &PillarBuildContext, metrics| {
            build_parts(ctx, metrics, Box::new(HotCpuSampler), "resources.fake")
        }),
        installs: Box::new(|_: &PillarBuildContext, _| fake_parts("installs.fake")),
        network: Box::new(|_: &PillarBuildContext, _| fake_parts("network.fake")),
        reachability: Box::new(|_: &PillarBuildContext, _| fake_parts("reachability.fake")),
    }
}

/// [`factories`] with a resources sampler that fails on every tick.
fn failing_factories() -> PillarFactories {
    PillarFactories {
        resources: Box::new(|ctx: &PillarBuildContext, metrics| {
            build_parts(ctx, metrics, Box::new(FailingSampler), "resources.fake")
        }),
        ..factories()
    }
}

/// [`factories`] with a healthy sampler whose samples never reach the store.
/// The runtime's real store-backed sink is deliberately dropped.
fn failing_sink_factories() -> PillarFactories {
    PillarFactories {
        resources: Box::new(|ctx: &PillarBuildContext, _metrics| {
            build_parts(
                ctx,
                Arc::new(FailingSink),
                Box::new(HotCpuSampler),
                "resources.fake",
            )
        }),
        ..factories()
    }
}

/// Every ping is lost, so each run takes the target down.
struct LostProber;

#[async_trait]
impl Prober for LostProber {
    fn mode(&self) -> ProbeMode {
        ProbeMode::Degraded
    }

    fn probe_modes(&self) -> ProbeModes {
        ProbeModes::ICMP_ONLY
    }

    async fn ping(
        &self,
        _target: &ResolvedTarget,
        _options: &PingOptions,
    ) -> Result<PingSeries, ProbeError> {
        Ok(PingSeries {
            rtts_ms: vec![None; 3],
        })
    }

    async fn trace(
        &self,
        _target: &ResolvedTarget,
        _options: &TraceOptions,
    ) -> Result<Vec<HopSeries>, ProbeError> {
        Ok(vec![])
    }
}

/// Seeds the probe target through the same settings store the agent persists
/// targets to, which is what the engine loads at collector start.
///
/// Deliberately *not* `UpsertTarget`/`RunNow` over IPC: those are sending
/// commands, so the consent gate (finding F4) refuses them from an unelevated
/// Windows caller, and `cargo test` is unelevated - the outcome would depend
/// on how the test was launched. Seeding keeps this test about what it exists
/// for (engine events reach the store and survive a runtime restart) while
/// the consent rule is asserted where it is platform-deterministic:
/// `uplink_agent::authz` unit tests and the collectors' backend tests.
fn seed_lost_target(ctx: &PillarBuildContext) {
    let mut target = reachability::Target::new("lost", "192.0.2.10");
    target.thresholds.consecutive_failures = 1;
    // Inside `ProbeLimits::DEFAULT`, and fast enough for the scheduler to run
    // it several times within `TIMEOUT`.
    target.ping_interval_secs = 5;
    target.trace_interval_secs = 5;
    let settings = Arc::clone(&ctx.settings);
    tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async move {
            settings
                .save_typed(&ReachabilityEngine::targets_key(), &vec![target])
                .await
                .expect("the target is seeded");
        });
    });
}

/// [`factories`] with a real reachability engine over [`LostProber`].
fn lost_reachability_factories() -> PillarFactories {
    PillarFactories {
        reachability: Box::new(|ctx: &PillarBuildContext, store| {
            seed_lost_target(ctx);
            let engine = ReachabilityEngine::new(
                EngineDeps {
                    prober: Arc::new(LostProber),
                    store,
                    enricher: Arc::clone(&ctx.enricher),
                    alerts: ctx.alerts.clone(),
                    settings: Arc::clone(&ctx.settings),
                    proxy: uplink_core::net_guard::ProxyRouter::default(),
                },
                EngineConfig::default(),
            );
            let collector = Arc::new(ReachabilityCollector::new(
                Arc::clone(&engine),
                ctx.privilege_mode,
            ));
            Ok(PillarParts::new(ReachabilityBackend::new(engine)).with_collector(collector))
        }),
        ..factories()
    }
}

fn transport() -> PlatformTransport {
    PlatformTransport::new(TransportOptions {
        server_trust: ServerTrust::PrivilegedOrCurrentUser,
        unix_socket_group: None,
    })
}

fn remote_code<R>(result: Result<R, ClientError>) -> Option<ErrorCode> {
    result
        .err()
        .map(|err| err.remote().expect("remote rejection").code)
}

struct TestAgent {
    running: RunningRuntime,
    conn: Connection,
    endpoint: Endpoint,
    _dir: TempDir,
}

impl TestAgent {
    async fn start(tag: &str) -> Self {
        Self::start_in(tag, tempfile::tempdir().unwrap(), factories()).await
    }

    /// Starts on `dir`'s store, which may hold a previous run's data.
    async fn start_in(tag: &str, dir: TempDir, factories: PillarFactories) -> Self {
        let runtime = Self::open(dir.path(), TIMEOUT).await.unwrap();
        let endpoint = Endpoint::unique(tag);
        let builder = AgentHost::builder().authorizer(Arc::new(ConfigureTier));
        let running = runtime
            .start(builder, factories, &transport(), &endpoint)
            .await
            .unwrap();
        let stream = transport().connect(&endpoint).await.unwrap();
        let conn = Connection::establish(stream, &ConnectionConfig::default())
            .await
            .unwrap();
        Self {
            running,
            conn,
            endpoint,
            _dir: dir,
        }
    }

    async fn open(dir: &Path, data_lock_wait: Duration) -> anyhow::Result<Runtime> {
        let mut store = StoreConfig::at_path(dir.join("store.db"));
        store.writer_batch.flush_interval = Duration::from_millis(20);
        let mut config =
            RuntimeConfig::at_store(PrivilegeMode::Degraded, store).without_update_checks();
        config.data_lock_wait = data_lock_wait;
        let secrets = Arc::new(FileSecretStore::new(dir.join("secrets.json")));
        Runtime::open(config, secrets).await
    }

    /// Shuts down cleanly and hands back the store directory.
    async fn stop(self) -> TempDir {
        drop(self.conn);
        tokio::time::timeout(TIMEOUT, self.running.shutdown())
            .await
            .expect("shutdown completes")
            .expect("shutdown is clean");
        self._dir
    }

    async fn reachability_events(&self) -> Vec<reachability::ReachabilityEventRecord> {
        let query = EventQuery::new(TimeRange::new(0, i64::MAX), 10);
        let reachability::Response::Events(records) = self
            .conn
            .request(&reachability::Command::Read(
                reachability::ReadCommand::Events {
                    target_id: Some("lost".into()),
                    query,
                },
            ))
            .await
            .unwrap()
        else {
            panic!("expected reachability events");
        };
        records
    }

    async fn configure(&self, command: alerts::ConfigureCommand) {
        let response = self
            .conn
            .request(&alerts::Command::Configure(command))
            .await
            .unwrap();
        assert_eq!(response, alerts::Response::Ack);
    }

    /// Configures a desktop channel and a CPU rule, then waits for the fake
    /// sampler's reading to fire it through the fan-in.
    async fn fire_cpu_alert(&self) -> AlertRecord {
        let mut lifecycle = self
            .conn
            .subscribe(&alerts::Topic::Lifecycle)
            .await
            .unwrap();
        let _toasts = self.conn.subscribe(&alerts::Topic::Toasts).await.unwrap();
        self.configure(alerts::ConfigureCommand::UpsertChannel(ChannelConfig {
            id: "desktop".into(),
            name: "Desktop".into(),
            enabled: true,
            kind: ChannelKind::DesktopToast,
        }))
        .await;
        self.configure(alerts::ConfigureCommand::UpsertRule(Rule {
            id: "cpu-hot".into(),
            name: "CPU hot".into(),
            enabled: true,
            severity: Severity::Warning,
            kind: RuleKind::MetricThreshold {
                series: CPU_SERIES.into(),
                comparison: Comparison::Above,
                threshold: 50.0,
                hysteresis: 5.0,
                for_ms: 0,
            },
            channels: vec!["desktop".into()],
            cooldown_secs: 0,
        }))
        .await;
        let event = tokio::time::timeout(TIMEOUT, lifecycle.next())
            .await
            .expect("alert fires within timeout")
            .expect("lifecycle stream open")
            .expect("event decodes");
        match event {
            alerts::Event::Fired(record) => record,
            other => panic!("unexpected lifecycle event {other:?}"),
        }
    }

    fn samples_for(&self, series: &str) -> i64 {
        let db = &self.running.store().config().db_path;
        let conn = rusqlite::Connection::open(db).unwrap();
        conn.query_row(
            "SELECT COUNT(*) FROM samples_raw s JOIN series_metadata m ON m.id = s.series_id
             WHERE m.series_name = ?1",
            [series],
            |row| row.get(0),
        )
        .unwrap()
    }

    /// Series with at least one row in `samples_raw`. Deliberately not a
    /// `series_metadata` listing: `StoreMetricSink::ensure_series` writes
    /// those rows *before* any sample, so metadata alone proves nothing
    /// about whether history is actually being recorded.
    fn persisted_series(&self) -> Vec<String> {
        let db = &self.running.store().config().db_path;
        let conn = rusqlite::Connection::open(db).unwrap();
        let mut statement = conn
            .prepare(
                "SELECT DISTINCT m.series_name FROM samples_raw s
                 JOIN series_metadata m ON m.id = s.series_id ORDER BY m.series_name",
            )
            .unwrap();
        let names = statement
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<Vec<String>, _>>()
            .unwrap();
        names
    }

    /// One collector's health exactly as the UI sees it: over IPC, through
    /// the `agent` pillar's status.
    async fn collector_health(&self, name: &str) -> CollectorHealth {
        let agent::Response::Status(status) = self
            .conn
            .request(&agent::Command::Read(agent::ReadCommand::Status))
            .await
            .unwrap()
        else {
            panic!("expected agent status");
        };
        status
            .collectors
            .into_iter()
            .find(|collector| collector.name == name)
            .unwrap_or_else(|| panic!("collector '{name}' is registered"))
            .health
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runtime_registers_every_pillar_persists_samples_fires_alerts_and_stops() {
    let agent = TestAgent::start("runtime-wiring").await;
    let conn = &agent.conn;

    // Removing any pillar registration turns its code into UnknownPillar.
    let codes = [
        (
            resources::PILLAR,
            remote_code(
                conn.request(&resources::Command::Read(resources::ReadCommand::Settings))
                    .await,
            ),
        ),
        (
            alerts::PILLAR,
            remote_code(
                conn.request(&alerts::Command::Read(alerts::ReadCommand::Rules))
                    .await,
            ),
        ),
        (
            installs::PILLAR,
            remote_code(
                conn.request(&installs::Command::Read(installs::ReadCommand::Settings))
                    .await,
            ),
        ),
        (
            network::PILLAR,
            remote_code(
                conn.request(&network::Command::Read(network::ReadCommand::Live))
                    .await,
            ),
        ),
        (
            reachability::PILLAR,
            remote_code(
                conn.request(&reachability::Command::Read(
                    reachability::ReadCommand::Targets,
                ))
                .await,
            ),
        ),
    ];
    assert_eq!(
        codes,
        [
            (resources::PILLAR, None),
            (alerts::PILLAR, None),
            (installs::PILLAR, Some(ErrorCode::Unimplemented)),
            (network::PILLAR, Some(ErrorCode::Unimplemented)),
            (reachability::PILLAR, Some(ErrorCode::Unimplemented)),
        ]
    );

    let agent::Response::Status(status) = conn
        .request(&agent::Command::Read(agent::ReadCommand::Status))
        .await
        .unwrap()
    else {
        panic!("expected agent status");
    };
    let mut collectors: Vec<_> = status.collectors.iter().map(|c| c.name.as_str()).collect();
    collectors.sort_unstable();
    assert_eq!(
        collectors,
        [
            "alerts.fan_in",
            "host_changes",
            "installs.fake",
            "network.fake",
            "reachability.fake",
            "resources.fake",
            "updates.https"
        ]
    );

    let record = agent.fire_cpu_alert().await;
    assert_eq!(record.rule_id, "cpu-hot");
    assert_eq!(record.state, AlertState::Firing);
    assert!(record.context.summary.contains("CPU hot"), "{record:?}");

    // Two samples, not one row: a sink that wrote a single sample and then
    // stopped - or one that only ever created `series_metadata` rows - must
    // fail here instead of passing on one lucky write.
    tokio::time::timeout(TIMEOUT, async {
        while agent.samples_for(CPU_SERIES) < 2 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("resource samples keep reaching samples_raw across sampling cycles");
    assert_eq!(
        agent.persisted_series(),
        EXPECTED_SERIES,
        "every series the sampler emits must reach samples_raw"
    );
    assert_eq!(
        agent.collector_health("resources.fake").await,
        CollectorHealth::Healthy,
        "a sampler whose samples persist reports healthy"
    );

    let TestAgent {
        running,
        conn,
        endpoint,
        _dir,
    } = agent;
    drop(conn);
    tokio::time::timeout(TIMEOUT, running.shutdown())
        .await
        .expect("shutdown completes")
        .expect("shutdown is clean");
    assert!(
        transport().connect(&endpoint).await.is_err(),
        "endpoint is closed after shutdown"
    );
}

/// The defect this guards: a sampler failing on every tick set `Degraded`
/// and returned without logging anything, so the pillar stayed registered
/// and looked fine while `samples_raw` was empty forever. The reason must
/// travel all the way to the IPC status the UI reads, and a collector that
/// cannot sample must never look healthy.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failing_sampler_is_degraded_in_collector_health_and_persists_nothing() {
    let agent = TestAgent::start_in(
        "runtime-degraded",
        tempfile::tempdir().unwrap(),
        failing_factories(),
    )
    .await;

    let reason = tokio::time::timeout(TIMEOUT, async {
        loop {
            // A collector that has started but not yet finished a tick is
            // legitimately `CollectorHealth::Starting` (it has a
            // real variant) - a distinct variant, not a
            // `Degraded` reason to filter out, so this loop simply never
            // matches it and keeps waiting for the tick's *own* outcome.
            if let CollectorHealth::Degraded { reason } =
                agent.collector_health("resources.fake").await
            {
                break reason;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("a failing sampler is reported Degraded in the agent's collector health");

    assert!(
        reason.contains(SAMPLER_FAILURE),
        "the degraded reason must name the underlying failure: {reason}"
    );
    assert_eq!(
        agent.samples_for(CPU_SERIES),
        0,
        "a sampler that never produces a snapshot has nothing to persist"
    );
    agent.stop().await;
}

/// Samples that are read but never stored leave every history view empty -
/// to a user, indistinguishable from a collector that never ran. This is the
/// silent path: before the fix a failed
/// write produced one warning per tick and the collector still reported
/// `Healthy`, so nothing surfaced it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sampler_whose_samples_never_persist_is_degraded_not_healthy() {
    let agent = TestAgent::start_in(
        "runtime-sink-fails",
        tempfile::tempdir().unwrap(),
        failing_sink_factories(),
    )
    .await;

    let reason = tokio::time::timeout(TIMEOUT, async {
        loop {
            // As above: `Starting` is a distinct variant, not a `Degraded`
            // reason to filter out, so it cannot be mistaken for the
            // persistence failure this test is about.
            if let CollectorHealth::Degraded { reason } =
                agent.collector_health("resources.fake").await
            {
                break reason;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("a sink that refuses every write must degrade the collector");

    assert!(
        reason.contains(SINK_FAILURE),
        "the degraded reason must name the persistence failure: {reason}"
    );
    assert_eq!(
        agent.samples_for(CPU_SERIES),
        0,
        "nothing reached the store, so no sample may be readable from it"
    );
    agent.stop().await;
}

/// Reports one busy process whose counters advance by five CPU seconds each
/// reading, so the second 10 s reading yields a rate.
struct BusyAppSampler {
    readings: i64,
}

impl ResourceSampler for BusyAppSampler {
    fn capabilities(&self) -> ResourceCapabilities {
        HotCpuSampler.capabilities()
    }

    fn sample(
        &mut self,
        settings: &ResourceSettings,
        gather_processes: bool,
    ) -> Result<ResourceSnapshot, SourceError> {
        HotCpuSampler.sample(settings, gather_processes)
    }

    fn processes(
        &mut self,
        _sort: ProcessSort,
        _limit: u32,
    ) -> Result<Vec<ProcessStats>, SourceError> {
        Ok(vec![])
    }

    fn process_usage(&mut self) -> Result<Option<ProcessUsageTick>, SourceError> {
        self.readings += 1;
        let now = (uplink_core::time::now().unix_timestamp_nanos() / 1_000_000) as i64;
        let app = Arc::new(AppKey::derive(
            "busy",
            AppKind::App,
            Some("/opt/busy/busy".into()),
            None,
            None,
        ));
        Ok(Some(ProcessUsageTick {
            ts_unix_ms: now,
            logical_cpus: 1,
            rows: vec![ProcessUsageRow {
                pid: 7,
                start_time_ticks: 1,
                app,
                cpu_time_ns: self.readings as u64 * 5_000_000_000,
                memory_bytes: 4096,
                io_read_bytes: None,
                io_write_bytes: None,
                gpu_pct: None,
                gpu_memory_bytes: None,
            }],
            memory_used_bytes: 8192,
            io_scope: resources::ProcessIoScope::Unavailable,
            gpu: None,
        }))
    }
}

/// Per-app rows written by the runtime are answered over IPC from the 10 s
/// table and, once the minute is rolled up, from the minute table.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recorded_app_usage_is_queryable_over_ipc_and_survives_a_minute_rollup() {
    let dir = tempfile::tempdir().unwrap();
    let agent = TestAgent::start_in(
        "runtime-process-usage",
        dir,
        PillarFactories {
            resources: Box::new(|ctx: &PillarBuildContext, metrics| {
                build_parts(
                    ctx,
                    metrics,
                    Box::new(BusyAppSampler { readings: 0 }),
                    "resources.fake",
                )
            }),
            ..factories()
        },
    )
    .await;

    let now_ms = (uplink_core::time::now().unix_timestamp_nanos() / 1_000_000) as i64;
    let query = |range: TimeRange| {
        resources::Command::Read(resources::ReadCommand::ProcessHistory(
            resources::ProcessHistoryQuery {
                metric: resources::UsageMetric::Cpu,
                range,
                max_buckets: 100,
                top: 10,
            },
        ))
    };
    let hour = TimeRange::new(now_ms - 1_800_000, now_ms + 1_800_000);
    let history = tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            let resources::Response::ProcessHistory(history) =
                agent.conn.request(&query(hour)).await.unwrap()
            else {
                panic!("expected process history");
            };
            if !history.apps.is_empty() {
                break history;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .expect("the runtime records app usage within two readings");
    assert!(history.recording);
    assert_eq!(history.apps[0].label, "busy");
    assert!(history.apps[0].peak > 0.0);

    let usage = agent.running.store().process_usage();
    for offset in [0, 60] {
        usage
            .compute_minute_bucket(uplink_core::time::now() - time::Duration::seconds(offset))
            .await
            .unwrap();
    }
    let days = TimeRange::new(now_ms - 3 * 86_400_000, now_ms + 3_600_000);
    let resources::Response::ProcessHistory(rolled) =
        agent.conn.request(&query(days)).await.unwrap()
    else {
        panic!("expected process history");
    };
    assert_eq!(
        rolled.bucket_ms % 60_000,
        0,
        "answered from the minute table"
    );
    assert_eq!(rolled.apps[0].label, "busy");

    let too_many = resources::Command::Read(resources::ReadCommand::ProcessHistory(
        resources::ProcessHistoryQuery {
            metric: resources::UsageMetric::Cpu,
            range: hour,
            max_buckets: 1_001,
            top: 10,
        },
    ));
    assert_eq!(
        remote_code(agent.conn.request(&too_many).await),
        Some(ErrorCode::BadRequest)
    );
    agent.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_agent_is_refused_until_the_started_one_has_stopped() {
    let agent = TestAgent::start("data-lock").await;
    let folder = agent._dir.path().to_path_buf();

    let refused = TestAgent::open(&folder, Duration::ZERO).await;
    let message = format!("{:#}", refused.err().expect("the folder is in use"));
    assert!(
        message.contains(&folder.display().to_string()) && message.contains("--data-dir"),
        "{message}"
    );

    let dir = agent.stop().await;
    let reopened = TestAgent::open(dir.path(), Duration::ZERO).await;
    reopened.expect("a stopped agent has let go of its folder");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reachability_event_history_survives_a_runtime_restart() {
    let agent = TestAgent::start_in(
        "runtime-events",
        tempfile::tempdir().unwrap(),
        lost_reachability_factories(),
    )
    .await;
    // The seeded target is scheduled by the collector, so the outage is
    // produced by the real engine loop rather than by an IPC command whose
    // consent outcome depends on the caller's token.
    tokio::time::timeout(TIMEOUT, async {
        while agent.reachability_events().await.is_empty() {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .expect("the outage is recorded");

    let dir = agent.stop().await;
    let restarted =
        TestAgent::start_in("runtime-events-restart", dir, lost_reachability_factories()).await;
    let records = restarted.reachability_events().await;
    let down = records
        .iter()
        .find(|record| record.event.kind() == reachability::ReachabilityEventKind::EndpointDown)
        .expect("EndpointDown is read back after the restart");
    assert!(!down.summary.is_empty());
    restarted.stop().await;
}

/// The runtime must register the reachability pillar *wrapped* in
/// `IncidentReportBackend`. Unwrapped, the engine answers the
/// report command with `Unimplemented` - it renders no documents itself - so
/// this asserts the decorator is actually in the dispatcher's path, which no
/// unit test over the decorator alone can prove.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recorded_incident_is_served_as_a_rendered_report() {
    let agent = TestAgent::start_in(
        "runtime-report",
        tempfile::tempdir().unwrap(),
        lost_reachability_factories(),
    )
    .await;
    tokio::time::timeout(TIMEOUT, async {
        while agent.reachability_events().await.is_empty() {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .expect("the outage is recorded");

    let records = agent.reachability_events().await;
    let down = records
        .iter()
        .find(|record| record.event.kind() == reachability::ReachabilityEventKind::EndpointDown)
        .expect("an EndpointDown is recorded");

    let reachability::Response::IncidentReport(doc) = agent
        .conn
        .request(&reachability::Command::Read(
            reachability::ReadCommand::IncidentReport {
                target_id: "lost".into(),
                kind: reachability::ReachabilityEventKind::EndpointDown,
                ts_unix_ms: down.event.ts_unix_ms(),
                format: reachability::ReportFormat::Pdf,
                theme: None,
            },
        ))
        .await
        .expect("the wrapped backend renders the incident")
    else {
        panic!("expected a rendered report");
    };
    assert!(doc.bytes.starts_with(b"%PDF"), "not a pdf");
    assert_eq!(doc.media_type, "application/pdf");
    assert!(doc.file_name.ends_with(".pdf"), "{}", doc.file_name);
    agent.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fired_alert_is_audited_with_rule_id_and_outcome() {
    let agent = TestAgent::start("runtime-audit").await;
    agent.fire_cpu_alert().await;
    // Notifications are delivered and audited after the lifecycle event.
    let entry = tokio::time::timeout(TIMEOUT, async {
        loop {
            let query = EventQuery::new(TimeRange::new(0, i64::MAX), 10);
            let alerts::Response::ActionsLog(entries) = agent
                .conn
                .request(&alerts::Command::Read(alerts::ReadCommand::ActionsLog {
                    query,
                }))
                .await
                .unwrap()
            else {
                panic!("expected actions log");
            };
            if let Some(entry) = entries
                .into_iter()
                .find(|entry| entry.rule_id.as_deref() == Some("cpu-hot"))
            {
                break entry;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("dispatched notification is audited");
    assert_eq!(
        entry.action,
        Action::Notify {
            channel_id: "desktop".into()
        }
    );
    assert_eq!(entry.outcome, ActionOutcome::Succeeded);
    agent.running.shutdown().await.unwrap();
}

/// An event emitted through the runtime's sink is stored, listed and counted
/// as unread for the calling user, so the sink, hub, pillar registration and
/// store are all connected.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn events_pillar_answers_list_and_unread_count_for_sunk_events() {
    use uplink_agent::events::EventDraft;
    use uplink_proto::events::{self as ev, EventKind};

    let agent = TestAgent::start("runtime-events").await;
    let count = |conn: &Connection| {
        let conn = conn.clone();
        async move {
            match conn
                .request(&ev::Command::Read(ev::ReadCommand::UnreadCount))
                .await
                .unwrap()
            {
                ev::Response::UnreadCount(count) => count,
                other => panic!("expected an unread count, got {other:?}"),
            }
        }
    };
    assert_eq!(count(&agent.conn).await, 0);

    // A current timestamp: the retention pass the runtime starts with prunes
    // events past the 90-day window, so an old one can vanish before it is
    // counted.
    assert!(agent.running.event_sink().emit(EventDraft::new(
        EventKind::InstallAdded,
        uplink_core::time::now_unix_ms(),
        "Installed",
        "an app was installed",
    )));
    tokio::time::timeout(TIMEOUT, async {
        while count(&agent.conn).await == 0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the sunk event becomes unread");

    let query = ev::EventListQuery::new(TimeRange::new(0, i64::MAX), 10);
    let ev::Response::Events(mut events) = agent
        .conn
        .request(&ev::Command::Read(ev::ReadCommand::List(query)))
        .await
        .unwrap()
    else {
        panic!("expected events");
    };
    events.retain(|event| event.kind != EventKind::AgentServiceChanged);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].title, "Installed");
    assert!(!events[0].read);
}

/// The GeoIP commands are wired into the running agent: a read answers with
/// the view instead of `Unimplemented`. Update checks are off, so nothing is
/// downloaded.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_pillar_answers_the_geoip_read_on_a_started_runtime() {
    let agent = TestAgent::start("runtime-geoip").await;
    let response = agent
        .conn
        .request(&agent::Command::Read(agent::ReadCommand::Geoip))
        .await
        .unwrap();
    assert!(
        matches!(response, agent::Response::Geoip(_)),
        "expected a GeoIP view, got {response:?}"
    );
}

/// Compaction is wired into the running agent: the fresh store reclaims free
/// space by itself, so the automatic compaction at start had nothing to do.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_pillar_answers_the_compaction_read_on_a_started_runtime() {
    let agent = TestAgent::start("runtime-compaction").await;
    let response = agent
        .conn
        .request(&agent::Command::Read(agent::ReadCommand::Compaction))
        .await
        .unwrap();
    let agent::Response::Compaction(view) = response else {
        panic!("expected the compaction view, got {response:?}");
    };
    assert!(view.reclaims_free_space);
    assert!(view.file_bytes.is_some_and(|bytes| bytes > 0));
    assert_eq!(view.running, None);
    assert_eq!(view.last, None);
}

/// [`factories`] whose network pillar hands its alert sink to the test, so
/// the test can report activity once a client is connected.
fn network_sink_factories(
    slot: Arc<std::sync::Mutex<Option<uplink_collectors::service::AlertSink>>>,
) -> PillarFactories {
    PillarFactories {
        network: Box::new(move |ctx: &PillarBuildContext, _| {
            *slot.lock().unwrap() = Some(ctx.alerts.clone());
            fake_parts("network.fake")
        }),
        ..factories()
    }
}

fn first_seen_connection() -> alerts::AlertInput {
    first_seen_connection_hosting(Vec::new())
}

fn first_seen_connection_hosting(services: Vec<String>) -> alerts::AlertInput {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    alerts::AlertInput::Network(network::ActivityEvent::NewAppConnection {
        app: network::AppRef {
            app_identity_id: "app-1".into(),
            display_name: "Curl".into(),
            exe_path: None,
            pid: None,
            services,
            systemd_unit: None,
            system_process: false,
        },
        remote: network::RemoteEndpoint {
            ip: "203.0.113.9".parse().unwrap(),
            port: 443,
            host: None,
            host_source: network::HostSource::None,
            geo: None,
            asn: None,
        },
        transport: network::Transport::Tcp,
        ts_unix_ms: now,
    })
}

/// A network pillar's `NewAppConnection` reaches the event log through the
/// alert fan-in: one stored `NetworkFirstSeen` row and an unread-count push.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_first_seen_network_app_is_stored_as_one_event_and_counted_unread() {
    use uplink_proto::events::{self as ev, EventKind};

    let slot = Arc::new(std::sync::Mutex::new(None));
    let agent = TestAgent::start_in(
        "runtime-events-network",
        tempfile::tempdir().unwrap(),
        network_sink_factories(slot.clone()),
    )
    .await;
    let mut unread = agent.conn.subscribe(&ev::Topic::UnreadCount).await.unwrap();
    let first = unread.next().await.expect("stream open").expect("decodes");
    assert_eq!(first, ev::Event::UnreadCount(0));

    let sink = slot.lock().unwrap().clone().expect("network factory ran");
    assert!(sink.emit(first_seen_connection()));
    let next = tokio::time::timeout(TIMEOUT, unread.next())
        .await
        .expect("the unread count is published")
        .expect("stream open")
        .expect("decodes");
    assert_eq!(next, ev::Event::UnreadCount(1));

    let query = ev::EventListQuery::new(TimeRange::new(0, i64::MAX), 10);
    let ev::Response::Events(mut events) = agent
        .conn
        .request(&ev::Command::Read(ev::ReadCommand::List(query)))
        .await
        .unwrap()
    else {
        panic!("expected events");
    };
    events.retain(|event| event.kind != EventKind::AgentServiceChanged);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].kind, EventKind::NetworkFirstSeen);
    assert_eq!(events[0].title, "New network app: Curl");
}

/// A service's first connection is stored under its own kind and title.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_first_seen_network_service_is_stored_under_the_service_kind() {
    use uplink_proto::events::{self as ev, EventKind};

    let slot = Arc::new(std::sync::Mutex::new(None));
    let agent = TestAgent::start_in(
        "runtime-events-network-service",
        tempfile::tempdir().unwrap(),
        network_sink_factories(slot.clone()),
    )
    .await;
    let mut unread = agent.conn.subscribe(&ev::Topic::UnreadCount).await.unwrap();
    let first = unread.next().await.expect("stream open").expect("decodes");
    assert_eq!(first, ev::Event::UnreadCount(0));

    let sink = slot.lock().unwrap().clone().expect("network factory ran");
    assert!(sink.emit(first_seen_connection_hosting(vec!["Dnscache".into()])));
    let next = tokio::time::timeout(TIMEOUT, unread.next())
        .await
        .expect("the unread count is published")
        .expect("stream open")
        .expect("decodes");
    assert_eq!(next, ev::Event::UnreadCount(1));

    let query = ev::EventListQuery::new(TimeRange::new(0, i64::MAX), 10);
    let ev::Response::Events(mut events) = agent
        .conn
        .request(&ev::Command::Read(ev::ReadCommand::List(query)))
        .await
        .unwrap()
    else {
        panic!("expected events");
    };
    events.retain(|event| event.kind != EventKind::AgentServiceChanged);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].kind, EventKind::NetworkServiceFirstSeen);
    assert_eq!(events[0].title, "New network service: Curl");
}
