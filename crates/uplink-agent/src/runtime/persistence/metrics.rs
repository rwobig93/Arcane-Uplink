//! [`MetricSink`] over `MetricsRepo`: resource samples persist to
//! `samples_raw`; listing and history read `series_metadata` without writing.

use std::collections::HashMap;

use async_trait::async_trait;
use parking_lot::Mutex;
use uplink_collectors::error::PersistError;
use uplink_collectors::resources::common::{MetricSample, MetricSink};
use uplink_proto::query::{HistoryQuery, SeriesPoint};
use uplink_proto::resources::{ResourceMetric, SeriesDescriptor, SeriesKey, PILLAR};
use uplink_store::repos::metrics::{MetricsRepo, Sample};

use super::labels::StoreLabel;
use super::{ConcurrentWrites, StoreBridge};

const SERIES_KIND: &str = "gauge";

pub struct StoreMetricSink {
    repo: MetricsRepo,
    /// `series_name -> series_metadata.id`, filled on first write.
    series_ids: Mutex<HashMap<String, i64>>,
}

impl StoreMetricSink {
    pub fn new(repo: MetricsRepo) -> Self {
        Self {
            repo,
            series_ids: Mutex::new(HashMap::new()),
        }
    }

    /// Creates `series_metadata` rows for series not seen by this process yet.
    async fn ensure_series(&self, samples: &[MetricSample]) -> Result<(), PersistError> {
        let missing: HashMap<String, String> = {
            let known = self.series_ids.lock();
            samples
                .iter()
                .map(|sample| (sample.key.series_name(), sample.key.metric.unit()))
                .filter(|(name, _)| !known.contains_key(name))
                .map(|(name, unit)| (name, unit.to_string()))
                .collect()
        };
        let mut writes = ConcurrentWrites::default();
        for (name, unit) in missing {
            let repo = self.repo.clone();
            writes.spawn(async move {
                let id = repo
                    .upsert_series(
                        PILLAR,
                        None,
                        name.clone(),
                        SERIES_KIND,
                        Some(unit),
                        uplink_core::time::now(),
                    )
                    .await?;
                Ok((name, id))
            });
        }
        let created = writes.finish().await?;
        self.series_ids.lock().extend(created);
        Ok(())
    }

    /// Store rows for `samples`, which must all have cached series ids.
    fn rows(&self, samples: &[MetricSample]) -> Result<Vec<Sample>, PersistError> {
        let ids = self.series_ids.lock();
        samples
            .iter()
            .map(|sample| {
                let name = sample.key.series_name();
                let series_id = *ids
                    .get(&name)
                    .ok_or_else(|| PersistError(format!("series '{name}' has no id")))?;
                Ok(Sample {
                    series_id,
                    ts: StoreBridge::timestamp(sample.ts_unix_ms)?,
                    value: sample.value,
                })
            })
            .collect()
    }

    /// Drops cached ids the store no longer has. Matching on the id leaves
    /// an entry a concurrent tick already re-registered alone.
    fn forget(&self, missing: &[i64]) {
        self.series_ids.lock().retain(|_, id| !missing.contains(id));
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
    /// Persists the whole tick as one store write: every sample commits or
    /// none do, the call returns once they have (or with the failure), and
    /// samples keep their input order, so a later sample for the same series
    /// and timestamp wins. Every sample is resolved before anything is
    /// written, so a bad sample fails the tick without a partial write.
    ///
    /// Retention prunes series left without data, so a cached id can go
    /// stale. The store reports stale ids and writes nothing rather than
    /// failing, so the tick forgets them, registers the series again and
    /// retries as one write. Invalidating on the write keeps every check on
    /// the single writer, ordered against the prune, instead of the
    /// retention scheduler having to reach into this cache. A re-registered
    /// series is inside retention's grace window, so one retry suffices.
    async fn record(&self, samples: Vec<MetricSample>) -> Result<(), PersistError> {
        let mut missing = Vec::new();
        for _ in 0..2 {
            self.ensure_series(&samples).await?;
            let write = self
                .repo
                .insert_samples(self.rows(&samples)?)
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

    async fn list_series(&self) -> Result<Vec<SeriesDescriptor>, PersistError> {
        self.repo
            .list_series(PILLAR)
            .map_err(StoreBridge::error)?
            .into_iter()
            .filter(|row| row.app_identity_id.is_none())
            .map(|row| {
                let key = SeriesName::parse(&row.series_name)?;
                let unit = row.unit.unwrap_or_else(|| key.metric.unit().to_string());
                Ok(SeriesDescriptor { key, unit })
            })
            .collect()
    }

    async fn history(
        &self,
        key: &SeriesKey,
        query: HistoryQuery,
    ) -> Result<Vec<SeriesPoint>, PersistError> {
        let id = self
            .repo
            .find_series(PILLAR, None, &key.series_name())
            .map_err(StoreBridge::error)?;
        let Some(id) = id else {
            return Ok(Vec::new());
        };
        let points = self
            .repo
            .query_series(
                id,
                StoreBridge::range(query.range),
                query.effective_max_points() as usize,
            )
            .map_err(StoreBridge::error)?;
        Ok(StoreBridge::points(points))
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

    #[tokio::test]
    async fn samples_persist_to_raw_series() {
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

        assert_eq!(temp.sample_values("resources.cpu.total_pct"), [10.0, 20.0]);
        assert_eq!(temp.sample_values("resources.memory.used_bytes"), [1.0]);
    }

    #[tokio::test]
    async fn lists_series_and_reads_history_across_sink_restarts() {
        let temp = TempStore::open().await;
        let first = StoreMetricSink::new(temp.store.metrics());
        first
            .record(vec![
                sample(&cpu(), 10.0, 1_000),
                sample(&disk(), 5.5, 1_000),
            ])
            .await
            .unwrap();
        let restarted = StoreMetricSink::new(temp.store.metrics());
        restarted
            .record(vec![sample(&cpu(), 20.0, 2_000)])
            .await
            .unwrap();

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
        first
            .record(vec![sample(&zone, 40.0, 1_000), sample(&gpu, 61.0, 1_000)])
            .await
            .unwrap();
        let restarted = StoreMetricSink::new(temp.store.metrics());
        restarted
            .record(vec![sample(&zone, 41.0, 2_000)])
            .await
            .unwrap();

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
        sink.record(vec![
            sample(&cpu(), 10.0, 1_000),
            sample(&disk(), 1.0, 1_000),
        ])
        .await
        .unwrap();
        let cached = sink.series_ids.lock()[&disk().series_name()];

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
        .expect("a stale cached id is re-created, not a failed tick");

        assert_ne!(sink.series_ids.lock()[&disk().series_name()], cached);
        assert_eq!(temp.sample_values(&disk().series_name()), [2.0]);
        assert_eq!(temp.sample_values(&cpu().series_name()), [10.0, 20.0]);
        assert_eq!(sink.list_series().await.unwrap().len(), 2);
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
