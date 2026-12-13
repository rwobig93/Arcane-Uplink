//! Rollup job: computes `rollup_1m` from `samples_raw` for completed minute
//! buckets, and `rollup_1h` from `rollup_1m` for completed hour buckets.
//!
//! Each bucket computation is delete-then-insert (see
//! `migrations/0001_init.sql`'s primary keys), so re-running the same
//! bucket is idempotent - safe if the scheduled tick and a manual
//! backfill/replay race, or if the process restarts mid-tick.

use std::time::Duration;

use rusqlite::params;
use uplink_core::time::Timestamp;

use crate::error::StoreError;
use crate::repos::process_usage::UsageRollup;
use crate::timeutil::{from_unix_ms, to_unix_ms};
use crate::writer::StoreWriter;

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;

#[derive(Debug, Default, Clone, Copy)]
pub struct RollupJob;

impl RollupJob {
    pub fn new() -> Self {
        Self
    }

    /// Computes (or re-computes) `rollup_1m` for the single minute bucket
    /// (and the per-app usage minute bucket) starting at `bucket_start`
    /// (should be minute-aligned; non-aligned timestamps are floored).
    pub async fn compute_minute_bucket(
        &self,
        writer: &StoreWriter,
        bucket_start: Timestamp,
    ) -> Result<(), StoreError> {
        let start_ms = floor_to(to_unix_ms(bucket_start), MINUTE_MS);
        let end_ms = start_ms + MINUTE_MS;
        writer
            .submit(move |tx| {
                tx.execute(
                    "DELETE FROM rollup_1m WHERE bucket_start_unix_ms = ?1",
                    params![start_ms],
                )?;
                tx.execute(
                    "INSERT INTO rollup_1m (series_id, bucket_start_unix_ms, min_value, max_value, avg_value, last_value)
                     SELECT sr.series_id, ?1, MIN(sr.value), MAX(sr.value), AVG(sr.value),
                        (SELECT sr2.value FROM samples_raw sr2
                         WHERE sr2.series_id = sr.series_id AND sr2.ts_unix_ms >= ?1 AND sr2.ts_unix_ms < ?2
                         ORDER BY sr2.ts_unix_ms DESC LIMIT 1)
                     FROM samples_raw sr
                     WHERE sr.ts_unix_ms >= ?1 AND sr.ts_unix_ms < ?2
                     GROUP BY sr.series_id",
                    params![start_ms, end_ms],
                )?;
                UsageRollup::minute(tx, start_ms)?;
                Ok(())
            })
            .await
    }

    /// Computes (or re-computes) `rollup_1h` for the single hour bucket
    /// starting at `bucket_start`, aggregating from `rollup_1m`. The per-app
    /// usage hour bucket is rolled up alongside.
    /// `avg_value` is a simple mean of the contributing minute averages
    /// (not weighted by per-minute sample count) - an acceptable
    /// approximation for the dashboard/chart use case this serves.
    pub async fn compute_hour_bucket(
        &self,
        writer: &StoreWriter,
        bucket_start: Timestamp,
    ) -> Result<(), StoreError> {
        let start_ms = floor_to(to_unix_ms(bucket_start), HOUR_MS);
        let end_ms = start_ms + HOUR_MS;
        writer
            .submit(move |tx| {
                tx.execute(
                    "DELETE FROM rollup_1h WHERE bucket_start_unix_ms = ?1",
                    params![start_ms],
                )?;
                tx.execute(
                    "INSERT INTO rollup_1h (series_id, bucket_start_unix_ms, min_value, max_value, avg_value, last_value)
                     SELECT r.series_id, ?1, MIN(r.min_value), MAX(r.max_value), AVG(r.avg_value),
                        (SELECT r2.last_value FROM rollup_1m r2
                         WHERE r2.series_id = r.series_id AND r2.bucket_start_unix_ms >= ?1 AND r2.bucket_start_unix_ms < ?2
                         ORDER BY r2.bucket_start_unix_ms DESC LIMIT 1)
                     FROM rollup_1m r
                     WHERE r.bucket_start_unix_ms >= ?1 AND r.bucket_start_unix_ms < ?2
                     GROUP BY r.series_id",
                    params![start_ms, end_ms],
                )?;
                UsageRollup::hour(tx, start_ms)?;
                Ok(())
            })
            .await
    }

    /// Spawns a background task that, every `tick_interval`, computes the
    /// most-recently-completed minute bucket, and (whenever the completed
    /// hour changes) the most-recently-completed hour bucket. `tick_interval`
    /// should be <= 1 minute so no minute bucket is ever skipped.
    pub fn spawn(
        self,
        writer: StoreWriter,
        tick_interval: Duration,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(tick_interval);
            let mut last_hour_start_ms: Option<i64> = None;
            loop {
                interval.tick().await;
                let now_ms = to_unix_ms(uplink_core::time::now());

                let minute_bucket_start_ms = floor_to(now_ms, MINUTE_MS) - MINUTE_MS;
                if let Err(err) = self
                    .compute_minute_bucket(&writer, from_unix_ms(minute_bucket_start_ms))
                    .await
                {
                    tracing::error!(?err, "rollup_1m computation failed");
                }

                let hour_bucket_start_ms = floor_to(now_ms, HOUR_MS) - HOUR_MS;
                if last_hour_start_ms != Some(hour_bucket_start_ms) {
                    if let Err(err) = self
                        .compute_hour_bucket(&writer, from_unix_ms(hour_bucket_start_ms))
                        .await
                    {
                        tracing::error!(?err, "rollup_1h computation failed");
                    }
                    last_hour_start_ms = Some(hour_bucket_start_ms);
                }
            }
        })
    }
}

