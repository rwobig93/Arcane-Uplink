//! [`MetricSink`] over `MetricsRepo`: resource samples persist to
//! `samples_raw`; listing and history read `series_metadata` without writing.
//!
//! Samples wait in memory and are written together every [`FLUSH_INTERVAL`]
//! by a [`MetricFlusher`]: one commit per window rewrites each series' page
//! once instead of once per tick. The live feed does not wait for the store,
//! and history and listing include samples still waiting, so only a crash or
//! kill can lose them - at most one window - or a store stalled long enough
//! to fill [`MAX_HELD_SAMPLES`]. The oldest sample not committed yet is
//! published through a [`RollupHold`] so the minute rollup waits for it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use tokio::time::{Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;
use uplink_collectors::error::PersistError;
use uplink_collectors::resources::common::process_usage::UsageApp;
use uplink_collectors::resources::common::{
    MetricSample, MetricSink, UsageMetric as CollectedMetric, UsageTickRows,
};
use uplink_proto::query::{HistoryQuery, SeriesPoint, TimeRange as ProtoRange};
use uplink_proto::resources::{
    ProcessHistory, ProcessHistoryApp, ProcessHistoryQuery, ProcessIoScope, ResourceMetric,
    SeriesDescriptor, SeriesKey, UsageMetric, PILLAR,
};
use uplink_store::lttb::lttb;
use uplink_store::repos::metrics::{MetricsRepo, Sample};
use uplink_store::repos::network::{AppTrafficSeries, NetworkRepo};
use uplink_store::repos::process_usage::{
    ProcessApp, ProcessUsageRepo, UsageMetric as StoredMetric, UsageSample, UsageSeries,
    UsageSubject,
};
use uplink_store::rollup::RollupHold;
use uplink_store::{Point, StoreWriter};

use super::labels::StoreLabel;
use super::{BlockingRead, ConcurrentWrites, StoreBridge};

const SERIES_KIND: &str = "gauge";

/// How long samples wait in memory before they are written, and so the most
/// history a crash or kill can lose.
pub const FLUSH_INTERVAL: Duration = Duration::from_secs(5);

/// Waiting samples at which the recording tick starts a write itself instead
/// of leaving them for the timer: about eight 1 s ticks of 2000 series. The
/// tick does not wait for that write.
const MAX_PENDING_SAMPLES: usize = 16_384;

/// Waiting samples kept while the store is behind (a VACUUM, a slow disk);
/// past it the oldest are dropped, so memory stays bounded without the
/// recording tick - and the live snapshot it publishes - waiting for the
/// store. About half a minute of 2000 series, several minutes on a typical
/// host. A batch already being written is held on top of this.
const MAX_HELD_SAMPLES: usize = 4 * MAX_PENDING_SAMPLES;

/// A recorded sample not written yet.
struct PendingSample {
    key: SeriesKey,
    ts_unix_ms: i64,
    value: f64,
}

impl PendingSample {
    /// Checks the timestamp now, so a bad sample fails its own tick rather
    /// than the write it would later join.
    fn accept(sample: MetricSample) -> Result<Self, PersistError> {
        StoreBridge::timestamp(sample.ts_unix_ms)?;
        Ok(Self {
            key: sample.key,
            ts_unix_ms: sample.ts_unix_ms,
            value: sample.value,
        })
    }
}

#[derive(Default)]
struct Pending {
    samples: Vec<PendingSample>,
    /// The batch being written, kept readable until it has committed.
    in_flight: Option<Arc<Vec<PendingSample>>>,
    /// Why the latest write failed; cleared by the next one that commits.
    failure: Option<String>,
    /// Set by the final flush at shutdown: later samples are written as they
    /// arrive.
    closed: bool,
    /// A write started by a full queue has not taken its batch yet.
    write_queued: bool,
    /// Timestamp of the oldest sample in `in_flight` or `samples`.
    hold: RollupHold,
}

/// Store access and waiting samples, shared by the sink and its flusher.
struct SinkCore {
    repo: MetricsRepo,
    /// `series key -> series_metadata.id`, filled on first write. Keyed by the
    /// key so a steady-state write formats no series name.
    series_ids: Mutex<HashMap<SeriesKey, i64>>,
    pending: Mutex<Pending>,
    /// Held from taking a batch until it is written, so batches commit in the
    /// order their samples were recorded and a flush returns only after every
    /// earlier batch has committed.
    write_turn: tokio::sync::Mutex<()>,
}

impl SinkCore {
    /// Writes every waiting sample and returns how many were written, or why
    /// the latest write failed. Runs as its own task so a caller dropped
    /// mid-write (a sampling task aborted at stop) cannot lose the batch it
    /// took.
    async fn flush(self: &Arc<Self>) -> Result<usize, PersistError> {
        let core = Arc::clone(self);
        tokio::spawn(async move { core.write_pending().await })
            .await
            .map_err(|err| PersistError(format!("sample write task failed: {err}")))?
    }

    async fn write_pending(&self) -> Result<usize, PersistError> {
        let _turn = self.write_turn.lock().await;
        let batch = {
            let mut pending = self.pending.lock();
            pending.write_queued = false;
            let capacity = pending.samples.len();
            let batch = Arc::new(std::mem::replace(
                &mut pending.samples,
                Vec::with_capacity(capacity),
            ));
            if !batch.is_empty() {
                pending.in_flight = Some(Arc::clone(&batch));
            }
            batch
        };
        if !batch.is_empty() {
            let written = self.write(&batch).await;
            let mut pending = self.pending.lock();
            pending.in_flight = None;
            pending.failure = written.err().map(|err| err.0);
            pending.publish_hold();
        }
        match &self.pending.lock().failure {
            Some(reason) => Err(PersistError(reason.clone())),
            None => Ok(batch.len()),
        }
    }

