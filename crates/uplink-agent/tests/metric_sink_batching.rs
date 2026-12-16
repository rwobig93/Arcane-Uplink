//! `StoreMetricSink` queues sampling ticks and writes them together as one
//! batched store write. These pin what batching must not cost: every sample
//! still persists, samples keep their order, the live feed does not wait for
//! the store, and a batch that fails is reported to the caller and, through
//! the resources runtime, as a degraded collector - never a silent partial
//! write.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use uplink_agent::runtime::persistence::StoreMetricSink;
use uplink_collectors::error::SourceError;
use uplink_collectors::resources::common::{MetricSample, MetricSink, ResourceSampler};
use uplink_collectors::resources::service::build_parts;
use uplink_collectors::service::{BackendContext, PillarBuildContext};
use uplink_core::collector::{Collector, CollectorHealth, PrivilegeMode};
use uplink_proto::query::{HistoryQuery, TimeRange};
use uplink_proto::resources::{
    Command, CpuStats, Event, MemoryStats, ProcessSort, ProcessStats, ReadCommand,
    ResourceCapabilities, ResourceMetric, ResourceSettings, ResourceSnapshot, Response, SeriesKey,
    SystemStats, Topic,
};
use uplink_store::{Store, StoreConfig};

const TIMEOUT: Duration = Duration::from_secs(20);
/// Message of the injected failure, asserted on wherever it must surface.
const INJECTED: &str = "injected batch failure";

struct TestStore {
    store: Store,
    path: PathBuf,
    _dir: TempDir,
}

impl TestStore {
    async fn open() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("store.db");
        let mut config = StoreConfig::at_path(&path);
        config.writer_batch.flush_interval = Duration::from_millis(10);
        let store = Store::open(config).await.expect("open store");
        Self {
            store,
            path,
            _dir: dir,
        }
    }

    fn sink(&self) -> StoreMetricSink {
        StoreMetricSink::new(self.store.metrics())
    }

    /// A sink whose flusher runs every `interval` until the token is
    /// cancelled.
    fn flushed_sink(&self, interval: Duration) -> (Arc<StoreMetricSink>, CancellationToken) {
        let sink = Arc::new(self.sink().with_flush_interval(interval));
        let shutdown = CancellationToken::new();
        tokio::spawn(sink.flusher().run(shutdown.clone()));
        (sink, shutdown)
    }

    fn connection(path: &Path) -> rusqlite::Connection {
        let conn = rusqlite::Connection::open(path).expect("open side connection");
        conn.busy_timeout(Duration::from_secs(5))
            .expect("busy timeout");
        conn
    }

    fn raw_rows(&self) -> i64 {
        Self::connection(&self.path)
            .query_row("SELECT COUNT(*) FROM samples_raw", [], |row| row.get(0))
            .expect("count samples")
    }

    fn values(&self, series_name: &str) -> Vec<(i64, f64)> {
        let conn = Self::connection(&self.path);
        let mut statement = conn
            .prepare(
                "SELECT s.ts_unix_ms, s.value FROM samples_raw s
                 JOIN series_metadata m ON m.id = s.series_id
                 WHERE m.series_name = ?1 ORDER BY s.ts_unix_ms",
            )
            .expect("prepare");
        let rows = statement
            .query_map([series_name], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows");
        rows
    }

    /// Makes every later `samples_raw` insert abort, as a real store failure
    /// inside the writer's transaction would.
    fn fail_sample_writes(&self) {
        Self::connection(&self.path)
            .execute_batch(&format!(
                "CREATE TRIGGER fail_samples BEFORE INSERT ON samples_raw
                 BEGIN SELECT RAISE(ABORT, '{INJECTED}'); END;"
            ))
            .expect("install failing trigger");
    }

    fn restore_sample_writes(&self) {
        Self::connection(&self.path)
            .execute_batch("DROP TRIGGER fail_samples")
            .expect("drop failing trigger");
    }
}

fn sample(key: &SeriesKey, value: f64, ts_unix_ms: i64) -> MetricSample {
    MetricSample {
        key: key.clone(),
        value,
        ts_unix_ms,
    }
}

