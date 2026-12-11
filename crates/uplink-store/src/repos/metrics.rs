//! `series_metadata` / `samples_raw` / `rollup_1m` / `rollup_1h` repository:
//! the resources pillar's (and any other pillar's) time-series storage and
//! downsampled query API.

use std::collections::BTreeSet;

use rusqlite::{params, OptionalExtension};
use uplink_core::time::Timestamp;

use crate::error::StoreError;
use crate::lttb::lttb;
use crate::pool::ReaderPool;
use crate::query::{Point, Resolution, TimeRange};
use crate::timeutil::{from_unix_ms, to_unix_ms};
use crate::writer::StoreWriter;

/// One `series_metadata` row.
#[derive(Debug, Clone, PartialEq)]
pub struct SeriesRow {
    pub id: i64,
    pub pillar: String,
    pub app_identity_id: Option<String>,
    pub series_name: String,
    pub series_kind: String,
    pub unit: Option<String>,
    pub created_at: Timestamp,
}

/// One raw sample for [`MetricsRepo::insert_samples`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    pub series_id: i64,
    pub ts: Timestamp,
    pub value: f64,
}

/// Result of [`MetricsRepo::insert_samples`].
#[must_use = "samples naming missing series were not written"]
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SampleWrite {
    /// Series ids (ascending) the write named that no longer exist; when
    /// non-empty, no sample was written.
    pub missing_series: Vec<i64>,
}

impl SampleWrite {
    /// Every sample was written.
    pub fn is_complete(&self) -> bool {
        self.missing_series.is_empty()
    }
}

#[derive(Clone)]
pub struct MetricsRepo {
    pub(crate) writer: StoreWriter,
    pub(crate) pool: ReaderPool,
}

impl MetricsRepo {
    /// Returns the `series_metadata.id` for `(pillar, app_identity_id,
    /// series_name)`, creating the row (with `series_kind`/`unit`/
    /// `created_at`) if it doesn't exist yet.
    pub async fn upsert_series(
        &self,
        pillar: impl Into<String>,
        app_identity_id: Option<String>,
        series_name: impl Into<String>,
        series_kind: impl Into<String>,
        unit: Option<String>,
        created_at: Timestamp,
    ) -> Result<i64, StoreError> {
        let pillar = pillar.into();
        let series_name = series_name.into();
        let series_kind = series_kind.into();
        let created_at_ms = to_unix_ms(created_at);

        // Insert and read back in one write so retention's orphan prune,
        // which also runs on the writer, cannot delete the row in between.
        self.writer
            .submit_returning(move |tx| {
                tx.execute(
                    "INSERT INTO series_metadata (pillar, app_identity_id, series_name, series_kind, unit, created_at_unix_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT DO NOTHING",
                    params![pillar, app_identity_id, series_name, series_kind, unit, created_at_ms],
                )?;
                tx.query_row(
                    "SELECT id FROM series_metadata WHERE pillar = ?1 AND app_identity_id IS ?2 AND series_name = ?3",
                    params![pillar, app_identity_id, series_name],
                    |row| row.get(0),
                )
            })
            .await
    }

    pub async fn insert_sample(
        &self,
        series_id: i64,
        ts: Timestamp,
        value: f64,
    ) -> Result<(), StoreError> {
        let ts_ms = to_unix_ms(ts);
        self.writer
            .submit(move |tx| {
                tx.execute(
                    "INSERT INTO samples_raw (series_id, ts_unix_ms, value) VALUES (?1, ?2, ?3)
                     ON CONFLICT(series_id, ts_unix_ms) DO UPDATE SET value = excluded.value",
                    params![series_id, ts_ms, value],
                )?;
                Ok(())
            })
            .await
    }

    /// Writes many samples as one write with one cached statement: every
    /// sample commits or none do, and the call resolves once they have.
    /// Samples are applied in `samples` order, so for a repeated
    /// `(series_id, ts)` the later sample's value is the one stored.
    ///
    /// Retention prunes series with no samples left, so a caller's cached
    /// series id can go stale. If any sample names a series that no longer
    /// exists, nothing is written and the missing ids are returned for the
    /// caller to re-register and retry. Checking inside the write keeps a
    /// stale id from failing the foreign key and, with it, every other write
    /// batched into the same transaction.
    pub async fn insert_samples(&self, samples: Vec<Sample>) -> Result<SampleWrite, StoreError> {
        if samples.is_empty() {
            return Ok(SampleWrite::default());
        }
        let series: BTreeSet<i64> = samples.iter().map(|sample| sample.series_id).collect();
        self.writer
            .submit_rows_returning(samples.len(), move |tx| {
                let mut exists =
                    tx.prepare_cached("SELECT 1 FROM series_metadata WHERE id = ?1")?;
                let mut missing_series = Vec::new();
                for &id in &series {
                    if !exists.exists(params![id])? {
                        missing_series.push(id);
                    }
                }
                if !missing_series.is_empty() {
                    return Ok(SampleWrite { missing_series });
                }
                let mut stmt = tx.prepare_cached(
                    "INSERT INTO samples_raw (series_id, ts_unix_ms, value) VALUES (?1, ?2, ?3)
                     ON CONFLICT(series_id, ts_unix_ms) DO UPDATE SET value = excluded.value",
                )?;
                for sample in &samples {
                    stmt.execute(params![
                        sample.series_id,
                        to_unix_ms(sample.ts),
                        sample.value
                    ])?;
                }
                Ok(SampleWrite::default())
            })
            .await
    }