fn floor_to(ms: i64, bucket_ms: i64) -> i64 {
    ms - ms.rem_euclid(bucket_ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::open_test_store;

    #[tokio::test]
    async fn rollup_1m_computes_min_max_avg_last() {
        let store = open_test_store().await;
        let now = uplink_core::time::now();
        let series_id = store
            .metrics()
            .upsert_series("resources", None, "cpu_percent", "gauge", None, now)
            .await
            .expect("upsert series");

        let bucket_start_ms = floor_to(to_unix_ms(now), MINUTE_MS);
        let bucket_start = from_unix_ms(bucket_start_ms);
        // Samples at :00, :10, :20 within the bucket, values 1, 5, 3 -
        // min=1, max=5, avg=3, last=3 (the latest by timestamp).
        for (offset_ms, value) in [(0, 1.0), (10_000, 5.0), (20_000, 3.0)] {
            store
                .metrics()
                .insert_sample(series_id, from_unix_ms(bucket_start_ms + offset_ms), value)
                .await
                .expect("insert sample");
        }

        let rollup = RollupJob::new();
        rollup
            .compute_minute_bucket(store.writer(), bucket_start)
            .await
            .expect("compute rollup_1m");

        let row = store
            .metrics()
            .rollup_row("rollup_1m", series_id, bucket_start_ms)
            .expect("read rollup row")
            .expect("rollup row should exist");
        assert_eq!(row, (1.0, 5.0, 3.0, 3.0));
    }

    #[tokio::test]
    async fn rollup_1m_recompute_over_the_same_bucket_is_idempotent() {
        let store = open_test_store().await;
        let now = uplink_core::time::now();
        let series_id = store
            .metrics()
            .upsert_series("resources", None, "cpu_percent", "gauge", None, now)
            .await
            .expect("upsert series");
        let bucket_start_ms = floor_to(to_unix_ms(now), MINUTE_MS);
        let bucket_start = from_unix_ms(bucket_start_ms);
        store
            .metrics()
            .insert_sample(series_id, bucket_start, 10.0)
            .await
            .expect("insert sample");

        let rollup = RollupJob::new();
        rollup
            .compute_minute_bucket(store.writer(), bucket_start)
            .await
            .expect("first compute");
        rollup
            .compute_minute_bucket(store.writer(), bucket_start)
            .await
            .expect("second compute");

        let conn = store.reader_for_test();
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM rollup_1m WHERE series_id = ?1 AND bucket_start_unix_ms = ?2",
                params![series_id, bucket_start_ms],
                |row| row.get(0),
            )
            .expect("count rollup rows");
        assert_eq!(
            count, 1,
            "re-running the same bucket must not duplicate rows"
        );
    }

    #[tokio::test]
    async fn rollup_1h_aggregates_from_rollup_1m() {
        let store = open_test_store().await;
        let now = uplink_core::time::now();
        let series_id = store
            .metrics()
            .upsert_series("resources", None, "cpu_percent", "gauge", None, now)
            .await
            .expect("upsert series");

        let hour_start_ms = floor_to(to_unix_ms(now), HOUR_MS);
        let hour_start = from_unix_ms(hour_start_ms);
        let rollup = RollupJob::new();

        // Two minute buckets within the hour: values ranges [1,5] and [2,9].
        for (minute_offset, samples) in [(0i64, [1.0, 5.0]), (1, [2.0, 9.0])] {
            let bucket_start_ms = hour_start_ms + minute_offset * MINUTE_MS;
            for (i, value) in samples.into_iter().enumerate() {
                store
                    .metrics()
                    .insert_sample(
                        series_id,
                        from_unix_ms(bucket_start_ms + i as i64 * 1000),
                        value,
                    )
                    .await
                    .expect("insert sample");
            }
            rollup
                .compute_minute_bucket(store.writer(), from_unix_ms(bucket_start_ms))
                .await
                .expect("compute rollup_1m");
        }

        rollup
            .compute_hour_bucket(store.writer(), hour_start)
            .await
            .expect("compute rollup_1h");

        let row = store
            .metrics()
            .rollup_row("rollup_1h", series_id, hour_start_ms)
            .expect("read rollup_1h row")
            .expect("row should exist");
        // min across both minute buckets = 1, max = 9, last = last_value of
        // the later minute bucket (9.0, the second sample in bucket 2).
        assert_eq!((row.0, row.1, row.3), (1.0, 9.0, 9.0));
    }
}