    /// Writes `samples` as one store write: every sample commits or none do,
    /// and samples keep their order, so a later sample for the same series
    /// and timestamp wins.
    ///
    /// Retention prunes series left without data, so a cached id can go
    /// stale. The store reports stale ids and writes nothing rather than
    /// failing, so the write forgets them, registers the series again and
    /// retries once. Invalidating on the write keeps every check on the
    /// single writer, ordered against the prune, instead of the retention
    /// scheduler having to reach into this cache. A re-registered series is
    /// inside retention's grace window, so one retry suffices.
    async fn write(&self, samples: &[PendingSample]) -> Result<(), PersistError> {
        let mut missing = Vec::new();
        for _ in 0..2 {
            self.ensure_series(samples).await?;
            let write = self
                .repo
                .insert_samples(self.rows(samples)?)
                .await
                .map_err(StoreBridge::error)?;
            if write.is_complete() {
                return Ok(());
            }
            self.forget(&write.missing_series);
            missing = write.missing_series;
        }
        Err(PersistError(format!(
            "series ids {missing:?} were pruned again right after re-registering"
        )))
    }

    /// Creates `series_metadata` rows for series not seen by this process yet.
    async fn ensure_series(&self, samples: &[PendingSample]) -> Result<(), PersistError> {
        let missing: HashMap<SeriesKey, String> = {
            let known = self.series_ids.lock();
            samples
                .iter()
                .filter(|sample| !known.contains_key(&sample.key))
                .map(|sample| (sample.key.clone(), sample.key.metric.unit().to_string()))
                .collect()
        };
        let mut writes = ConcurrentWrites::default();
        for (key, unit) in missing {
            let repo = self.repo.clone();
            writes.spawn(async move {
                let id = repo
                    .upsert_series(
                        PILLAR,
                        None,
                        key.series_name(),
                        SERIES_KIND,
                        Some(unit),
                        uplink_core::time::now(),
                    )
                    .await?;
                Ok((key, id))
            });
        }
        let created = writes.finish().await?;
        self.series_ids.lock().extend(created);
        Ok(())
    }

    /// Store rows for `samples`, which must all have cached series ids.
    fn rows(&self, samples: &[PendingSample]) -> Result<Vec<Sample>, PersistError> {
        let ids = self.series_ids.lock();
        samples
            .iter()
            .map(|sample| {
                let series_id = *ids.get(&sample.key).ok_or_else(|| {
                    PersistError(format!("series '{}' has no id", sample.key.series_name()))
                })?;
                Ok(Sample {
                    series_id,
                    ts: StoreBridge::timestamp(sample.ts_unix_ms)?,
                    value: sample.value,
                })
            })
            .collect()
    }

    /// Drops cached ids the store no longer has. Matching on the id leaves
    /// an entry a concurrent write already re-registered alone.
    fn forget(&self, missing: &[i64]) {
        self.series_ids.lock().retain(|_, id| !missing.contains(id));
    }

    /// Waiting values of `key` inside `range`, by timestamp; the latest
    /// recorded value wins a repeated timestamp, as it does in the store.
    ///
    /// Readers take this before reading the store: a sample missing here has
    /// already committed (a batch stays readable until it has), so the store
    /// read that follows sees it.
    fn pending_points(&self, key: &SeriesKey, range: ProtoRange) -> BTreeMap<i64, f64> {
        let pending = self.pending.lock();
        pending
            .waiting()
            .filter(|sample| {
                sample.key == *key
                    && sample.ts_unix_ms >= range.start_unix_ms
                    && sample.ts_unix_ms < range.end_unix_ms
            })
            .map(|sample| (sample.ts_unix_ms, sample.value))
            .collect()
    }

    /// Series with samples not committed yet, in first-recorded order; taken
    /// before reading the store, as [`Self::pending_points`].
    fn pending_keys(&self) -> Vec<SeriesKey> {
        let pending = self.pending.lock();
        let mut seen = HashSet::new();
        pending
            .waiting()
            .filter(|sample| seen.insert(&sample.key))
            .map(|sample| sample.key.clone())
            .collect()
    }
}

impl Pending {
    /// Every sample not committed yet, oldest first.
    fn waiting(&self) -> impl Iterator<Item = &PendingSample> {
        self.in_flight
            .iter()
            .flat_map(|batch| batch.iter())
            .chain(&self.samples)
    }

    /// Queues a tick, moving the hold back if it holds an older sample.
    fn queue(&mut self, tick: Vec<PendingSample>) {
        let oldest = tick.iter().map(|sample| sample.ts_unix_ms).min();
        if let Some(oldest) = oldest {
            let held = self.hold.oldest().map_or(oldest, |held| held.min(oldest));
            self.hold.set(Some(held));
        }
        self.samples.extend(tick);
    }

    /// Drops the oldest queued samples beyond `max` and returns how many.
    fn shed(&mut self, max: usize) -> usize {
        let excess = self.samples.len().saturating_sub(max);
        if excess > 0 {
            self.samples.drain(..excess);
            self.publish_hold();
        }
        excess
    }

    /// Republishes the oldest sample not committed yet.
    fn publish_hold(&self) {
        self.hold
            .set(self.waiting().map(|sample| sample.ts_unix_ms).min());
    }
}

/// Stored history with the samples still waiting to be written merged in.
struct PendingMerge;

