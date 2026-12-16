//! Micro-bench for the resources sample path: persisting a tick and handing
//! its samples to the alert sink when no rule watches any series.
//!
//! Run: `cargo test -p uplink-agent --test bench_resources_sample -- --ignored --nocapture`

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, watch};
use uplink_agent::runtime::persistence::StoreMetricSink;
use uplink_collectors::resources::common::{MetricSample, MetricSink};
use uplink_collectors::resources::service::SeriesNames;
use uplink_collectors::service::AlertSink;
use uplink_proto::resources::{ResourceMetric, SeriesKey};
use uplink_store::{Store, StoreConfig};

const TICKS: usize = 10_000;
const SERIES: usize = 120;
/// Store writes dominate, so the persisted part runs fewer ticks.
const RECORD_TICKS: usize = 1_000;

fn tick(ts_unix_ms: i64) -> Vec<MetricSample> {
    (0..SERIES)
        .map(|i| MetricSample {
            key: SeriesKey::new(ResourceMetric::CpuCorePct, Some(format!("core{i}"))),
            value: i as f64,
            ts_unix_ms,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "micro-bench; run explicitly"]
async fn sample_path_with_no_watched_series() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = StoreConfig::at_path(dir.path().join("store.db"));
    config.writer_batch.flush_interval = Duration::from_millis(1);
    let store = Store::open(config).await.expect("open store");
    let sink = StoreMetricSink::new(store.metrics());

    let (tx, _rx) = mpsc::channel(1);
    let (_set, watched) = watch::channel(Arc::new(HashSet::new()));
    let alerts = AlertSink::new(tx).with_watched_series(watched);

    let started = Instant::now();
    let mut record = Duration::ZERO;
    for n in 0..RECORD_TICKS {
        let samples = tick(1_000 * (n as i64 + 1));
        let at = Instant::now();
        sink.record(samples).await.expect("tick persists");
        record += at.elapsed();
    }
    let at = Instant::now();
    sink.flusher().flush().await.expect("queued ticks persist");
    record += at.elapsed();
    println!("record: {record:?} over {RECORD_TICKS} ticks x {SERIES} series");

    let samples = tick(1);
    let at = Instant::now();
    for _ in 0..TICKS {
        for sample in &samples {
            alerts.emit_metric(&sample.key.series_name(), sample.value, sample.ts_unix_ms);
        }
    }
    println!("emit, name formatted per sample: {:?}", at.elapsed());

    let mut names = SeriesNames::default();
    let at = Instant::now();
    for _ in 0..TICKS {
        for sample in &samples {
            alerts.emit_metric(names.name(&sample.key), sample.value, sample.ts_unix_ms);
        }
    }
    println!("emit, cached names: {:?}", at.elapsed());

    let at = Instant::now();
    for _ in 0..TICKS {
        if alerts.wants_metrics() {
            for sample in &samples {
                alerts.emit_metric(names.name(&sample.key), sample.value, sample.ts_unix_ms);
            }
        }
    }
    println!("emit, guarded by wants_metrics: {:?}", at.elapsed());
    println!("total: {:?}", started.elapsed());
}
