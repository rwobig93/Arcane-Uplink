//! Per-app CPU, memory and I/O usage history: the top apps plus `Other` and
//! `Total` per bucket in `process_usage_10s`, `process_usage_1m` and
//! `process_usage_1h`, rolled up like the system series and answered as
//! bucketed top-N series for any History range.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use rusqlite::{params, OptionalExtension, Transaction};
use uplink_core::time::Timestamp;

use crate::error::StoreError;
use crate::pool::ReaderPool;
use crate::query::{Resolution, TimeRange};
use crate::timeutil::to_unix_ms;
use crate::writer::StoreWriter;

/// Apps stored per metric and bucket besides `Other` and `Total`.
pub const TOP_APPS: usize = 10;

/// `app_key` of the reserved row holding the usage outside the top apps.
pub const OTHER_APP_KEY: &str = "__other";

/// `app_key` of the reserved row holding the machine-wide total.
pub const TOTAL_APP_KEY: &str = "__total";

const OTHER_APP_ID: i64 = 1;
const TOTAL_APP_ID: i64 = 2;

pub(crate) const TEN_SECONDS_MS: i64 = 10_000;
pub(crate) const MINUTE_MS: i64 = 60_000;
pub(crate) const HOUR_MS: i64 = 3_600_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum UsageMetric {
    /// Percent of the whole machine.
    Cpu,
    /// Bytes resident.
    Memory,
    /// Bytes per second read plus written.
    Io,
    /// Percent of adapter time.
    Gpu,
    /// Dedicated GPU bytes.
    GpuMemory,
}

impl UsageMetric {
    pub const ALL: [Self; 5] = [
        Self::Cpu,
        Self::Memory,
        Self::Io,
        Self::Gpu,
        Self::GpuMemory,
    ];

    pub fn id(self) -> i64 {
        match self {
            Self::Cpu => 0,
            Self::Memory => 1,
            Self::Io => 2,
            // The network metric is answered from the flow store and takes no id here.
            Self::Gpu => 3,
            Self::GpuMemory => 4,
        }
    }

    pub fn from_id(id: i64) -> Option<Self> {
        Self::ALL.into_iter().find(|metric| metric.id() == id)
    }
}

/// A named app as stored in `process_apps`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessApp {
    pub key: String,
    pub label: String,
    pub kind: String,
    pub exe_path: Option<String>,
    pub service: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsageSubject {
    App(ProcessApp),
    Other,
    Total,
}

/// One value of one tick for [`ProcessUsageRepo::record_tick`].
#[derive(Debug, Clone, PartialEq)]
pub struct UsageSample {
    pub metric: UsageMetric,
    pub subject: UsageSubject,
    pub value: f64,
}

/// One app's values across the buckets of a [`UsageSeries`].
#[derive(Debug, Clone, PartialEq)]
pub struct UsageSeriesApp {
    pub app: ProcessApp,
    pub values: Vec<Option<f64>>,
}

/// Bucketed top-N usage; every value vector has one entry per bucket and
/// `None` marks a bucket with no data.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageSeries {
    pub metric: UsageMetric,
    pub step_ms: i64,
    pub bucket_starts: Vec<i64>,
    pub apps: Vec<UsageSeriesApp>,
    pub other: Vec<Option<f64>>,
    pub total: Vec<Option<f64>>,
}

#[derive(Clone)]
pub struct ProcessUsageRepo {
    pub(crate) writer: StoreWriter,
    pub(crate) pool: ReaderPool,
}