impl PendingMerge {
    /// Waiting values replace stored points at the same timestamp; the result
    /// is downsampled again only if the extra points pushed it past
    /// `max_points`.
    fn points(stored: Vec<Point>, pending: BTreeMap<i64, f64>, max_points: usize) -> Vec<Point> {
        if pending.is_empty() {
            return stored;
        }
        let mut merged: Vec<Point> = stored
            .into_iter()
            .filter(|point| !pending.contains_key(&point.ts_unix_ms))
            .collect();
        merged.extend(
            pending
                .into_iter()
                .map(|(ts_unix_ms, value)| Point { ts_unix_ms, value }),
        );
        merged.sort_by_key(|point| point.ts_unix_ms);
        if merged.len() > max_points {
            lttb(&merged, max_points)
        } else {
            merged
        }
    }
}

pub struct StoreMetricSink {
    core: Arc<SinkCore>,
    /// Per-app usage storage; without it the sink reports it unsupported.
    process_usage: Option<ProcessUsageRepo>,
    /// Per-app network history; without it network history queries fail.
    network: Option<NetworkRepo>,
    flush_interval: Duration,
    /// Writer the flusher checkpoints after each timed write; none skips it.
    checkpoints: Option<StoreWriter>,
}

impl StoreMetricSink {
    pub fn new(repo: MetricsRepo) -> Self {
        Self {
            core: Arc::new(SinkCore {
                repo,
                series_ids: Mutex::new(HashMap::new()),
                pending: Mutex::new(Pending::default()),
                write_turn: tokio::sync::Mutex::new(()),
            }),
            process_usage: None,
            network: None,
            flush_interval: FLUSH_INTERVAL,
            checkpoints: None,
        }
    }

    /// Enables per-app usage recording and queries over `repo`.
    pub fn with_process_usage(mut self, repo: ProcessUsageRepo) -> Self {
        self.process_usage = Some(repo);
        self
    }

    /// Has the flusher run a passive WAL checkpoint after each timed write,
    /// so a power loss loses at most about one window more than a crash.
    pub fn with_checkpoints(mut self, writer: StoreWriter) -> Self {
        self.checkpoints = Some(writer);
        self
    }

    /// Publishes the oldest sample not committed yet through `hold`, for the
    /// rollup job to wait on.
    pub fn with_rollup_hold(self, hold: RollupHold) -> Self {
        let mut pending = self.core.pending.lock();
        pending.hold = hold;
        pending.publish_hold();
        drop(pending);
        self
    }

    /// Replaces [`FLUSH_INTERVAL`] for flushers made after this call; for
    /// tests and benches.
    pub fn with_flush_interval(mut self, interval: Duration) -> Self {
        self.flush_interval = interval;
        self
    }

    /// The task that writes this sink's samples; the runtime runs exactly one.
    pub fn flusher(&self) -> MetricFlusher {
        MetricFlusher {
            core: Arc::clone(&self.core),
            interval: self.flush_interval,
            checkpoints: self.checkpoints.clone(),
        }
    }

    /// Enables per-app network history queries over `repo`.
    pub fn with_network(mut self, repo: NetworkRepo) -> Self {
        self.network = Some(repo);
        self
    }

    fn usage_repo(&self) -> Result<&ProcessUsageRepo, PersistError> {
        self.process_usage
            .as_ref()
            .ok_or_else(|| PersistError("per-app usage storage is not enabled".into()))
    }
}

/// Writes a [`StoreMetricSink`]'s waiting samples on a timer and once more at
/// shutdown.
#[derive(Clone)]
pub struct MetricFlusher {
    core: Arc<SinkCore>,
    interval: Duration,
    checkpoints: Option<StoreWriter>,
}

impl MetricFlusher {
    /// Writes waiting samples every interval until `shutdown`, then writes
    /// what is left; samples recorded after that are written as they arrive.
    /// Write failures reach the collector through [`MetricSink::record`].
    pub async fn run(self, shutdown: CancellationToken) {
        let mut ticker = tokio::time::interval_at(Instant::now() + self.interval, self.interval);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                _ = ticker.tick() => {}
            }
            if matches!(self.core.flush().await, Ok(written) if written > 0) {
                self.checkpoint().await;
            }
        }
        self.core.pending.lock().closed = true;
        if let Err(err) = self.core.flush().await {
            tracing::warn!(%err, "resource samples not written at shutdown");
        }
    }

    /// Writes every waiting sample now and returns once they have committed.
    pub async fn flush(&self) -> Result<(), PersistError> {
        self.core.flush().await.map(drop)
    }

    async fn checkpoint(&self) {
        let Some(writer) = &self.checkpoints else {
            return;
        };
        if let Err(err) = writer.passive_checkpoint().await {
            tracing::debug!(%err, "timed WAL checkpoint failed");
        }
    }
}

/// Conversions between collected per-app usage, store rows and the wire type.
struct UsageBridge;

impl UsageBridge {
    fn samples(rows: UsageTickRows) -> Vec<UsageSample> {
        rows.rows
            .into_iter()
            .map(|row| UsageSample {
                metric: match row.metric {
                    CollectedMetric::Cpu => StoredMetric::Cpu,
                    CollectedMetric::Memory => StoredMetric::Memory,
                    CollectedMetric::Io => StoredMetric::Io,
                    CollectedMetric::Gpu => StoredMetric::Gpu,
                    CollectedMetric::GpuMemory => StoredMetric::GpuMemory,
                },
                subject: match row.app {
                    UsageApp::Other => UsageSubject::Other,
                    UsageApp::Total => UsageSubject::Total,
                    UsageApp::App(key) => UsageSubject::App(ProcessApp {
                        key: key.id.clone(),
                        label: key.label.clone(),
                        kind: key.kind.as_str().to_owned(),
                        exe_path: key.exe_path.clone(),
                        service: key.service.clone(),
                    }),
                },
                value: row.value,
            })
            .collect()
    }

