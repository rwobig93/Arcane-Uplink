//! Collector-health accuracy for the resources pillar's shared sampler
//! runtime.
//!
//! Health is meaningful per tick; this file pins the *lifecycle*
//! states around it. The defect these guard: health was a cached value only
//! ever written by a completed tick, so it claimed
//! `Unavailable { reason: "not started" }` for the whole first sampling
//! interval - while the loop was running and its samples were reaching the
//! sink - and kept claiming `Healthy` forever after `stop()` aborted it.
//! Health must describe what the collector is doing, in both directions.
#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use uplink_collectors::error::{PersistError, SourceError};
use uplink_collectors::resources::common::{MetricSample, MetricSink, ResourceSampler};
use uplink_collectors::resources::service::build_parts;
use uplink_collectors::service::{BackendContext, PillarBuildContext, PillarParts};
use uplink_core::collector::{Collector, CollectorHealth, PrivilegeMode};
use uplink_proto::query::{HistoryQuery, SeriesPoint};
use uplink_proto::resources::{
    Command, CpuStats, MemoryStats, ProcessSort, ProcessStats, ResourceCapabilities,
    ResourceSettings, ResourceSnapshot, SeriesDescriptor, SeriesKey, SystemStats, Topic,
};

const COLLECTOR: &str = "resources.test";
/// Long enough that a collector which only became honest on its *second*
/// tick would still be caught by the assertions below inside one interval.
const INTERVAL: Duration = Duration::from_millis(1_000);

/// Samples instantly and always succeeds, so anything the tests observe is
/// about the runtime's health bookkeeping and never about the sampler.
struct FastSampler;

impl ResourceSampler for FastSampler {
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
                total_pct: 12.5,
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

/// Records whether each sample was asked to gather processes, and only puts
/// a process in `top_processes` when it was - so a test can tell demand
/// gating actually reached the sampler, not just a flag nobody
/// reads.
struct RecordingSampler {
    gathered: Arc<Mutex<Vec<bool>>>,
}

impl RecordingSampler {
    fn new(gathered: Arc<Mutex<Vec<bool>>>) -> Self {
        Self { gathered }
    }
}

impl ResourceSampler for RecordingSampler {
    fn capabilities(&self) -> ResourceCapabilities {
        ResourceCapabilities::default()
    }