impl ProcessUsageRepo {
    /// Stores one tick: registers (or refreshes) its apps and writes its
    /// values into the 10 s bucket containing `ts`.
    pub async fn record_tick(
        &self,
        ts: Timestamp,
        samples: Vec<UsageSample>,
    ) -> Result<(), StoreError> {
        let ts_ms = to_unix_ms(ts);
        let bucket = ts_ms - ts_ms.rem_euclid(TEN_SECONDS_MS);
        self.writer
            .submit_rows(samples.len().max(1), move |tx| {
                let mut ids: HashMap<String, i64> = HashMap::new();
                for sample in &samples {
                    let app_id = match &sample.subject {
                        UsageSubject::Other => OTHER_APP_ID,
                        UsageSubject::Total => TOTAL_APP_ID,
                        UsageSubject::App(app) => match ids.get(&app.key) {
                            Some(id) => *id,
                            None => {
                                let id = upsert_app(tx, app, ts_ms)?;
                                ids.insert(app.key.clone(), id);
                                id
                            }
                        },
                    };
                    tx.prepare_cached(
                        "INSERT OR REPLACE INTO process_usage_10s
                         (metric, bucket_start_unix_ms, app_id, avg_value, max_value)
                         VALUES (?1, ?2, ?3, ?4, ?4)",
                    )?
                    .execute(params![
                        sample.metric.id(),
                        bucket,
                        app_id,
                        sample.value
                    ])?;
                }
                Ok(())
            })
            .await
    }

    /// Computes (or re-computes) the minute bucket starting at
    /// `bucket_start` (floored to the minute) from the 10 s table.
    pub async fn compute_minute_bucket(&self, bucket_start: Timestamp) -> Result<(), StoreError> {
        let start = floor_to(to_unix_ms(bucket_start), MINUTE_MS);
        self.writer
            .submit(move |tx| UsageRollup::minute(tx, start))
            .await
    }

    /// Computes (or re-computes) the hour bucket starting at `bucket_start`
    /// (floored to the hour) from the minute table.
    pub async fn compute_hour_bucket(&self, bucket_start: Timestamp) -> Result<(), StoreError> {
        let start = floor_to(to_unix_ms(bucket_start), HOUR_MS);
        self.writer
            .submit(move |tx| UsageRollup::hour(tx, start))
            .await
    }