    /// The stored metric behind `metric`; `None` for query-only metrics.
    fn stored_metric(metric: UsageMetric) -> Option<StoredMetric> {
        match metric {
            UsageMetric::Cpu => Some(StoredMetric::Cpu),
            UsageMetric::Memory => Some(StoredMetric::Memory),
            UsageMetric::Io => Some(StoredMetric::Io),
            UsageMetric::Gpu => Some(StoredMetric::Gpu),
            UsageMetric::GpuMemory => Some(StoredMetric::GpuMemory),
            UsageMetric::Network => None,
        }
    }

    fn app(
        key: String,
        label: String,
        kind: String,
        exe_path: Option<String>,
        service: Option<String>,
        values: Vec<Option<f64>>,
    ) -> ProcessHistoryApp {
        let present: Vec<f64> = values.iter().flatten().copied().collect();
        ProcessHistoryApp {
            key,
            label,
            kind,
            exe_path,
            service,
            average: if present.is_empty() {
                0.0
            } else {
                present.iter().sum::<f64>() / present.len() as f64
            },
            peak: present.iter().copied().fold(0.0, f64::max),
            values,
        }
    }

    fn history(metric: UsageMetric, series: UsageSeries) -> ProcessHistory {
        let apps = series
            .apps
            .into_iter()
            .map(|app| {
                Self::app(
                    app.app.key,
                    app.app.label,
                    app.app.kind,
                    app.app.exe_path,
                    app.app.service,
                    app.values,
                )
            })
            .collect();
        ProcessHistory {
            metric,
            bucket_ms: series.step_ms,
            buckets: series.bucket_starts,
            apps,
            other: series.other,
            total: series.total,
            io_scope: ProcessIoScope::default(),
            recording: false,
        }
    }

    fn network_history(series: AppTrafficSeries) -> ProcessHistory {
        let apps = series
            .apps
            .into_iter()
            .map(|row| {
                let app = row.app;
                let kind = if app.windows_service.is_some() || app.systemd_unit.is_some() {
                    "service"
                } else {
                    "app"
                };
                Self::app(
                    app.app_identity_id,
                    app.display_name,
                    kind.to_owned(),
                    app.exe_path,
                    app.windows_service.or(app.systemd_unit),
                    row.values,
                )
            })
            .collect();
        ProcessHistory {
            metric: UsageMetric::Network,
            bucket_ms: series.step_ms,
            buckets: series.bucket_starts,
            apps,
            other: series.other,
            total: series.total,
            io_scope: ProcessIoScope::default(),
            recording: false,
        }
    }
}

/// Inverse of `SeriesKey::series_name`.
struct SeriesName;

impl SeriesName {
    fn parse(name: &str) -> Result<SeriesKey, PersistError> {
        let invalid = || PersistError(format!("invalid {PILLAR} series name '{name}'"));
        let rest = name
            .strip_prefix(PILLAR)
            .and_then(|rest| rest.strip_prefix('.'))
            .ok_or_else(invalid)?;
        let (metric, instance) = match rest.split_once('[') {
            Some((metric, instance)) => {
                let instance = instance.strip_suffix(']').ok_or_else(invalid)?;
                (metric, Some(instance.to_string()))
            }
            None => (rest, None),
        };
        Ok(SeriesKey::new(
            ResourceMetric::from_store_label(metric)?,
            instance,
        ))
    }
}

#[async_trait]
impl MetricSink for StoreMetricSink {
    /// Queues the tick for the next timed write and returns without waiting
    /// for the store. A full queue starts a write without waiting for it,
    /// and past [`MAX_HELD_SAMPLES`] the oldest waiting samples are dropped
    /// and the tick fails, so a stalled store never holds up the caller's
    /// live snapshot. After the sink was flushed for shutdown the tick is
    /// written before this returns. Every timestamp is checked first, so a
    /// bad sample fails the tick and queues none of it. Ticks are written in
    /// the order they were recorded, so a later sample for the same series
    /// and timestamp wins.
    ///
    /// Fails while the latest write has failed, so the collector stays
    /// degraded from a failed write until one commits.
    async fn record(&self, samples: Vec<MetricSample>) -> Result<(), PersistError> {
        let accepted = samples
            .into_iter()
            .map(PendingSample::accept)
            .collect::<Result<Vec<_>, _>>()?;
        let (write_now, start_write, failure) = {
            let mut pending = self.core.pending.lock();
            pending.queue(accepted);
            let dropped = pending.shed(MAX_HELD_SAMPLES);
            let start_write = !pending.closed
                && !pending.write_queued
                && pending.samples.len() >= MAX_PENDING_SAMPLES;
            pending.write_queued |= start_write;
            let failure = match dropped {
                0 => pending.failure.clone(),
                dropped => Some(format!(
                    "the store is behind; dropped the {dropped} oldest waiting samples"
                )),
            };
            (pending.closed, start_write, failure)
        };
        if write_now {
            return self.core.flush().await.map(drop);
        }
        if start_write {
            // Its failure reaches a later tick through `Pending::failure`.
            let core = Arc::clone(&self.core);
            tokio::spawn(async move { core.write_pending().await });
        }
        failure.map_or(Ok(()), |reason| Err(PersistError(reason)))
    }