    fn sample(
        &mut self,
        _settings: &ResourceSettings,
        gather_processes: bool,
    ) -> Result<ResourceSnapshot, SourceError> {
        self.gathered.lock().unwrap().push(gather_processes);
        let top_processes = if gather_processes {
            vec![ProcessStats {
                pid: 1,
                start_time_ticks: 0,
                name: "proc".into(),
                exe_path: None,
                app_identity_id: None,
                cpu_pct: 0.0,
                memory_bytes: 0,
                disk_read_bps: None,
                disk_write_bps: None,
                gpu_pct: None,
                ppid: None,
                cpu_total_pct: None,
                service: None,
            }]
        } else {
            Vec::new()
        };
        Ok(ResourceSnapshot {
            ts_unix_ms: (uplink_core::time::now().unix_timestamp_nanos() / 1_000_000) as i64,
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
            top_processes,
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

/// A sink that persists successfully and, at the moment of each successful
/// write, records the health the collector is reporting *to the outside
/// world*. That is the only way to observe the window under test:
/// the runtime sets health from a tick's outcome only *after* `record`
/// returns, so a state that is wrong during the write is invisible to any
/// test that merely polls health afterwards.
#[derive(Default)]
struct WitnessSink {
    collector: Mutex<Option<Arc<dyn Collector>>>,
    health_at_write: Mutex<Vec<CollectorHealth>>,
    writes: Mutex<usize>,
}

impl WitnessSink {
    fn watch(&self, collector: Arc<dyn Collector>) {
        *self.collector.lock().unwrap() = Some(collector);
    }

    fn writes(&self) -> usize {
        *self.writes.lock().unwrap()
    }

    fn health_at_write(&self) -> Vec<CollectorHealth> {
        self.health_at_write.lock().unwrap().clone()
    }
}

#[async_trait]
impl MetricSink for WitnessSink {
    async fn record(&self, samples: Vec<MetricSample>) -> Result<(), PersistError> {
        assert!(!samples.is_empty(), "a successful tick emits samples");
        if let Some(collector) = self.collector.lock().unwrap().as_ref() {
            self.health_at_write
                .lock()
                .unwrap()
                .push(collector.health());
        }
        *self.writes.lock().unwrap() += 1;
        Ok(())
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

/// Builds the pillar over `sink` and hands back its single collector.
fn build(sink: Arc<dyn MetricSink>) -> (PillarParts<Command, Topic>, Arc<dyn Collector>) {
    let ctx = PillarBuildContext::in_memory(PrivilegeMode::Privileged);
    let parts = build_parts(&ctx, sink, Box::new(FastSampler), COLLECTOR)
        .expect("the shared sampler runtime builds");
    let collector = Arc::clone(
        parts
            .collectors
            .first()
            .expect("the resources pillar registers its collector"),
    );
    (parts, collector)
}

async fn wait_for(collector: &Arc<dyn Collector>, want: CollectorHealth) -> CollectorHealth {
    let deadline = tokio::time::Instant::now() + INTERVAL * 8;
    loop {
        let health = collector.health();
        if health == want || tokio::time::Instant::now() >= deadline {
            return health;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The reported defect: `cargo xtask smoke` saw
/// `resources.windows = Unavailable { reason: "not started" }` on a live
/// agent whose sampler was already running and persisting - for the whole
/// ~2s until the first tick finished. A collector that is started, sampling
/// and successfully persisting must never describe itself as not started, or
/// as unable to produce data at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_collector_never_reports_not_started_while_its_samples_persist() {
    let sink = Arc::new(WitnessSink::default());
    let (_parts, collector) = build(Arc::clone(&sink) as Arc<dyn MetricSink>);
    sink.watch(Arc::clone(&collector));

    assert!(
        matches!(collector.health(), CollectorHealth::Unavailable { .. }),
        "before start, a collector that is genuinely not running is Unavailable"
    );

    collector.start().await.expect("the collector starts");
    // `start()` has returned, so the sampling loop exists and its samples are
    // on their way to the sink. Nothing may claim it has not started, and
    // this is the real `Starting` variant, not a `Degraded`
    // reason string a caller has to recognise by matching text.
    assert_eq!(
        collector.health(),
        CollectorHealth::Starting,
        "a started collector before its first tick reports Starting"
    );

    let health = wait_for(&collector, CollectorHealth::Healthy).await;
    assert_eq!(
        health,
        CollectorHealth::Healthy,
        "a collector whose samples persist reports healthy once a tick completes"
    );
    assert!(sink.writes() > 0, "samples reached the sink");

    // The load-bearing assertion: every state observed *while* a write was
    // succeeding. Before the fix the first of these was
    // `Unavailable { reason: "not started" }`.
    for (tick, health) in sink.health_at_write().into_iter().enumerate() {
        assert!(
            !matches!(health, CollectorHealth::Unavailable { .. }),
            "tick {tick} persisted samples while reporting {health:?}"
        );
    }
    collector.stop().await.expect("the collector stops");
}

/// The same lie in the other direction, and the one that never expires:
/// `stop()` aborted the sampling task but left the last tick's `Healthy`
/// in place, so a paused or stopped agent reported a healthy collector for
/// as long as the process lived.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stopped_collector_stops_reporting_healthy() {
    let sink = Arc::new(WitnessSink::default());
    let (_parts, collector) = build(Arc::clone(&sink) as Arc<dyn MetricSink>);

    collector.start().await.expect("the collector starts");
    assert_eq!(
        wait_for(&collector, CollectorHealth::Healthy).await,
        CollectorHealth::Healthy,
        "the collector is healthy while sampling"
    );

    collector.stop().await.expect("the collector stops");
    let writes_at_stop = sink.writes();
    match collector.health() {
        CollectorHealth::Unavailable { reason } => {
            assert!(!reason.is_empty(), "an unavailable collector says why");
        }
        health => panic!("a stopped collector reported {health:?} while collecting nothing"),
    }

    // And it stays honest: nothing restarts the loop behind `stop()`.
    tokio::time::sleep(INTERVAL * 2).await;
    assert_eq!(
        sink.writes(),
        writes_at_stop,
        "a stopped collector records nothing further"
    );
    assert!(
        matches!(collector.health(), CollectorHealth::Unavailable { .. }),
        "a stopped collector keeps reporting unavailable"
    );
}

/// Waits, with a bound, until the sampler's log satisfies `done`; the caller
/// asserts on the log afterwards.
async fn wait_for_log(log: &Mutex<Vec<bool>>, done: impl Fn(&[bool]) -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while !done(&log.lock().unwrap()) && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The widget feed (and any other subscriber that only wants a
/// subset of a `ResourceSnapshot`) must not cause `top_processes` to be
/// enumerated when it opts out via `Topic::Snapshot::include_processes`. The
/// sampling loop is shared by every subscriber of a pillar instance, so
/// demand is tracked collectively: it gathers processes only while at least
/// one active subscription still wants them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn snapshot_subscriptions_only_gather_processes_while_wanted() {
    let gathered = Arc::new(Mutex::new(Vec::new()));
    let ctx = PillarBuildContext::in_memory(PrivilegeMode::Privileged);
    let sink = Arc::new(WitnessSink::default()) as Arc<dyn MetricSink>;
    let parts = build_parts(
        &ctx,
        sink,
        Box::new(RecordingSampler::new(Arc::clone(&gathered))),
        "resources.test.demand",
    )
    .expect("the shared sampler runtime builds");

    // Subscribing (rather than `collector.start()`) is what a real
    // subscriber does, and it alone must start the shared loop.
    let opted_out = parts
        .backend
        .subscribe(
            Topic::Snapshot {
                interval_ms: 250,
                include_processes: false,
            },
            &BackendContext::in_process(),
        )
        .await
        .expect("an opted-out subscription is accepted");

    wait_for_log(&gathered, |log| !log.is_empty()).await;
    {
        let log = gathered.lock().unwrap();
        assert!(
            !log.is_empty(),
            "the loop should have sampled at least once"
        );
        assert!(
            log.iter().all(|&g| !g),
            "sampled processes with only an opted-out subscriber: {log:?}"
        );
    }

    // A second subscriber that wants processes flips demand for the whole
    // shared loop - the opted-out subscriber above keeps running unaffected.
    let wants_processes = parts
        .backend
        .subscribe(
            Topic::Snapshot {
                interval_ms: 250,
                include_processes: true,
            },
            &BackendContext::in_process(),
        )
        .await
        .expect("a process-wanting subscription is accepted");
    gathered.lock().unwrap().clear();
    wait_for_log(&gathered, |log| log.iter().any(|&g| g)).await;
    assert!(
        gathered.lock().unwrap().iter().any(|&g| g),
        "an active subscriber wanted processes, but the loop never gathered them: {:?}",
        gathered.lock().unwrap()
    );

    // Dropping the only subscriber that wanted processes releases demand;
    // the loop goes back to skipping enumeration for the opted-out one.
    drop(wants_processes);
    gathered.lock().unwrap().clear();
    wait_for_log(&gathered, |log| log.len() >= 3).await;
    // The first sample may already have been in flight at the release.
    let released = gathered.lock().unwrap().clone();
    assert!(
        released.len() >= 3 && released[1..].iter().all(|&g| !g),
        "demand was released, but the loop kept gathering processes: {released:?}"
    );

    drop(opted_out);
}