    /// The top `top` apps of `range` for `metric` in at most `max_buckets`
    /// buckets. The table follows [`Resolution::for_range`]; the step is
    /// the smallest multiple of its granularity that fits `max_buckets`.
    /// Apps are ranked by their average over the whole range.
    pub fn query(
        &self,
        metric: UsageMetric,
        range: TimeRange,
        max_buckets: usize,
        top: usize,
    ) -> Result<UsageSeries, StoreError> {
        let (table, granularity) = match Resolution::for_range(&range) {
            Resolution::Raw => ("process_usage_10s", TEN_SECONDS_MS),
            Resolution::Rollup1m => ("process_usage_1m", MINUTE_MS),
            Resolution::Rollup1h => ("process_usage_1h", HOUR_MS),
        };
        let start = range.start_unix_ms();
        let end = range.end_unix_ms().max(start + 1);
        let max_buckets = max_buckets.max(1) as i64;
        let (step, first) = BucketGrid::fit(start, end, granularity, max_buckets);
        let count = ((end - first + step - 1) / step).max(1) as usize;

        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(&format!(
            "SELECT bucket_start_unix_ms, app_id, avg_value FROM {table}
             WHERE metric = ?1 AND bucket_start_unix_ms >= ?2 AND bucket_start_unix_ms < ?3"
        ))?;
        let rows = stmt
            .query_map(params![metric.id(), first, end], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, f64>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        // Per step bucket: how many finer buckets had data, and each app's
        // summed averages; an app absent from a finer bucket counts as 0.
        let mut present: Vec<BTreeSet<i64>> = vec![BTreeSet::new(); count];
        let mut sums: BTreeMap<i64, Vec<f64>> = BTreeMap::new();
        for (bucket, app_id, avg) in &rows {
            let idx = ((bucket - first) / step) as usize;
            if idx >= count {
                continue;
            }
            present[idx].insert(*bucket);
            sums.entry(*app_id).or_insert_with(|| vec![0.0; count])[idx] += avg;
        }
        let counts: Vec<usize> = present.iter().map(BTreeSet::len).collect();
        let mean = |app_id: i64, idx: usize| -> Option<f64> {
            if counts[idx] == 0 {
                return None;
            }
            let sum = sums.get(&app_id).map_or(0.0, |values| values[idx]);
            Some(sum / counts[idx] as f64)
        };

        let mut ranked: Vec<(i64, f64)> = sums
            .iter()
            .filter(|(id, _)| **id != OTHER_APP_ID && **id != TOTAL_APP_ID)
            .map(|(id, values)| (*id, values.iter().sum::<f64>()))
            .filter(|(_, sum)| *sum > 0.0)
            .collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        ranked.truncate(top);

        let total: Vec<Option<f64>> = (0..count).map(|idx| mean(TOTAL_APP_ID, idx)).collect();
        let mut apps = Vec::with_capacity(ranked.len());
        let mut shown = vec![0.0; count];
        for (app_id, _) in &ranked {
            let values: Vec<Option<f64>> = (0..count).map(|idx| mean(*app_id, idx)).collect();
            for (idx, value) in values.iter().enumerate() {
                shown[idx] += value.unwrap_or(0.0);
            }
            if let Some(app) = load_app(&conn, *app_id)? {
                apps.push(UsageSeriesApp { app, values });
            }
        }
        let other = total
            .iter()
            .zip(&shown)
            .map(|(total, shown)| total.map(|total| (total - shown).max(0.0)))
            .collect();

        Ok(UsageSeries {
            metric,
            step_ms: step,
            bucket_starts: (0..count as i64).map(|idx| first + idx * step).collect(),
            apps,
            other,
            total,
        })
    }
}

/// Alignment of query buckets to a multiple of a table's granularity.
pub(crate) struct BucketGrid;

impl BucketGrid {
    /// `(step, first bucket start)` giving at most `max_buckets` buckets over
    /// `[start, end)`.
    pub(crate) fn fit(start: i64, end: i64, granularity: i64, max_buckets: i64) -> (i64, i64) {
        let mut multiple = ((end - start + granularity - 1) / granularity / max_buckets).max(1);
        loop {
            let step = granularity * multiple;
            let first = floor_to(start, step);
            if (end - first + step - 1) / step <= max_buckets {
                return (step, first);
            }
            multiple += 1;
        }
    }
}

pub(crate) fn floor_to(ms: i64, bucket_ms: i64) -> i64 {
    ms - ms.rem_euclid(bucket_ms)
}

fn upsert_app(tx: &Transaction<'_>, app: &ProcessApp, seen_ms: i64) -> rusqlite::Result<i64> {
    tx.query_row(
        "INSERT INTO process_apps (app_key, label, kind, exe_path, service, last_seen_unix_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(app_key) DO UPDATE SET
            label = excluded.label,
            kind = excluded.kind,
            exe_path = excluded.exe_path,
            service = excluded.service,
            last_seen_unix_ms = excluded.last_seen_unix_ms
         RETURNING id",
        params![
            app.key,
            app.label,
            app.kind,
            app.exe_path,
            app.service,
            seen_ms
        ],
        |row| row.get(0),
    )
}

fn load_app(conn: &rusqlite::Connection, id: i64) -> Result<Option<ProcessApp>, StoreError> {
    conn.query_row(
        "SELECT app_key, label, kind, exe_path, service FROM process_apps WHERE id = ?1",
        params![id],
        |row| {
            Ok(ProcessApp {
                key: row.get(0)?,
                label: row.get(1)?,
                kind: row.get(2)?,
                exe_path: row.get(3)?,
                service: row.get(4)?,
            })
        },
    )
    .optional()
    .map_err(StoreError::from)
}

/// Every [`UsageMetric::id`], so a statement over all metrics seeks the
/// primary key (which leads with `metric`) instead of scanning the table.
const METRIC_IDS_SQL: &str = "0, 1, 2, 3, 4";

/// Finer rows of every metric in `[?1, ?2)`.
fn roll_select_sql(from: &str) -> String {
    format!(
        "SELECT metric, bucket_start_unix_ms, app_id, avg_value, max_value FROM {from}
         WHERE metric IN ({METRIC_IDS_SQL}) AND bucket_start_unix_ms >= ?1 AND bucket_start_unix_ms < ?2"
    )
}

/// Every metric's rows of the bucket starting at `?1`.
fn roll_delete_sql(to: &str) -> String {
    format!("DELETE FROM {to} WHERE metric IN ({METRIC_IDS_SQL}) AND bucket_start_unix_ms = ?1")
}

/// First bucket of metric `?3` in `[?1, ?2)`.
fn first_bucket_sql(table: &str) -> String {
    format!(
        "SELECT bucket_start_unix_ms FROM {table}
         WHERE metric = ?3 AND bucket_start_unix_ms >= ?1 AND bucket_start_unix_ms < ?2
         ORDER BY bucket_start_unix_ms LIMIT 1"
    )
}

/// Rollups of the usage tables, run inside the writer transaction of the
/// system rollups.
pub(crate) struct UsageRollup;

impl UsageRollup {
    pub(crate) fn minute(tx: &Transaction<'_>, start_ms: i64) -> rusqlite::Result<()> {
        Self::roll(
            tx,
            "process_usage_10s",
            "process_usage_1m",
            start_ms,
            start_ms + MINUTE_MS,
        )
    }