    async fn list_series(&self) -> Result<Vec<SeriesDescriptor>, PersistError> {
        let pending = self.core.pending_keys();
        let mut series: Vec<SeriesDescriptor> = BlockingRead::run(&self.core.repo, |repo| {
            repo.list_series(PILLAR)
                .map_err(StoreBridge::error)?
                .into_iter()
                .filter(|row| row.app_identity_id.is_none())
                .map(|row| {
                    let key = SeriesName::parse(&row.series_name)?;
                    let unit = row.unit.unwrap_or_else(|| key.metric.unit().to_string());
                    Ok(SeriesDescriptor { key, unit })
                })
                .collect::<Result<_, PersistError>>()
        })
        .await?;
        let stored: HashSet<SeriesKey> = series.iter().map(|s| s.key.clone()).collect();
        series.extend(
            pending
                .into_iter()
                .filter(|key| !stored.contains(key))
                .map(|key| SeriesDescriptor {
                    unit: key.metric.unit().to_string(),
                    key,
                }),
        );
        Ok(series)
    }

    async fn history(
        &self,
        key: &SeriesKey,
        query: HistoryQuery,
    ) -> Result<Vec<SeriesPoint>, PersistError> {
        let series_name = key.series_name();
        let max_points = query.effective_max_points() as usize;
        let pending = self.core.pending_points(key, query.range);
        let stored = BlockingRead::run(&self.core.repo, move |repo| {
            let id = repo
                .find_series(PILLAR, None, &series_name)
                .map_err(StoreBridge::error)?;
            let Some(id) = id else {
                return Ok(Vec::new());
            };
            repo.query_series(id, StoreBridge::range(query.range), max_points)
                .map_err(StoreBridge::error)
        })
        .await?;
        Ok(StoreBridge::points(PendingMerge::points(
            stored, pending, max_points,
        )))
    }

    async fn record_process_usage(&self, rows: UsageTickRows) -> Result<(), PersistError> {
        let ts = StoreBridge::timestamp(rows.ts_unix_ms)?;
        self.usage_repo()?
            .record_tick(ts, UsageBridge::samples(rows))
            .await
            .map_err(StoreBridge::error)
    }