    /// Looks up a series id by `(pillar, app_identity_id, series_name)` without writing.
    pub fn find_series(
        &self,
        pillar: &str,
        app_identity_id: Option<&str>,
        series_name: &str,
    ) -> Result<Option<i64>, StoreError> {
        let conn = self.pool.get()?;
        conn.query_row(
            "SELECT id FROM series_metadata WHERE pillar = ?1 AND app_identity_id IS ?2 AND series_name = ?3",
            params![pillar, app_identity_id, series_name],
            |row| row.get(0),
        )
        .optional()
        .map_err(StoreError::from)
    }

    /// Lists every series for `pillar` (with kind and unit), ordered by name.
    pub fn list_series(&self, pillar: &str) -> Result<Vec<SeriesRow>, StoreError> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(
            "SELECT id, pillar, app_identity_id, series_name, series_kind, unit, created_at_unix_ms
             FROM series_metadata WHERE pillar = ?1 ORDER BY series_name, app_identity_id",
        )?;
        let rows = stmt
            .query_map(params![pillar], |row| {
                Ok(SeriesRow {
                    id: row.get(0)?,
                    pillar: row.get(1)?,
                    app_identity_id: row.get(2)?,
                    series_name: row.get(3)?,
                    series_kind: row.get(4)?,
                    unit: row.get(5)?,
                    created_at: from_unix_ms(row.get(6)?),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Selects the correct source table for `range` (raw vs 1m vs 1h
    /// rollup, see [`Resolution::for_range`]) and downsamples it with LTTB
    /// to (approximately) `target_points` points.
    pub fn query_series(
        &self,
        series_id: i64,
        range: TimeRange,
        target_points: usize,
    ) -> Result<Vec<Point>, StoreError> {
        let conn = self.pool.get()?;
        let start_ms = range.start_unix_ms();
        let end_ms = range.end_unix_ms();

        let points = match Resolution::for_range(&range) {
            Resolution::Raw => {
                let mut stmt = conn.prepare(
                    "SELECT ts_unix_ms, value FROM samples_raw
                     WHERE series_id = ?1 AND ts_unix_ms >= ?2 AND ts_unix_ms < ?3
                     ORDER BY ts_unix_ms ASC",
                )?;
                let rows = stmt
                    .query_map(params![series_id, start_ms, end_ms], |row| {
                        Ok(Point {
                            ts_unix_ms: row.get(0)?,
                            value: row.get(1)?,
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows
            }
            Resolution::Rollup1m => {
                Self::query_rollup(&conn, "rollup_1m", series_id, start_ms, end_ms)?
            }
            Resolution::Rollup1h => {
                Self::query_rollup(&conn, "rollup_1h", series_id, start_ms, end_ms)?
            }
        };

        Ok(lttb(&points, target_points))
    }

    /// Rollup tables use `avg_value` as the representative point value for
    /// charting (the standard choice for a single-line view of an
    /// OHLC-style min/max/avg/last aggregate).
    fn query_rollup(
        conn: &rusqlite::Connection,
        table: &'static str,
        series_id: i64,
        start_ms: i64,
        end_ms: i64,
    ) -> Result<Vec<Point>, StoreError> {
        let sql = format!(
            "SELECT bucket_start_unix_ms, avg_value FROM {table}
             WHERE series_id = ?1 AND bucket_start_unix_ms >= ?2 AND bucket_start_unix_ms < ?3
             ORDER BY bucket_start_unix_ms ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let points = stmt
            .query_map(params![series_id, start_ms, end_ms], |row| {
                Ok(Point {
                    ts_unix_ms: row.get(0)?,
                    value: row.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(points)
    }

    /// Row lookup helper used by tests/repos that need to assert on the raw
    /// rollup row (min/max/avg/last), not just the LTTB-downsampled query
    /// output.
    #[cfg(test)]
    pub(crate) fn rollup_row(
        &self,
        table: &'static str,
        series_id: i64,
        bucket_start_ms: i64,
    ) -> Result<Option<(f64, f64, f64, f64)>, StoreError> {
        let conn = self.pool.get()?;
        let sql = format!(
            "SELECT min_value, max_value, avg_value, last_value FROM {table}
             WHERE series_id = ?1 AND bucket_start_unix_ms = ?2"
        );
        conn.query_row(&sql, params![series_id, bucket_start_ms], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .optional()
        .map_err(StoreError::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::open_test_store;
    use crate::timeutil::from_unix_ms;

    #[tokio::test]
    async fn find_and_list_series_without_writing() {
        let store = open_test_store().await;
        let repo = store.metrics();
        assert_eq!(
            repo.find_series("resources", None, "cpu.total")
                .expect("find"),
            None
        );
        assert!(repo.list_series("resources").expect("list").is_empty());

        let created_at = from_unix_ms(1_700_000_000_000);
        let cpu = repo
            .upsert_series(
                "resources",
                None,
                "cpu.total",
                "gauge",
                Some("%".into()),
                created_at,
            )
            .await
            .expect("cpu");
        let disk = repo
            .upsert_series("resources", None, "disk.read|C:", "rate", None, created_at)
            .await
            .expect("disk");
        repo.upsert_series("network", None, "other", "gauge", None, created_at)
            .await
            .expect("other pillar");

        assert_eq!(
            repo.find_series("resources", None, "cpu.total")
                .expect("find"),
            Some(cpu)
        );
        assert_eq!(
            repo.list_series("resources").expect("list"),
            vec![
                SeriesRow {
                    id: cpu,
                    pillar: "resources".into(),
                    app_identity_id: None,
                    series_name: "cpu.total".into(),
                    series_kind: "gauge".into(),
                    unit: Some("%".into()),
                    created_at,
                },
                SeriesRow {
                    id: disk,
                    pillar: "resources".into(),
                    app_identity_id: None,
                    series_name: "disk.read|C:".into(),
                    series_kind: "rate".into(),
                    unit: None,
                    created_at,
                },
            ]
        );
    }

    #[tokio::test]
    async fn repeated_upserts_keep_one_row_per_series_including_null_identity() {
        let store = open_test_store().await;
        let repo = store.metrics();
        let created_at = from_unix_ms(1_000);
        let mut ids = Vec::new();
        for _ in 0..3 {
            ids.push(
                repo.upsert_series("resources", None, "cpu.total", "gauge", None, created_at)
                    .await
                    .expect("upsert"),
            );
        }
        assert_eq!(ids, vec![ids[0]; 3]);
        assert_eq!(repo.list_series("resources").expect("list").len(), 1);
    }

    #[tokio::test]
    async fn insert_samples_writes_every_sample_in_one_batch() {
        let store = open_test_store().await;
        let repo = store.metrics();
        let base = from_unix_ms(1_700_000_000_000);
        let id = repo
            .upsert_series("resources", None, "mem.used", "gauge", None, base)
            .await
            .expect("series");
        let samples: Vec<Sample> = (0..5)
            .map(|i| Sample {
                series_id: id,
                ts: base + time::Duration::seconds(i),
                value: i as f64 + 0.123_456_789,
            })
            .collect();
        assert!(repo
            .insert_samples(samples.clone())
            .await
            .expect("insert")
            .is_complete());

        let range = TimeRange::new(base, base + time::Duration::minutes(1));
        let points = repo.query_series(id, range, 100).expect("query");
        let expected: Vec<Point> = samples
            .iter()
            .map(|s| Point {
                ts_unix_ms: to_unix_ms(s.ts),
                value: s.value,
            })
            .collect();
        assert_eq!(points, expected);
    }

    /// Count in equals rows out for a write larger than one writer batch,
    /// spread over many series, and a repeated `(series_id, ts)` keeps the
    /// value that came later in the input.
    #[tokio::test]
    async fn insert_samples_persists_every_sample_and_later_duplicates_win() {
        let store = open_test_store().await;
        let repo = store.metrics();
        let base = from_unix_ms(1_700_000_000_000);
        let mut ids = Vec::new();
        for i in 0..40 {
            ids.push(
                repo.upsert_series("resources", None, format!("s{i}"), "gauge", None, base)
                    .await
                    .expect("series"),
            );
        }
        let rows_per_series = 30;
        let mut samples: Vec<Sample> = ids
            .iter()
            .flat_map(|&series_id| {
                (0..rows_per_series).map(move |s| Sample {
                    series_id,
                    ts: base + time::Duration::seconds(s),
                    value: s as f64,
                })
            })
            .collect();
        let distinct = samples.len();
        assert!(distinct > crate::writer::BatchConfig::default().max_rows);
        samples.push(Sample {
            series_id: ids[0],
            ts: base,
            value: -1.0,
        });
        assert!(repo
            .insert_samples(samples)
            .await
            .expect("insert")
            .is_complete());

        let conn = store.reader_for_test();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM samples_raw", [], |row| row.get(0))
            .expect("count");
        assert_eq!(count, distinct as i64, "every distinct sample persists");
        let first: f64 = conn
            .query_row(
                "SELECT value FROM samples_raw WHERE series_id = ?1 AND ts_unix_ms = ?2",
                params![ids[0], to_unix_ms(base)],
                |row| row.get(0),
            )
            .expect("duplicate row");
        assert_eq!(first, -1.0, "the later duplicate wins");
    }
}