    pub(crate) fn hour(tx: &Transaction<'_>, start_ms: i64) -> rusqlite::Result<()> {
        Self::roll(
            tx,
            "process_usage_1m",
            "process_usage_1h",
            start_ms,
            start_ms + HOUR_MS,
        )
    }

    /// Start of the first 10 s bucket in `[from_ms, to_ms)`, if any.
    pub(crate) fn first_minute_source(
        tx: &Transaction<'_>,
        from_ms: i64,
        to_ms: i64,
    ) -> rusqlite::Result<Option<i64>> {
        Self::first_bucket(tx, "process_usage_10s", from_ms, to_ms)
    }

    /// Start of the first minute bucket in `[from_ms, to_ms)`, if any.
    pub(crate) fn first_hour_source(
        tx: &Transaction<'_>,
        from_ms: i64,
        to_ms: i64,
    ) -> rusqlite::Result<Option<i64>> {
        Self::first_bucket(tx, "process_usage_1m", from_ms, to_ms)
    }

    /// One primary-key seek per metric, so a wide range costs no more than a
    /// narrow one.
    fn first_bucket(
        tx: &Transaction<'_>,
        table: &str,
        from_ms: i64,
        to_ms: i64,
    ) -> rusqlite::Result<Option<i64>> {
        let mut stmt = tx.prepare_cached(&first_bucket_sql(table))?;
        let mut first: Option<i64> = None;
        for metric in UsageMetric::ALL {
            let bucket: Option<i64> = stmt
                .query_row(params![from_ms, to_ms, metric.id()], |row| row.get(0))
                .optional()?;
            first = match (first, bucket) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
        }
        Ok(first)
    }