fn cpu() -> SeriesKey {
    SeriesKey::new(ResourceMetric::CpuTotalPct, None)
}

fn disk(i: usize) -> SeriesKey {
    SeriesKey::new(ResourceMetric::DiskReadBps, Some(format!("disk{i}")))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_sample_in_a_tick_persists() {
    let store = TestStore::open().await;
    let sink = store.sink();
    // More rows than one default writer batch (500), over many series.
    let series = 70;
    let seconds = 10;
    let samples: Vec<MetricSample> = (0..seconds)
        .flat_map(|s| {
            (0..series)
                .map(move |i| sample(&disk(i), (s * 1000 + i) as f64, 1_000 * (s as i64 + 1)))
        })
        .collect();
    let recorded = samples.len();

    sink.record(samples).await.expect("the tick is queued");
    sink.record(vec![sample(&cpu(), 1.0, 1_000)])
        .await
        .expect("a second tick is queued");
    sink.flusher().flush().await.expect("both ticks persist");

    assert_eq!(
        store.raw_rows(),
        recorded as i64 + 1,
        "rows out must equal samples in"
    );
    for i in [0, series / 2, series - 1] {
        assert_eq!(
            store.values(&disk(i).series_name()).len(),
            seconds,
            "series {i} kept every sample"
        );
    }
}

/// The ordering batching relies on: a tick's samples apply in the order the
/// sampler emitted them, and ticks apply in the order they were recorded,
/// so the last reading for a series and timestamp is the one kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn later_samples_for_the_same_series_and_timestamp_win() {
    let store = TestStore::open().await;
    let sink = store.sink();

    sink.record(vec![
        sample(&cpu(), 1.0, 1_000),
        sample(&cpu(), 2.0, 2_000),
        sample(&cpu(), 3.0, 1_000),
    ])
    .await
    .expect("first tick");
    sink.flusher().flush().await.expect("first write");
    assert_eq!(
        store.values(&cpu().series_name()),
        [(1_000, 3.0), (2_000, 2.0)],
        "within a tick the later sample wins"
    );

    sink.record(vec![sample(&cpu(), 4.0, 2_000)])
        .await
        .expect("second tick");
    sink.record(vec![sample(&cpu(), 5.0, 1_000)])
        .await
        .expect("third tick");
    sink.flusher().flush().await.expect("second write");
    assert_eq!(
        store.values(&cpu().series_name()),
        [(1_000, 5.0), (2_000, 4.0)],
        "a later tick wins over an earlier one, written together or apart"
    );
}

/// A failed write loses its own window only; every tick recorded until a
/// write commits again reports the failure.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_write_fails_the_ticks_after_it_until_a_write_commits() {
    let store = TestStore::open().await;
    let sink = store.sink();
    let flusher = sink.flusher();
    sink.record(vec![sample(&cpu(), 1.0, 1_000)])
        .await
        .expect("healthy tick");
    flusher.flush().await.expect("healthy write");

    store.fail_sample_writes();
    sink.record(vec![
        sample(&cpu(), 2.0, 2_000),
        sample(&disk(0), 2.0, 2_000),
        sample(&disk(1), 2.0, 2_000),
    ])
    .await
    .expect("the store is not touched yet");
    let err = flusher
        .flush()
        .await
        .expect_err("a failed batch fails its write");
    assert!(
        err.to_string().contains(INJECTED),
        "the failure names its cause: {err}"
    );
    assert_eq!(store.raw_rows(), 1, "no part of a failed batch persists");
    let err = sink
        .record(vec![sample(&cpu(), 3.0, 3_000)])
        .await
        .expect_err("the next tick reports the failed write");
    assert!(err.to_string().contains(INJECTED), "{err}");

    store.restore_sample_writes();
    flusher
        .flush()
        .await
        .expect("the sink recovers once the store does");
    sink.record(vec![sample(&cpu(), 4.0, 4_000)])
        .await
        .expect("ticks succeed again after a write commits");
    flusher.flush().await.expect("write");
    assert_eq!(
        store.values(&cpu().series_name()),
        [(1_000, 1.0), (3_000, 3.0), (4_000, 4.0)],
        "the tick reporting the failure was still queued"
    );
}