    async fn process_history(
        &self,
        query: ProcessHistoryQuery,
    ) -> Result<ProcessHistory, PersistError> {
        let Some(stored) = UsageBridge::stored_metric(query.metric) else {
            let network = self
                .network
                .clone()
                .ok_or_else(|| PersistError("network history storage is not enabled".into()))?;
            return BlockingRead::run(&network, move |repo| {
                let series = repo
                    .top_apps_history(
                        StoreBridge::range(query.range),
                        query.max_buckets as usize,
                        query.top as usize,
                    )
                    .map_err(StoreBridge::error)?;
                Ok(UsageBridge::network_history(series))
            })
            .await;
        };
        let usage = self.usage_repo()?.clone();
        BlockingRead::run(&usage, move |repo| {
            let series = repo
                .query(
                    stored,
                    StoreBridge::range(query.range),
                    query.max_buckets as usize,
                    query.top as usize,
                )
                .map_err(StoreBridge::error)?;
            Ok(UsageBridge::history(query.metric, series))
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_support::TempStore;
    use uplink_proto::query::TimeRange;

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

    fn disk() -> SeriesKey {
        SeriesKey::new(ResourceMetric::DiskReadBps, Some("C:[0]".into()))
    }

    /// Records one tick and writes it at once.
    async fn record_flushed(sink: &StoreMetricSink, samples: Vec<MetricSample>) {
        sink.record(samples).await.expect("tick queued");
        sink.flusher().flush().await.expect("tick written");
    }

    fn whole_range() -> HistoryQuery {
        HistoryQuery::new(TimeRange::new(0, 10_000), 0)
    }

    fn values(points: Vec<SeriesPoint>) -> Vec<(i64, f64)> {
        points
            .into_iter()
            .map(|p| (p.ts_unix_ms, p.value))
            .collect()
    }

    /// No flush interval elapses within a test unless it waits for one.
    const NEVER: Duration = Duration::from_secs(3600);

    #[tokio::test]
    async fn samples_reach_the_store_only_when_flushed_but_are_readable_before() {
        let temp = TempStore::open().await;
        let sink = StoreMetricSink::new(temp.store.metrics());
        let memory = SeriesKey::new(ResourceMetric::MemoryUsedBytes, None);
        sink.record(vec![
            sample(&cpu(), 10.0, 1_000),
            sample(&memory, 1.0, 1_000),
        ])
        .await
        .unwrap();
        sink.record(vec![sample(&cpu(), 20.0, 2_000)])
            .await
            .unwrap();

        assert!(temp.sample_values(&cpu().series_name()).is_empty());
        assert_eq!(
            values(sink.history(&cpu(), whole_range()).await.unwrap()),
            [(1_000, 10.0), (2_000, 20.0)],
            "history includes samples not written yet"
        );
        assert_eq!(sink.list_series().await.unwrap().len(), 2);

        sink.flusher().flush().await.unwrap();
        assert_eq!(temp.sample_values("resources.cpu.total_pct"), [10.0, 20.0]);
        assert_eq!(temp.sample_values("resources.memory.used_bytes"), [1.0]);
        assert_eq!(
            values(sink.history(&cpu(), whole_range()).await.unwrap()),
            [(1_000, 10.0), (2_000, 20.0)],
            "written samples are not read twice"
        );
        assert_eq!(sink.list_series().await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn the_flusher_writes_on_its_interval() {
        let temp = TempStore::open().await;
        let sink = StoreMetricSink::new(temp.store.metrics())
            .with_checkpoints(temp.store.writer().clone())
            .with_flush_interval(Duration::from_millis(20));
        let shutdown = CancellationToken::new();
        let flusher = tokio::spawn(sink.flusher().run(shutdown.clone()));

        sink.record(vec![sample(&cpu(), 1.0, 1_000)]).await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while temp.sample_values(&cpu().series_name()).is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the timer writes the tick");

        shutdown.cancel();
        flusher.await.unwrap();
    }

    #[tokio::test]
    async fn shutdown_writes_waiting_samples_and_later_ticks_are_written_at_once() {
        let temp = TempStore::open().await;
        let sink = StoreMetricSink::new(temp.store.metrics()).with_flush_interval(NEVER);
        let shutdown = CancellationToken::new();
        let flusher = tokio::spawn(sink.flusher().run(shutdown.clone()));

        sink.record(vec![sample(&cpu(), 1.0, 1_000)]).await.unwrap();
        assert!(temp.sample_values(&cpu().series_name()).is_empty());
        shutdown.cancel();
        flusher.await.unwrap();
        assert_eq!(temp.sample_values(&cpu().series_name()), [1.0]);

        sink.record(vec![sample(&cpu(), 2.0, 2_000)]).await.unwrap();
        assert_eq!(temp.sample_values(&cpu().series_name()), [1.0, 2.0]);
    }

    /// A kill drops what is in memory: everything written before it stays,
    /// and only the samples of the open window are gone.
    #[tokio::test]
    async fn a_kill_loses_only_the_samples_of_the_open_window() {
        let temp = TempStore::open().await;
        let sink = StoreMetricSink::new(temp.store.metrics());
        record_flushed(&sink, vec![sample(&cpu(), 1.0, 1_000)]).await;
        sink.record(vec![sample(&cpu(), 2.0, 2_000)]).await.unwrap();
        drop(sink);

        let restarted = StoreMetricSink::new(temp.store.metrics());
        assert_eq!(temp.sample_values(&cpu().series_name()), [1.0]);
        assert_eq!(
            values(restarted.history(&cpu(), whole_range()).await.unwrap()),
            [(1_000, 1.0)]
        );
    }

    /// `count` cpu samples valued and timed from `first` on.
    fn cpu_tick(first: i64, count: usize) -> Vec<MetricSample> {
        (first..first + count as i64)
            .map(|i| sample(&cpu(), i as f64, i))
            .collect()
    }

    /// Blocks the store's writer thread until the returned sender is sent
    /// to or dropped, as a VACUUM would.
    async fn stall_writer(temp: &TempStore) -> std::sync::mpsc::Sender<()> {
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let writer = temp.store.writer().clone();
        tokio::spawn(async move {
            writer
                .submit(move |_tx| {
                    let _ = entered_tx.send(());
                    let _ = release_rx.recv_timeout(Duration::from_secs(30));
                    Ok(())
                })
                .await
        });
        entered_rx.await.expect("writer stalled");
        release_tx
    }

    async fn until(mut done: impl FnMut() -> bool) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while !done() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("condition reached");
    }

    #[tokio::test]
    async fn a_tick_that_fills_the_queue_starts_a_write_without_the_timer() {
        let temp = TempStore::open().await;
        let sink = StoreMetricSink::new(temp.store.metrics()).with_flush_interval(NEVER);
        sink.record(cpu_tick(1_000, MAX_PENDING_SAMPLES))
            .await
            .unwrap();
        until(|| temp.sample_values(&cpu().series_name()).len() == MAX_PENDING_SAMPLES).await;
    }

    /// A stalled writer must not hold up `record`, which the collector
    /// awaits before publishing its live snapshot, and the samples it keeps
    /// meanwhile stay bounded.
    #[tokio::test]
    async fn a_stalled_store_neither_blocks_record_nor_grows_the_queue_unbounded() {
        let temp = TempStore::open().await;
        let sink = StoreMetricSink::new(temp.store.metrics()).with_flush_interval(NEVER);
        let release = stall_writer(&temp).await;

        let quick = Duration::from_secs(5);
        tokio::time::timeout(quick, sink.record(cpu_tick(1_000, MAX_PENDING_SAMPLES)))
            .await
            .expect("a full queue does not wait for the store")
            .unwrap();
        until(|| sink.core.pending.lock().in_flight.is_some()).await;

        let next = 1_000 + MAX_PENDING_SAMPLES as i64;
        let err = tokio::time::timeout(quick, sink.record(cpu_tick(next, MAX_HELD_SAMPLES + 10)))
            .await
            .expect("an overfull queue does not wait for the store")
            .expect_err("dropped samples fail the tick");
        assert!(err.0.contains("dropped the 10 oldest"), "{err}");
        assert_eq!(sink.core.pending.lock().samples.len(), MAX_HELD_SAMPLES);

        release.send(()).unwrap();
        sink.flusher().flush().await.unwrap();
        let stored = temp.sample_values(&cpu().series_name());
        assert_eq!(stored.len(), MAX_PENDING_SAMPLES + MAX_HELD_SAMPLES);
        assert!(
            !stored.contains(&(next as f64)),
            "the oldest waiting sample was dropped"
        );
        sink.record(cpu_tick(0, 1))
            .await
            .expect("a tick after the backlog committed succeeds");
    }

    #[tokio::test]
    async fn the_rollup_hold_follows_the_oldest_sample_until_it_commits() {
        let temp = TempStore::open().await;
        let hold = RollupHold::new();
        let sink = StoreMetricSink::new(temp.store.metrics())
            .with_flush_interval(NEVER)
            .with_rollup_hold(hold.clone());
        assert_eq!(hold.oldest(), None);
        sink.record(vec![
            sample(&cpu(), 1.0, 5_000),
            sample(&disk(), 1.0, 3_000),
        ])
        .await
        .unwrap();
        assert_eq!(hold.oldest(), Some(3_000));

        let release = stall_writer(&temp).await;
        let flush = tokio::spawn({
            let flusher = sink.flusher();
            async move { flusher.flush().await }
        });
        until(|| sink.core.pending.lock().in_flight.is_some()).await;
        sink.record(vec![sample(&cpu(), 2.0, 9_000)]).await.unwrap();
        assert_eq!(
            hold.oldest(),
            Some(3_000),
            "a batch being written still holds the rollup"
        );

        release.send(()).unwrap();
        flush.await.unwrap().unwrap();
        assert_eq!(hold.oldest(), Some(9_000));
        sink.flusher().flush().await.unwrap();
        assert_eq!(hold.oldest(), None);
    }

    #[tokio::test]
    async fn a_bad_timestamp_fails_its_tick_and_queues_none_of_it() {
        let temp = TempStore::open().await;
        let sink = StoreMetricSink::new(temp.store.metrics());
        sink.record(vec![
            sample(&cpu(), 1.0, i64::MAX),
            sample(&disk(), 1.0, 1_000),
        ])
        .await
        .expect_err("an unrepresentable timestamp fails the tick");
        record_flushed(&sink, vec![sample(&cpu(), 2.0, 2_000)]).await;
        assert!(temp.sample_values(&disk().series_name()).is_empty());
        assert_eq!(temp.sample_values(&cpu().series_name()), [2.0]);
    }

    #[test]
    fn waiting_points_replace_stored_ones_and_stay_within_max_points() {
        let point = |ts_unix_ms, value| Point { ts_unix_ms, value };
        let stored = vec![point(1, 1.0), point(2, 2.0), point(3, 3.0)];
        let pending = BTreeMap::from([(3, 30.0), (4, 4.0)]);
        assert_eq!(
            PendingMerge::points(stored.clone(), pending.clone(), 10),
            vec![point(1, 1.0), point(2, 2.0), point(3, 30.0), point(4, 4.0)]
        );
        let capped = PendingMerge::points(stored.clone(), pending, 3);
        assert_eq!(capped.len(), 3);
        assert_eq!(capped.first(), Some(&point(1, 1.0)));
        assert_eq!(capped.last(), Some(&point(4, 4.0)));
        assert_eq!(
            PendingMerge::points(stored.clone(), BTreeMap::new(), 2),
            stored
        );
    }

    #[tokio::test]
    async fn lists_series_and_reads_history_across_sink_restarts() {
        let temp = TempStore::open().await;
        let first = StoreMetricSink::new(temp.store.metrics());
        record_flushed(
            &first,
            vec![sample(&cpu(), 10.0, 1_000), sample(&disk(), 5.5, 1_000)],
        )
        .await;
        let restarted = StoreMetricSink::new(temp.store.metrics());
        record_flushed(&restarted, vec![sample(&cpu(), 20.0, 2_000)]).await;

        assert_eq!(
            restarted.list_series().await.unwrap(),
            vec![
                SeriesDescriptor {
                    key: cpu(),
                    unit: "percent".into()
                },
                SeriesDescriptor {
                    key: disk(),
                    unit: ResourceMetric::DiskReadBps.unit().into()
                },
            ],
            "a restarted sink reuses the series row"
        );
        let query = HistoryQuery::new(TimeRange::new(0, 10_000), 0);
        let point = |ts_unix_ms, value| SeriesPoint { ts_unix_ms, value };
        assert_eq!(
            restarted.history(&cpu(), query).await.unwrap(),
            vec![point(1_000, 10.0), point(2_000, 20.0)]
        );
        assert_eq!(
            restarted.history(&disk(), query).await.unwrap(),
            vec![point(1_000, 5.5)]
        );
        let unknown = SeriesKey::new(ResourceMetric::GpuUtilPct, None);
        assert!(restarted.history(&unknown, query).await.unwrap().is_empty());
        assert!(restarted.list_series().await.unwrap().len() == 2);
    }

    #[tokio::test]
    async fn temperature_series_persist_and_list_under_stable_names() {
        let temp = TempStore::open().await;
        let zone = SeriesKey::new(
            ResourceMetric::TemperatureCelsius,
            Some("Thermal zone (board)".into()),
        );
        let gpu = SeriesKey::new(ResourceMetric::TemperatureCelsius, Some("GPU 0".into()));
        let first = StoreMetricSink::new(temp.store.metrics());
        record_flushed(
            &first,
            vec![sample(&zone, 40.0, 1_000), sample(&gpu, 61.0, 1_000)],
        )
        .await;
        let restarted = StoreMetricSink::new(temp.store.metrics());
        record_flushed(&restarted, vec![sample(&zone, 41.0, 2_000)]).await;

        assert_eq!(
            temp.sample_values("resources.sensor.temperature_c[Thermal zone (board)]"),
            [40.0, 41.0]
        );
        assert_eq!(
            temp.sample_values("resources.sensor.temperature_c[GPU 0]"),
            [61.0]
        );
        let mut listed: Vec<_> = restarted
            .list_series()
            .await
            .unwrap()
            .into_iter()
            .map(|d| d.key)
            .collect();
        listed.sort_by_key(|k| k.instance.clone());
        assert_eq!(listed, vec![gpu, zone]);
    }

    #[tokio::test]
    async fn a_cached_series_pruned_by_retention_is_re_created_on_the_next_write() {
        let temp = TempStore::open().await;
        let sink = StoreMetricSink::new(temp.store.metrics());
        record_flushed(
            &sink,
            vec![sample(&cpu(), 10.0, 1_000), sample(&disk(), 1.0, 1_000)],
        )
        .await;
        let cached = sink.core.series_ids.lock()[&disk()];

        temp.store
            .writer()
            .submit(move |tx| {
                tx.execute("DELETE FROM samples_raw WHERE series_id = ?1", [cached])?;
                Ok(())
            })
            .await
            .unwrap();
        let mut job = uplink_store::retention::RetentionJob::new(temp.store.config());
        job.orphan_series_grace = time::Duration::ZERO;
        let pruned = job
            .prune_orphan_series(
                temp.store.writer(),
                uplink_core::time::now() + time::Duration::seconds(1),
            )
            .await
            .unwrap();
        assert_eq!(pruned, 1);
        assert_eq!(sink.list_series().await.unwrap().len(), 1);

        sink.record(vec![
            sample(&cpu(), 20.0, 2_000),
            sample(&disk(), 2.0, 2_000),
        ])
        .await
        .unwrap();
        sink.flusher()
            .flush()
            .await
            .expect("a stale cached id is re-created, not a failed write");

        assert_ne!(sink.core.series_ids.lock()[&disk()], cached);
        assert_eq!(temp.sample_values(&disk().series_name()), [2.0]);
        assert_eq!(temp.sample_values(&cpu().series_name()), [10.0, 20.0]);
        assert_eq!(sink.list_series().await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn app_usage_round_trips_through_the_sink_and_needs_its_repo() {
        use std::sync::Arc;
        use uplink_collectors::resources::common::process_usage::{UsageApp, UsageRow};
        use uplink_collectors::resources::common::{AppKey, AppKind};

        let temp = TempStore::open().await;
        let app = Arc::new(AppKey::derive(
            "work",
            AppKind::App,
            Some("/opt/work".into()),
            None,
            None,
        ));
        let tick = |ts, value| UsageTickRows {
            ts_unix_ms: ts,
            rows: vec![
                UsageRow {
                    metric: CollectedMetric::Cpu,
                    app: UsageApp::App(app.clone()),
                    value,
                },
                UsageRow {
                    metric: CollectedMetric::Cpu,
                    app: UsageApp::Other,
                    value: 1.0,
                },
                UsageRow {
                    metric: CollectedMetric::Cpu,
                    app: UsageApp::Total,
                    value: value + 1.0,
                },
            ],
        };
        let query = ProcessHistoryQuery {
            metric: UsageMetric::Cpu,
            range: uplink_proto::query::TimeRange::new(0, 60_000),
            max_buckets: 10,
            top: 5,
        };

        let bare = StoreMetricSink::new(temp.store.metrics());
        assert!(bare.record_process_usage(tick(10_000, 4.0)).await.is_err());
        assert!(bare.process_history(query).await.is_err());

        let sink = StoreMetricSink::new(temp.store.metrics())
            .with_process_usage(temp.store.process_usage());
        sink.record_process_usage(tick(10_000, 4.0)).await.unwrap();
        sink.record_process_usage(tick(20_000, 2.0)).await.unwrap();
        let history = sink.process_history(query).await.unwrap();
        assert_eq!(history.apps.len(), 1);
        let work = &history.apps[0];
        assert_eq!((work.label.as_str(), work.kind.as_str()), ("work", "app"));
        assert_eq!(work.peak, 4.0);
        assert_eq!(work.average, 3.0);
        assert_eq!(history.buckets.len(), history.total.len());
    }

    #[tokio::test]
    async fn network_history_reads_the_network_repo_not_process_usage() {
        use std::net::{IpAddr, Ipv4Addr};
        use uplink_store::repos::network::{FlowKey, FlowRow};

        let temp = TempStore::open().await;
        let identity = uplink_core::identity::AppIdentity::new(
            "/usr/bin/curl",
            None,
            None,
            uplink_core::time::now(),
        );
        temp.store.app_identities().upsert(&identity).await.unwrap();
        temp.store
            .network()
            .accumulate(vec![FlowRow {
                key: FlowKey {
                    app_identity_id: identity.id.clone(),
                    bucket_start_unix_ms: 0,
                    proto: "tcp".into(),
                    remote_ip: Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))),
                    remote_port: Some(443),
                },
                remote_host: None,
                remote_host_source: None,
                bytes_sent: Some(6_000),
                bytes_recv: Some(12_000),
                connection_count: 1,
                enrichment: None,
            }])
            .await
            .unwrap();
        let query = ProcessHistoryQuery {
            metric: UsageMetric::Network,
            range: uplink_proto::query::TimeRange::new(0, 60_000),
            max_buckets: 10,
            top: 5,
        };

        let without = StoreMetricSink::new(temp.store.metrics())
            .with_process_usage(temp.store.process_usage());
        assert!(
            without.process_history(query).await.is_err(),
            "no network repo, and process usage must not answer"
        );

        let sink = StoreMetricSink::new(temp.store.metrics())
            .with_process_usage(temp.store.process_usage())
            .with_network(temp.store.network());
        let history = sink.process_history(query).await.unwrap();
        assert_eq!(history.metric, UsageMetric::Network);
        assert_eq!(history.apps.len(), 1);
        let curl = &history.apps[0];
        assert_eq!(curl.label, "curl");
        assert_eq!(curl.values, vec![Some(300.0)]);
        assert_eq!(history.total, vec![Some(300.0)]);
    }

    #[test]
    fn series_names_parse_back_to_keys() {
        for key in [cpu(), disk()] {
            assert_eq!(SeriesName::parse(&key.series_name()).unwrap(), key);
        }
        for bad in [
            "cpu.total_pct",
            "resources.cpu.bogus",
            "resources.disk.read_bps[x",
        ] {
            assert!(SeriesName::parse(bad).is_err(), "{bad}");
        }
    }
}