    /// Replaces the `to` bucket at `start_ms` with the top apps of the finer
    /// rows in `[start_ms, end_ms)`, `Other` and `Total`. An app missing from
    /// a finer bucket counts as 0 there, so its usage never inflates; the
    /// divisor is the number of finer buckets that hold any data. A bucket
    /// whose finer rows are all gone (already expired) is left as it is.
    fn roll(
        tx: &Transaction<'_>,
        from: &str,
        to: &str,
        start_ms: i64,
        end_ms: i64,
    ) -> rusqlite::Result<()> {
        #[derive(Default)]
        struct Totals {
            buckets: BTreeSet<i64>,
            apps: BTreeMap<i64, (f64, f64)>,
        }
        let mut per_metric: BTreeMap<i64, Totals> = BTreeMap::new();
        {
            let mut stmt = tx.prepare_cached(&roll_select_sql(from))?;
            let rows = stmt.query_map(params![start_ms, end_ms], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, f64>(3)?,
                    row.get::<_, f64>(4)?,
                ))
            })?;
            for row in rows {
                let (metric, bucket, app_id, avg, max) = row?;
                let totals = per_metric.entry(metric).or_default();
                totals.buckets.insert(bucket);
                let entry = totals.apps.entry(app_id).or_insert((0.0, f64::MIN));
                entry.0 += avg;
                entry.1 = entry.1.max(max);
            }
        }

        if per_metric.is_empty() {
            return Ok(());
        }
        tx.prepare_cached(&roll_delete_sql(to))?
            .execute(params![start_ms])?;

        let mut insert = tx.prepare_cached(&format!(
            "INSERT INTO {to} (metric, bucket_start_unix_ms, app_id, avg_value, max_value)
             VALUES (?1, ?2, ?3, ?4, ?5)"
        ))?;
        for (metric, totals) in per_metric {
            let divisor = totals.buckets.len().max(1) as f64;
            let (total_sum, total_max) = totals
                .apps
                .get(&TOTAL_APP_ID)
                .copied()
                .unwrap_or((0.0, 0.0));
            let mut ranked: Vec<(i64, f64, f64)> = totals
                .apps
                .iter()
                .filter(|(id, _)| **id != OTHER_APP_ID && **id != TOTAL_APP_ID)
                .map(|(id, (sum, max))| (*id, sum / divisor, *max))
                .filter(|(_, avg, _)| *avg > 0.0)
                .collect();
            ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
            ranked.truncate(TOP_APPS);

            let total_avg = total_sum / divisor;
            let shown_avg: f64 = ranked.iter().map(|(_, avg, _)| avg).sum();
            let shown_max: f64 = ranked.iter().map(|(_, _, max)| max).sum();
            let other_avg = (total_avg - shown_avg).max(0.0);
            let other_max = (total_max - shown_max).max(other_avg);
            for (app_id, avg, max) in ranked {
                insert.execute(params![metric, start_ms, app_id, avg, max])?;
            }
            insert.execute(params![
                metric,
                start_ms,
                OTHER_APP_ID,
                other_avg,
                other_max
            ])?;
            insert.execute(params![
                metric,
                start_ms,
                TOTAL_APP_ID,
                total_avg,
                total_max
            ])?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::open_test_store;
    use crate::timeutil::from_unix_ms;

    const BASE: i64 = 1_700_000_040_000; // minute aligned, hour offset 14 min

    fn app(key: &str) -> ProcessApp {
        ProcessApp {
            key: key.into(),
            label: key.to_uppercase(),
            kind: "app".into(),
            exe_path: Some(format!("/bin/{key}")),
            service: None,
        }
    }

    fn sample(metric: UsageMetric, subject: UsageSubject, value: f64) -> UsageSample {
        UsageSample {
            metric,
            subject,
            value,
        }
    }

    /// Records Total plus one sample per `(app, value)` for CPU and Other as
    /// the remainder.
    async fn tick(repo: &ProcessUsageRepo, ts_ms: i64, apps: &[(&str, f64)], total: f64) {
        let mut samples: Vec<_> = apps
            .iter()
            .map(|(key, value)| sample(UsageMetric::Cpu, UsageSubject::App(app(key)), *value))
            .collect();
        let shown: f64 = apps.iter().map(|(_, v)| v).sum();
        samples.push(sample(UsageMetric::Cpu, UsageSubject::Other, total - shown));
        samples.push(sample(UsageMetric::Cpu, UsageSubject::Total, total));
        repo.record_tick(from_unix_ms(ts_ms), samples)
            .await
            .expect("record tick");
    }

    fn rows(store: &crate::Store, table: &str, start: i64) -> BTreeMap<String, (f64, f64)> {
        let conn = store.reader_for_test();
        let mut stmt = conn
            .prepare(&format!(
                "SELECT a.app_key, u.avg_value, u.max_value FROM {table} u
                 JOIN process_apps a ON a.id = u.app_id
                 WHERE u.metric = 0 AND u.bucket_start_unix_ms = ?1"
            ))
            .unwrap();
        stmt.query_map([start], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    #[tokio::test]
    async fn minute_rollup_averages_missing_apps_as_zero() {
        let store = open_test_store().await;
        let repo = store.process_usage();
        for i in 0..6 {
            let a = 10.0 + i as f64;
            let apps: Vec<(&str, f64)> = if i < 3 {
                vec![("a", a), ("b", 6.0)]
            } else {
                vec![("a", a)]
            };
            let total = apps.iter().map(|(_, v)| v).sum::<f64>() + 1.0;
            tick(&repo, BASE + i * 10_000, &apps, total).await;
        }
        repo.compute_minute_bucket(from_unix_ms(BASE))
            .await
            .unwrap();

        let got = rows(&store, "process_usage_1m", BASE);
        assert_eq!(got["a"], (12.5, 15.0));
        assert_eq!(got["b"], (3.0, 6.0));
        let total = got["__total"].0;
        let other = got["__other"].0;
        assert!((12.5 + 3.0 + other - total).abs() < 1e-9);
        assert!((other - 1.0).abs() < 1e-9);
    }

    #[tokio::test]
    async fn rollups_keep_the_top_ten_and_fold_the_rest_into_other() {
        let store = open_test_store().await;
        let repo = store.process_usage();
        let names: Vec<String> = (0..15).map(|i| format!("app{i:02}")).collect();
        let apps: Vec<(&str, f64)> = names
            .iter()
            .enumerate()
            .map(|(i, n)| (n.as_str(), (i + 1) as f64))
            .collect();
        let total: f64 = apps.iter().map(|(_, v)| v).sum();
        tick(&repo, BASE, &apps, total).await;
        repo.compute_minute_bucket(from_unix_ms(BASE))
            .await
            .unwrap();

        let got = rows(&store, "process_usage_1m", BASE);
        assert_eq!(got.len(), TOP_APPS + 2);
        let shown: f64 = got
            .iter()
            .filter(|(k, _)| !k.starts_with("__"))
            .map(|(_, v)| v.0)
            .sum();
        assert!((shown + got["__other"].0 - got["__total"].0).abs() < 1e-9);
        assert_eq!(got["__other"].0, (1..=5).sum::<i32>() as f64);
    }

    #[tokio::test]
    async fn hour_rollup_is_idempotent() {
        let store = open_test_store().await;
        let repo = store.process_usage();
        let hour = floor_to(BASE, HOUR_MS);
        for minute in 0..3 {
            for i in 0..6 {
                let ts = hour + minute * MINUTE_MS + i * 10_000;
                tick(&repo, ts, &[("a", (minute + 1) as f64 * 10.0)], 50.0).await;
            }
            repo.compute_minute_bucket(from_unix_ms(hour + minute * MINUTE_MS))
                .await
                .unwrap();
        }
        repo.compute_hour_bucket(from_unix_ms(hour)).await.unwrap();
        let first = rows(&store, "process_usage_1h", hour);
        repo.compute_hour_bucket(from_unix_ms(hour)).await.unwrap();
        assert_eq!(first, rows(&store, "process_usage_1h", hour));
        assert_eq!(first["a"], (20.0, 30.0));
        let count: i64 = store
            .reader_for_test()
            .query_row("SELECT COUNT(*) FROM process_usage_1h", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count as usize, first.len());
    }

    #[tokio::test]
    async fn a_rerun_after_the_finer_rows_expired_keeps_the_bucket() {
        let store = open_test_store().await;
        let repo = store.process_usage();
        tick(&repo, BASE, &[("a", 4.0)], 5.0).await;
        repo.compute_minute_bucket(from_unix_ms(BASE))
            .await
            .unwrap();
        let rolled = rows(&store, "process_usage_1m", BASE);
        store
            .writer()
            .submit(|tx| {
                tx.execute("DELETE FROM process_usage_10s", [])?;
                Ok(())
            })
            .await
            .unwrap();

        repo.compute_minute_bucket(from_unix_ms(BASE))
            .await
            .unwrap();
        assert_eq!(rows(&store, "process_usage_1m", BASE), rolled);
    }

    #[tokio::test]
    async fn first_source_bucket_is_the_earliest_across_metrics() {
        let store = open_test_store().await;
        let repo = store.process_usage();
        repo.record_tick(
            from_unix_ms(BASE + 30_000),
            vec![sample(UsageMetric::Io, UsageSubject::Total, 1.0)],
        )
        .await
        .unwrap();
        repo.record_tick(
            from_unix_ms(BASE + 50_000),
            vec![sample(UsageMetric::Cpu, UsageSubject::Total, 1.0)],
        )
        .await
        .unwrap();
        let first = store
            .writer()
            .submit_returning(|tx| {
                Ok((
                    UsageRollup::first_minute_source(tx, BASE, BASE + MINUTE_MS)?,
                    UsageRollup::first_minute_source(tx, BASE + 40_000, BASE + MINUTE_MS)?,
                    UsageRollup::first_minute_source(tx, BASE + MINUTE_MS, BASE + HOUR_MS)?,
                ))
            })
            .await
            .unwrap();
        assert_eq!(first, (Some(BASE + 30_000), Some(BASE + 50_000), None));
    }

    #[test]
    fn metric_id_list_covers_every_metric() {
        let ids: Vec<String> = UsageMetric::ALL
            .iter()
            .map(|metric| metric.id().to_string())
            .collect();
        assert_eq!(METRIC_IDS_SQL, ids.join(", "));
    }

    #[tokio::test]
    async fn roll_statements_seek_the_primary_key() {
        let store = open_test_store().await;
        let conn = store.reader_for_test();
        let statements = [
            (roll_select_sql("process_usage_10s"), 2),
            (roll_select_sql("process_usage_1m"), 2),
            (roll_delete_sql("process_usage_1m"), 1),
            (roll_delete_sql("process_usage_1h"), 1),
            (first_bucket_sql("process_usage_10s"), 3),
            (first_bucket_sql("process_usage_1m"), 3),
        ];
        for (sql, nparams) in statements {
            let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let details: Vec<String> = stmt
                .query_map(
                    rusqlite::params_from_iter([BASE, BASE + HOUR_MS, 0].iter().take(nparams)),
                    |row| row.get(3),
                )
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            assert!(
                details
                    .iter()
                    .any(|d| d.starts_with("SEARCH") && d.contains("PRIMARY KEY")),
                "{sql}: {details:?}"
            );
            assert!(
                !details.iter().any(|d| d.starts_with("SCAN")),
                "{sql}: {details:?}"
            );
        }
    }

    fn range(start: i64, end: i64) -> TimeRange {
        TimeRange::from_unix_ms(start, end)
    }

    #[tokio::test]
    async fn query_picks_the_table_by_range_and_respects_max_buckets() {
        let store = open_test_store().await;
        let repo = store.process_usage();
        for table in ["process_usage_10s", "process_usage_1m", "process_usage_1h"] {
            let ts = floor_to(BASE, HOUR_MS);
            store
                .writer()
                .submit(move |tx| {
                    tx.execute("INSERT OR IGNORE INTO process_apps (id, app_key, label, kind, last_seen_unix_ms) VALUES (10, 'x', 'X', 'app', 0)", [])?;
                    for app in [10, TOTAL_APP_ID] {
                        tx.execute(
                            &format!("INSERT INTO {table} VALUES (0, ?1, ?2, ?3, ?3)"),
                            params![ts, app, if table == "process_usage_1h" { 9.0 } else { 3.0 }],
                        )?;
                    }
                    Ok(())
                })
                .await
                .unwrap();
        }
        let ts = floor_to(BASE, HOUR_MS);
        let hour = repo
            .query(UsageMetric::Cpu, range(ts, ts + HOUR_MS), 360, 10)
            .unwrap();
        assert_eq!(hour.step_ms, TEN_SECONDS_MS);
        assert_eq!(hour.apps[0].values[0], Some(3.0));
        assert_eq!(hour.apps[0].values[1], None);

        let week = repo
            .query(UsageMetric::Cpu, range(ts, ts + 7 * 24 * HOUR_MS), 100, 10)
            .unwrap();
        assert!(week.bucket_starts.len() <= 100);
        assert_eq!(week.step_ms % MINUTE_MS, 0);
        assert_eq!(week.apps[0].values[0], Some(3.0));

        let quarter = repo
            .query(UsageMetric::Cpu, range(ts, ts + 90 * 24 * HOUR_MS), 50, 10)
            .unwrap();
        assert!(quarter.bucket_starts.len() <= 50);
        assert_eq!(quarter.step_ms % HOUR_MS, 0);
        assert_eq!(quarter.apps[0].values[0], Some(9.0));
        assert!(quarter.total.iter().filter(|v| v.is_none()).count() > 0);
    }

    #[tokio::test]
    async fn query_ranks_apps_over_the_window_and_derives_other() {
        let store = open_test_store().await;
        let repo = store.process_usage();
        let ts = floor_to(BASE, HOUR_MS);
        // "burst" leads the first bucket only, "steady" leads the window.
        tick(
            &repo,
            ts,
            &[("burst", 40.0), ("steady", 5.0), ("tiny", 1.0)],
            50.0,
        )
        .await;
        tick(
            &repo,
            ts + 10_000,
            &[("burst", 0.0), ("steady", 50.0), ("tiny", 1.0)],
            51.0,
        )
        .await;
        let series = repo
            .query(UsageMetric::Cpu, range(ts, ts + 20_000), 10, 2)
            .unwrap();
        let keys: Vec<_> = series.apps.iter().map(|a| a.app.key.as_str()).collect();
        assert_eq!(keys, ["steady", "burst"]);
        assert_eq!(series.other[0], Some(5.0));
        assert_eq!(series.total[1], Some(51.0));

        let all = repo
            .query(UsageMetric::Cpu, range(ts, ts + 20_000), 10, 99)
            .unwrap();
        assert_eq!(all.apps.len(), 3);
    }

    #[tokio::test]
    async fn gpu_metrics_round_trip_without_mixing_with_other_metrics() {
        let store = open_test_store().await;
        let repo = store.process_usage();
        let ts = floor_to(BASE, HOUR_MS);
        repo.record_tick(
            from_unix_ms(ts),
            vec![
                sample(UsageMetric::Gpu, UsageSubject::App(app("a")), 30.0),
                sample(UsageMetric::Gpu, UsageSubject::Other, 10.0),
                sample(UsageMetric::Gpu, UsageSubject::Total, 40.0),
                sample(
                    UsageMetric::GpuMemory,
                    UsageSubject::App(app("a")),
                    2_000_000.0,
                ),
                sample(UsageMetric::GpuMemory, UsageSubject::Total, 3_000_000.0),
                sample(UsageMetric::Cpu, UsageSubject::Total, 7.0),
            ],
        )
        .await
        .unwrap();

        let gpu = repo
            .query(UsageMetric::Gpu, range(ts, ts + 20_000), 10, 10)
            .unwrap();
        assert_eq!(gpu.apps[0].values[0], Some(30.0));
        assert_eq!(gpu.other[0], Some(10.0));
        assert_eq!(gpu.total[0], Some(40.0));
        let memory = repo
            .query(UsageMetric::GpuMemory, range(ts, ts + 20_000), 10, 10)
            .unwrap();
        assert_eq!(memory.apps[0].values[0], Some(2_000_000.0));
        assert_eq!(memory.total[0], Some(3_000_000.0));
        let cpu = repo
            .query(UsageMetric::Cpu, range(ts, ts + 20_000), 10, 10)
            .unwrap();
        assert!(cpu.apps.is_empty());
        assert_eq!(cpu.total[0], Some(7.0));
    }

    #[test]
    fn metric_ids_are_stable_and_round_trip() {
        let ids: Vec<i64> = UsageMetric::ALL.iter().map(|m| m.id()).collect();
        assert_eq!(ids, [0, 1, 2, 3, 4]);
        for metric in UsageMetric::ALL {
            assert_eq!(UsageMetric::from_id(metric.id()), Some(metric));
        }
        assert_eq!(UsageMetric::from_id(5), None);
    }

    #[tokio::test]
    async fn app_labels_refresh_on_every_tick() {
        let store = open_test_store().await;
        let repo = store.process_usage();
        tick(&repo, BASE, &[("a", 1.0)], 1.0).await;
        let mut renamed = app("a");
        renamed.label = "Renamed".into();
        repo.record_tick(
            from_unix_ms(BASE + 10_000),
            vec![sample(UsageMetric::Cpu, UsageSubject::App(renamed), 1.0)],
        )
        .await
        .unwrap();
        let label: String = store
            .reader_for_test()
            .query_row(
                "SELECT label FROM process_apps WHERE app_key = 'a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(label, "Renamed");
    }
}