/// The live feed publishes every tick while none of them has reached the
/// store, and history already includes them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_subscribers_see_every_tick_before_it_is_written() {
    let store = TestStore::open().await;
    let (sink, shutdown) = store.flushed_sink(Duration::from_secs(3600));
    let ctx = PillarBuildContext::in_memory(PrivilegeMode::Privileged);
    let parts = build_parts(
        &ctx,
        Arc::clone(&sink) as Arc<dyn MetricSink>,
        Box::new(FastSampler),
        "resources.test",
    )
    .expect("the resources pillar builds");
    let mut live = parts
        .backend
        .subscribe(
            Topic::Snapshot {
                interval_ms: 250,
                include_processes: false,
            },
            &BackendContext::in_process(),
        )
        .await
        .expect("subscribed");

    let ticks = tokio::time::timeout(TIMEOUT, async {
        let mut ticks = BTreeSet::new();
        while ticks.len() < 3 {
            let Some(Event::Snapshot(snapshot)) = live.recv().await else {
                panic!("the live feed ended");
            };
            ticks.insert(snapshot.ts_unix_ms);
        }
        ticks
    })
    .await
    .expect("three ticks reach the live feed");
    assert_eq!(store.raw_rows(), 0, "nothing was written yet");

    let first = *ticks.first().expect("a tick");
    let query = HistoryQuery::new(TimeRange::new(first, first + 60_000), 0);
    let Response::History(history) = parts
        .backend
        .handle(
            Command::Read(ReadCommand::History {
                series: cpu(),
                query,
            }),
            &BackendContext::in_process(),
        )
        .await
        .expect("history read")
    else {
        panic!("expected history");
    };
    let read: BTreeSet<i64> = history.points.iter().map(|p| p.ts_unix_ms).collect();
    assert!(
        ticks.is_subset(&read),
        "history {read:?} misses ticks {ticks:?}"
    );

    shutdown.cancel();
    tokio::time::timeout(TIMEOUT, async {
        while store.raw_rows() == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("stopping the flusher writes the queued ticks");
    parts.collectors[0]
        .stop()
        .await
        .expect("the collector stops");
}

/// Samples instantly and always succeeds, so health reflects persistence only.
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

async fn wait_for(
    collector: &Arc<dyn Collector>,
    want: impl Fn(&CollectorHealth) -> bool,
) -> CollectorHealth {
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    loop {
        let health = collector.health();
        if want(&health) || tokio::time::Instant::now() >= deadline {
            return health;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The guarantee over the real batched sink: a batch the store
/// rejects degrades the collector with the store's reason, and the next
/// batch that commits makes it healthy again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_batch_marks_the_collector_degraded_until_a_batch_commits() {
    let store = TestStore::open().await;
    let (sink, flusher) = store.flushed_sink(Duration::from_millis(100));
    let ctx = PillarBuildContext::in_memory(PrivilegeMode::Privileged);
    let parts = build_parts(
        &ctx,
        sink as Arc<dyn MetricSink>,
        Box::new(FastSampler),
        "resources.test",
    )
    .expect("the resources pillar builds");
    let collector = Arc::clone(parts.collectors.first().expect("one collector"));
    collector.start().await.expect("the collector starts");

    let health = wait_for(&collector, |h| *h == CollectorHealth::Healthy).await;
    assert_eq!(
        health,
        CollectorHealth::Healthy,
        "committed batches are healthy"
    );

    store.fail_sample_writes();
    let health = wait_for(&collector, |h| {
        matches!(h, CollectorHealth::Degraded { .. })
    })
    .await;
    match &health {
        CollectorHealth::Degraded { reason } => {
            assert!(
                reason.contains("samples not persisted") && reason.contains(INJECTED),
                "degraded for the failed batch: {reason}"
            );
        }
        other => panic!("a failing batch left the collector {other:?}"),
    }

    store.restore_sample_writes();
    let health = wait_for(&collector, |h| *h == CollectorHealth::Healthy).await;
    assert_eq!(
        health,
        CollectorHealth::Healthy,
        "the next committed batch clears the degradation"
    );
    collector.stop().await.expect("the collector stops");
    flusher.cancel();
}
