//! Rollup job: computes `rollup_1m` from `samples_raw` for completed minute
//! buckets, and `rollup_1h` from `rollup_1m` for completed hour buckets.
//!
//! Each bucket is written with `INSERT OR REPLACE` on the tables' primary
//! keys (see `migrations/0001_init.sql`), so re-running the same bucket is
//! idempotent - safe if the scheduled pass and a manual backfill/replay race,
//! or if the process restarts mid-pass. A series whose finer rows have
//! already expired keeps the rollup row it had.
//!
//! Nothing indexes time alone, so every statement reads per series:
//! `series_metadata` drives a seek into each `(series_id, time)` primary key.
//!
//! The scheduled pass rolls every completed bucket after a high-water mark
//! kept in `settings`, so buckets missed while the agent was stopped or the
//! writer stalled are rolled up later. Each bucket is its own write that
//! commits as soon as it is queued, one pass rolls a bounded number of
//! buckets, and a stretch without data is skipped with one seek per series.
//! A producer that holds raw samples back from the store (batched writes)
//! publishes the oldest one through a [`RollupHold`]; the minute pass leaves
//! that sample's minute and every later one for a later pass.

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::{params, OptionalExtension, Transaction};
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;
use uplink_core::time::Timestamp;

use crate::error::StoreError;
use crate::repos::process_usage::UsageRollup;
use crate::repos::settings::SettingsRepo;
use crate::timeutil::to_unix_ms;
use crate::writer::StoreWriter;

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;

/// Rows a rollup write declares, well above any batch size, so its batch
/// commits as soon as it is queued instead of waiting out the flush interval.
const FLUSH_NOW_ROWS: usize = 1 << 20;

/// How far behind the clock a minute must end before it is rolled up. Raw
/// samples commit a few seconds after they are taken (writers batch them),
/// and the mark never revisits a rolled minute, so rolling a minute the
/// moment it ends would leave its last samples out of `rollup_1m` for good.
const RAW_SETTLE_MS: i64 = 15_000;

const DEFAULT_MINUTES_PER_PASS: usize = 60;
const DEFAULT_HOURS_PER_PASS: usize = 24;

/// `settings` keys holding the start of the first bucket not rolled up yet,
/// as decimal unix milliseconds.
const MINUTE_MARK_KEY: &str = "store.rollup.1m.next_bucket_ms";
const HOUR_MARK_KEY: &str = "store.rollup.1h.next_bucket_ms";

const MINUTE_INSERT_SQL: &str =
    "INSERT OR REPLACE INTO rollup_1m (series_id, bucket_start_unix_ms, min_value, max_value, avg_value, last_value)
     SELECT sm.id, ?1, MIN(sr.value), MAX(sr.value), AVG(sr.value),
        (SELECT sr2.value FROM samples_raw sr2
         WHERE sr2.series_id = sm.id AND sr2.ts_unix_ms >= ?1 AND sr2.ts_unix_ms < ?2
         ORDER BY sr2.ts_unix_ms DESC LIMIT 1)
     FROM series_metadata sm CROSS JOIN samples_raw sr ON sr.series_id = sm.id
     WHERE sr.ts_unix_ms >= ?1 AND sr.ts_unix_ms < ?2
     GROUP BY sm.id";

const HOUR_INSERT_SQL: &str =
    "INSERT OR REPLACE INTO rollup_1h (series_id, bucket_start_unix_ms, min_value, max_value, avg_value, last_value)
     SELECT sm.id, ?1, MIN(r.min_value), MAX(r.max_value), AVG(r.avg_value),
        (SELECT r2.last_value FROM rollup_1m r2
         WHERE r2.series_id = sm.id AND r2.bucket_start_unix_ms >= ?1 AND r2.bucket_start_unix_ms < ?2
         ORDER BY r2.bucket_start_unix_ms DESC LIMIT 1)
     FROM series_metadata sm CROSS JOIN rollup_1m r ON r.series_id = sm.id
     WHERE r.bucket_start_unix_ms >= ?1 AND r.bucket_start_unix_ms < ?2
     GROUP BY sm.id";

/// Earliest raw sample in `[?1, ?2)`.
const FIRST_RAW_SQL: &str = "SELECT MIN((SELECT sr.ts_unix_ms FROM samples_raw sr
     WHERE sr.series_id = sm.id AND sr.ts_unix_ms >= ?1 AND sr.ts_unix_ms < ?2
     ORDER BY sr.ts_unix_ms LIMIT 1))
     FROM series_metadata sm";

/// Earliest minute rollup in `[?1, ?2)`.
const FIRST_1M_SQL: &str = "SELECT MIN((SELECT r.bucket_start_unix_ms FROM rollup_1m r
     WHERE r.series_id = sm.id AND r.bucket_start_unix_ms >= ?1 AND r.bucket_start_unix_ms < ?2
     ORDER BY r.bucket_start_unix_ms LIMIT 1))
     FROM series_metadata sm";

/// Latest minute rollup, the starting point when no mark is stored yet.
const LAST_1M_SQL: &str = "SELECT MAX((SELECT r.bucket_start_unix_ms FROM rollup_1m r
     WHERE r.series_id = sm.id ORDER BY r.bucket_start_unix_ms DESC LIMIT 1))
     FROM series_metadata sm";

/// Latest hour rollup, the starting point when no mark is stored yet.
const LAST_1H_SQL: &str = "SELECT MAX((SELECT r.bucket_start_unix_ms FROM rollup_1h r
     WHERE r.series_id = sm.id ORDER BY r.bucket_start_unix_ms DESC LIMIT 1))
     FROM series_metadata sm";

/// The timestamp of the oldest raw sample a producer has accepted but not
/// committed yet, queued or in flight. The minute pass reads it as each of
/// its writes runs, so a sample written late - its batch stuck behind a long
/// write such as a VACUUM - still lands in its minute's rollup: neither that
/// minute nor the mark moves on until the sample has committed. Clones share
/// the value.
#[derive(Debug, Clone)]
pub struct RollupHold(Arc<AtomicI64>);

impl RollupHold {
    const NONE: i64 = i64::MAX;

    pub fn new() -> Self {
        Self(Arc::new(AtomicI64::new(Self::NONE)))
    }

    /// Publishes the oldest uncommitted sample, or `None` once every sample
    /// has committed.
    pub fn set(&self, oldest_unix_ms: Option<i64>) {
        self.0
            .store(oldest_unix_ms.unwrap_or(Self::NONE), Ordering::SeqCst);
    }

    pub fn oldest(&self) -> Option<i64> {
        Some(self.0.load(Ordering::SeqCst)).filter(|&ms| ms != Self::NONE)
    }
}

impl Default for RollupHold {
    fn default() -> Self {
        Self::new()
    }
}

/// What one scheduled pass ([`RollupJob::run_once`]) did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RollupPass {
    pub minutes_rolled: usize,
    pub hours_rolled: usize,
    /// The pass stopped at its bucket bound with completed buckets still to
    /// roll; the next pass continues from there.
    pub backlog: bool,
}

/// Result of the latest scheduled passes, for health reporting.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct RollupOutcome {
    /// When the latest pass ran, whether or not it succeeded.
    pub last_run: Option<Timestamp>,
    pub last_success: Option<Timestamp>,
    /// Error of the latest pass; cleared by the next successful one.
    pub last_error: Option<String>,
    /// Failed passes since the last successful one.
    pub consecutive_failures: u32,
    pub last_duration: Duration,
    /// Whether the latest successful pass left completed buckets to roll.
    pub backlog: bool,
}

#[derive(Debug, Clone)]
pub struct RollupJob {
    max_minutes_per_pass: usize,
    max_hours_per_pass: usize,
    hold: RollupHold,
    outcome: Arc<watch::Sender<RollupOutcome>>,
}

impl Default for RollupJob {
    fn default() -> Self {
        Self::new()
    }
}

impl RollupJob {
    pub fn new() -> Self {
        Self {
            max_minutes_per_pass: DEFAULT_MINUTES_PER_PASS,
            max_hours_per_pass: DEFAULT_HOURS_PER_PASS,
            hold: RollupHold::new(),
            outcome: Arc::new(watch::channel(RollupOutcome::default()).0),
        }
    }

    /// Caps how many minute and hour buckets one pass rolls (at least one
    /// each).
    pub fn with_max_buckets_per_pass(mut self, minutes: usize, hours: usize) -> Self {
        self.max_minutes_per_pass = minutes.max(1);
        self.max_hours_per_pass = hours.max(1);
        self
    }

    /// Keeps the minute pass behind the oldest sample `hold` reports as not
    /// committed yet.
    pub fn with_hold(mut self, hold: RollupHold) -> Self {
        self.hold = hold;
        self
    }

    /// Follows the outcome of every pass run by this job or its clones.
    pub fn outcome(&self) -> watch::Receiver<RollupOutcome> {
        self.outcome.subscribe()
    }

    /// Computes (or re-computes) `rollup_1m` for the single minute bucket
    /// (and the per-app usage minute bucket) starting at `bucket_start`
    /// (should be minute-aligned; non-aligned timestamps are floored).
    /// Leaves the scheduled pass's mark alone.
    pub async fn compute_minute_bucket(
        &self,
        writer: &StoreWriter,
        bucket_start: Timestamp,
    ) -> Result<(), StoreError> {
        let start_ms = floor_to(to_unix_ms(bucket_start), MINUTE_MS);
        writer
            .submit_rows(FLUSH_NOW_ROWS, move |tx| Level::Minute.roll(tx, start_ms))
            .await
    }

    /// Computes (or re-computes) `rollup_1h` for the single hour bucket
    /// starting at `bucket_start`, aggregating from `rollup_1m`. The per-app
    /// usage hour bucket is rolled up alongside.
    /// `avg_value` is a simple mean of the contributing minute averages
    /// (not weighted by per-minute sample count) - an acceptable
    /// approximation for the dashboard/chart use case this serves.
    /// Leaves the scheduled pass's mark alone.
    pub async fn compute_hour_bucket(
        &self,
        writer: &StoreWriter,
        bucket_start: Timestamp,
    ) -> Result<(), StoreError> {
        let start_ms = floor_to(to_unix_ms(bucket_start), HOUR_MS);
        writer
            .submit_rows(FLUSH_NOW_ROWS, move |tx| Level::Hour.roll(tx, start_ms))
            .await
    }

    /// Rolls the completed minute buckets after the stored mark, then the
    /// hours whose minutes are all rolled, up to the per-pass bounds. Without
    /// a mark (a new store, or one written by an older build) it starts after
    /// the latest existing rollup, or at the last completed bucket when there
    /// is none. The outcome is published to [`Self::outcome`].
    pub async fn run_once(
        &self,
        writer: &StoreWriter,
        now: Timestamp,
    ) -> Result<RollupPass, StoreError> {
        let started = Instant::now();
        let now_ms = to_unix_ms(now);
        let minutes = catch_up(
            writer,
            Level::Minute,
            now_ms,
            Some(&self.hold),
            self.max_minutes_per_pass,
        )
        .await;
        // An hour only rolls once all its minutes have, so hours still run
        // after a failed minute catch-up.
        let hours = catch_up(writer, Level::Hour, now_ms, None, self.max_hours_per_pass).await;
        let result = match (minutes, hours) {
            (Ok((minutes_rolled, minutes_left)), Ok((hours_rolled, hours_left))) => {
                Ok(RollupPass {
                    minutes_rolled,
                    hours_rolled,
                    backlog: minutes_left || hours_left,
                })
            }
            (Err(err), _) | (_, Err(err)) => Err(err),
        };
        self.record(now, started.elapsed(), &result);
        result
    }

    fn record(&self, at: Timestamp, took: Duration, result: &Result<RollupPass, StoreError>) {
        self.outcome.send_modify(|outcome| {
            outcome.last_run = Some(at);
            outcome.last_duration = took;
            match result {
                Ok(pass) => {
                    outcome.last_success = Some(at);
                    outcome.last_error = None;
                    outcome.consecutive_failures = 0;
                    outcome.backlog = pass.backlog;
                }
                Err(err) => {
                    outcome.last_error = Some(err.to_string());
                    outcome.consecutive_failures = outcome.consecutive_failures.saturating_add(1);
                }
            }
        });
    }

    /// Spawns a background task that runs [`Self::run_once`] every
    /// `tick_interval`, the first time immediately. A longer interval only
    /// means more buckets per pass; a backlog beyond the per-pass bound is
    /// worked off over the following ticks.
    pub fn spawn(
        self,
        writer: StoreWriter,
        tick_interval: Duration,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(tick_interval);
            interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                interval.tick().await;
                match self.run_once(&writer, uplink_core::time::now()).await {
                    Ok(pass) if pass.backlog => tracing::info!(
                        minutes = pass.minutes_rolled,
                        hours = pass.hours_rolled,
                        "rollup catching up on missed buckets"
                    ),
                    Ok(_) => {}
                    Err(err) => tracing::error!(?err, "rollup pass failed"),
                }
            }
        })
    }
}

/// Rolls up to `max_buckets` buckets of `level`, one write each. Returns the
/// buckets rolled and whether completed buckets are left. `hold` is read as
/// each write runs, not when it is queued: a write queued behind a stalled
/// one must see the samples that piled up meanwhile.
async fn catch_up(
    writer: &StoreWriter,
    level: Level,
    now_ms: i64,
    hold: Option<&RollupHold>,
    max_buckets: usize,
) -> Result<(usize, bool), StoreError> {
    let mut rolled = 0;
    for _ in 0..max_buckets {
        let hold = hold.cloned();
        let step = writer
            .submit_rows_returning(FLUSH_NOW_ROWS, move |tx| {
                level.step(tx, now_ms, hold.and_then(|hold| hold.oldest()))
            })
            .await?;
        rolled += usize::from(step.rolled);
        if !step.more {
            return Ok((rolled, false));
        }
    }
    Ok((rolled, true))
}

#[derive(Debug, Default, Clone, Copy)]
struct Step {
    rolled: bool,
    /// Completed buckets remain after the mark.
    more: bool,
}

#[derive(Debug, Clone, Copy)]
enum Level {
    Minute,
    Hour,
}

impl Level {
    fn width_ms(self) -> i64 {
        match self {
            Self::Minute => MINUTE_MS,
            Self::Hour => HOUR_MS,
        }
    }

    fn mark_key(self) -> &'static str {
        match self {
            Self::Minute => MINUTE_MARK_KEY,
            Self::Hour => HOUR_MARK_KEY,
        }
    }

    /// End of the last bucket that may be rolled: the start of the minute
    /// [`RAW_SETTLE_MS`] ago, or for hours the start of the hour holding the
    /// minute mark, so an hour rolls only after all its minutes have. `None`
    /// until the minute pass has stored a mark.
    fn target_ms(self, tx: &Transaction<'_>, now_ms: i64) -> rusqlite::Result<Option<i64>> {
        match self {
            Self::Minute => Ok(Some(floor_to(now_ms - RAW_SETTLE_MS, MINUTE_MS))),
            Self::Hour => Ok(read_mark(tx, MINUTE_MARK_KEY)?.map(|mark| floor_to(mark, HOUR_MS))),
        }
    }

    /// Start of the latest bucket already rolled up.
    fn last_rolled(self, tx: &Transaction<'_>) -> rusqlite::Result<Option<i64>> {
        let sql = match self {
            Self::Minute => LAST_1M_SQL,
            Self::Hour => LAST_1H_SQL,
        };
        tx.prepare_cached(sql)?.query_row([], |row| row.get(0))
    }

    /// Earliest source row in `[from_ms, to_ms)` of the series or the usage
    /// tables.
    fn first_source(
        self,
        tx: &Transaction<'_>,
        from_ms: i64,
        to_ms: i64,
    ) -> rusqlite::Result<Option<i64>> {
        let (sql, usage) = match self {
            Self::Minute => (
                FIRST_RAW_SQL,
                UsageRollup::first_minute_source(tx, from_ms, to_ms)?,
            ),
            Self::Hour => (
                FIRST_1M_SQL,
                UsageRollup::first_hour_source(tx, from_ms, to_ms)?,
            ),
        };
        let series: Option<i64> = tx
            .prepare_cached(sql)?
            .query_row(params![from_ms, to_ms], |row| row.get(0))?;
        Ok(match (series, usage) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        })
    }

    fn roll(self, tx: &Transaction<'_>, start_ms: i64) -> rusqlite::Result<()> {
        let end_ms = start_ms + self.width_ms();
        match self {
            Self::Minute => {
                tx.prepare_cached(MINUTE_INSERT_SQL)?
                    .execute(params![start_ms, end_ms])?;
                UsageRollup::minute(tx, start_ms)
            }
            Self::Hour => {
                tx.prepare_cached(HOUR_INSERT_SQL)?
                    .execute(params![start_ms, end_ms])?;
                UsageRollup::hour(tx, start_ms)
            }
        }
    }

    /// Rolls the first bucket with data between the mark and the target and
    /// moves the mark past it, or moves the mark to the target when there is
    /// no data left. The rollup and the mark commit together. The bucket
    /// holding `uncommitted_ms`, the oldest sample not committed yet, and
    /// every later one are left alone.
    fn step(
        self,
        tx: &Transaction<'_>,
        now_ms: i64,
        uncommitted_ms: Option<i64>,
    ) -> rusqlite::Result<Step> {
        let width = self.width_ms();
        let Some(settled) = self.target_ms(tx, now_ms)? else {
            return Ok(Step::default());
        };
        let mark = match read_mark(tx, self.mark_key())? {
            Some(mark) => mark,
            None => self
                .last_rolled(tx)?
                .map_or(settled - width, |last| last + width),
        };
        // A mark past the target means the clock moved back: the bucket
        // before the target is rolled again and the mark follows the clock.
        let cursor = if mark > settled {
            settled - width
        } else {
            floor_to(mark, width)
        };
        // Capped after the clock check, so a sample behind the mark waits
        // for its write instead of moving the mark back.
        let target = uncommitted_ms.map_or(settled, |ms| settled.min(floor_to(ms, width)));
        if cursor >= target {
            return Ok(Step::default());
        }
        let Some(first) = self.first_source(tx, cursor, target)? else {
            write_mark(tx, self.mark_key(), target, now_ms)?;
            return Ok(Step::default());
        };
        let bucket = floor_to(first, width);
        self.roll(tx, bucket)?;
        let next = bucket + width;
        write_mark(tx, self.mark_key(), next, now_ms)?;
        Ok(Step {
            rolled: true,
            more: next < target,
        })
    }
}

/// The stored mark; an unreadable value counts as missing.
fn read_mark(tx: &Transaction<'_>, key: &str) -> rusqlite::Result<Option<i64>> {
    let value: Option<Vec<u8>> = tx
        .prepare_cached("SELECT value FROM settings WHERE key = ?1")?
        .query_row(params![key], |row| row.get(0))
        .optional()?;
    Ok(value.and_then(|bytes| std::str::from_utf8(&bytes).ok()?.trim().parse().ok()))
}

fn write_mark(tx: &Transaction<'_>, key: &str, mark_ms: i64, now_ms: i64) -> rusqlite::Result<()> {
    SettingsRepo::set_in(tx, key, mark_ms.to_string().as_bytes(), now_ms)
}

fn floor_to(ms: i64, bucket_ms: i64) -> i64 {
    ms - ms.rem_euclid(bucket_ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::open_test_store;
    use crate::timeutil::from_unix_ms;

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

    /// Hour aligned.
    const BASE: i64 = 1_699_999_200_000;
    const DAY_MS: i64 = 24 * HOUR_MS;

    async fn series(store: &crate::Store) -> i64 {
        store
            .metrics()
            .upsert_series(
                "resources",
                None,
                "cpu_percent",
                "gauge",
                None,
                from_unix_ms(BASE),
            )
            .await
            .expect("upsert series")
    }

    async fn sample(store: &crate::Store, series_id: i64, ts_ms: i64, value: f64) {
        store
            .metrics()
            .insert_sample(series_id, from_unix_ms(ts_ms), value)
            .await
            .expect("insert sample");
    }

    /// One sample per minute `0..minutes` of `BASE`, valued `10 * minute`.
    async fn sample_minutes(store: &crate::Store, series_id: i64, minutes: i64) {
        for minute in 0..minutes {
            let ts = BASE + minute * MINUTE_MS + 5_000;
            sample(store, series_id, ts, minute as f64 * 10.0).await;
        }
    }

    fn minute_rows(store: &crate::Store, series_id: i64) -> Vec<i64> {
        let conn = store.reader_for_test();
        let mut stmt = conn
            .prepare(
                "SELECT bucket_start_unix_ms FROM rollup_1m WHERE series_id = ?1
                 ORDER BY bucket_start_unix_ms",
            )
            .expect("prepare");
        stmt.query_map(params![series_id], |row| row.get(0))
            .expect("query")
            .collect::<rusqlite::Result<_>>()
            .expect("rows")
    }

    /// A clock reading 30 seconds into minute `minute` of `BASE`, past the
    /// settle delay of the minute before.
    fn at_minute(minute: i64) -> Timestamp {
        from_unix_ms(BASE + minute * MINUTE_MS + 30_000)
    }

    #[tokio::test]
    async fn minutes_missed_across_a_stop_are_rolled_up_once_on_restart() {
        let store = open_test_store().await;
        let id = series(&store).await;
        sample_minutes(&store, id, 5).await;

        let before_stop = RollupJob::new()
            .run_once(store.writer(), at_minute(1))
            .await
            .expect("pass before the stop");
        assert_eq!(before_stop.minutes_rolled, 1);
        assert_eq!(minute_rows(&store, id), vec![BASE]);

        let restarted = RollupJob::new();
        let pass = restarted
            .run_once(store.writer(), at_minute(5))
            .await
            .expect("pass after the restart");
        assert_eq!(
            pass,
            RollupPass {
                minutes_rolled: 4,
                hours_rolled: 0,
                backlog: false
            }
        );
        let every_minute: Vec<i64> = (0..5).map(|m| BASE + m * MINUTE_MS).collect();
        assert_eq!(minute_rows(&store, id), every_minute);
        let row = store
            .metrics()
            .rollup_row("rollup_1m", id, BASE + 3 * MINUTE_MS)
            .expect("read rollup row")
            .expect("missed minute rolled up");
        assert_eq!(row, (30.0, 30.0, 30.0, 30.0));

        let again = restarted
            .run_once(store.writer(), at_minute(5))
            .await
            .expect("repeated pass");
        assert_eq!(
            again.minutes_rolled, 0,
            "a rolled minute is not rolled again"
        );
    }

    /// A sample taken at the end of a minute but committed a few seconds
    /// into the next one still lands in that minute's rollup.
    #[tokio::test]
    async fn a_minute_waits_for_samples_committed_just_after_it_ends() {
        let store = open_test_store().await;
        let id = series(&store).await;
        let job = RollupJob::new();
        sample(&store, id, BASE + 5_000, 1.0).await;

        let early = job
            .run_once(store.writer(), from_unix_ms(BASE + MINUTE_MS + 5_000))
            .await
            .expect("pass just after the minute ends");
        assert_eq!(early.minutes_rolled, 0, "the minute is still settling");

        sample(&store, id, BASE + 59_000, 9.0).await;
        let settled = job.run_once(store.writer(), at_minute(1)).await.unwrap();
        assert_eq!(settled.minutes_rolled, 1);
        let row = store
            .metrics()
            .rollup_row("rollup_1m", id, BASE)
            .expect("read rollup row")
            .expect("minute rolled up");
        assert_eq!(
            (row.0, row.1, row.3),
            (1.0, 9.0, 9.0),
            "the late sample counts"
        );
    }

    /// Blocks the writer thread until the returned sender is dropped or
    /// sent to, so later writes queue behind it.
    async fn hold_writer(store: &crate::Store) -> std::sync::mpsc::Sender<()> {
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let writer = store.writer().clone();
        tokio::spawn(async move {
            writer
                .submit(move |_tx| {
                    let _ = entered_tx.send(());
                    let _ = release_rx.recv_timeout(Duration::from_secs(30));
                    Ok(())
                })
                .await
        });
        entered_rx.await.expect("writer entered the gate");
        release_tx
    }

    /// A batch of samples stuck behind a long write (a VACUUM) while the
    /// pass's write is queued after it: the minute holding the oldest of them
    /// must stay unrolled until they commit.
    #[tokio::test]
    async fn a_minute_with_uncommitted_samples_waits_for_them() {
        let store = open_test_store().await;
        let id = series(&store).await;
        sample(&store, id, BASE + 5_000, 1.0).await;
        sample(&store, id, BASE + MINUTE_MS + 5_000, 2.0).await;
        let hold = RollupHold::new();
        let job = RollupJob::new().with_hold(hold.clone());
        job.run_once(store.writer(), at_minute(1)).await.unwrap();
        assert_eq!(minute_rows(&store, id), vec![BASE]);

        let release = hold_writer(&store).await;
        let pass = tokio::spawn({
            let job = job.clone();
            let writer = store.writer().clone();
            async move { job.run_once(&writer, at_minute(2)).await }
        });
        // Let the pass queue its write behind the stalled one before the
        // late samples are reported.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let late = BASE + MINUTE_MS + 50_000;
        hold.set(Some(late));
        release.send(()).expect("release the writer");
        let held = pass.await.expect("pass task").expect("pass");
        assert_eq!(held.minutes_rolled, 0, "the held minute waits");
        assert!(!held.backlog, "a held minute is not a backlog");
        assert_eq!(minute_rows(&store, id), vec![BASE]);

        sample(&store, id, late, 9.0).await;
        hold.set(None);
        let released = job.run_once(store.writer(), at_minute(2)).await.unwrap();
        assert_eq!(released.minutes_rolled, 1);
        let row = store
            .metrics()
            .rollup_row("rollup_1m", id, BASE + MINUTE_MS)
            .expect("read rollup row")
            .expect("minute rolled once its samples committed");
        assert_eq!(
            (row.0, row.1, row.3),
            (2.0, 9.0, 9.0),
            "the late sample counts"
        );
    }

    #[tokio::test]
    async fn a_hold_behind_the_mark_does_not_move_it_back() {
        let store = open_test_store().await;
        let id = series(&store).await;
        sample_minutes(&store, id, 5).await;
        let hold = RollupHold::new();
        let job = RollupJob::new().with_hold(hold.clone());
        job.run_once(store.writer(), at_minute(1)).await.unwrap();
        job.run_once(store.writer(), at_minute(5)).await.unwrap();

        hold.set(Some(BASE + MINUTE_MS + 5_000));
        let held = job.run_once(store.writer(), at_minute(6)).await.unwrap();
        assert_eq!(held.minutes_rolled, 0);
        hold.set(None);
        sample(&store, id, BASE + 5 * MINUTE_MS + 5_000, 50.0).await;
        let next = job.run_once(store.writer(), at_minute(6)).await.unwrap();
        assert_eq!(
            next.minutes_rolled, 1,
            "the pass resumes at the mark, not at the held minute"
        );
        assert_eq!(minute_rows(&store, id).len(), 6);
    }

    #[tokio::test]
    async fn a_pass_stops_at_its_bound_and_the_next_one_continues() {
        let store = open_test_store().await;
        let id = series(&store).await;
        sample_minutes(&store, id, 5).await;
        let job = RollupJob::new().with_max_buckets_per_pass(2, 1);
        let outcome = job.outcome();

        job.run_once(store.writer(), at_minute(1)).await.unwrap();
        let first = job.run_once(store.writer(), at_minute(5)).await.unwrap();
        assert_eq!((first.minutes_rolled, first.backlog), (2, true));
        assert!(outcome.borrow().backlog);

        let second = job.run_once(store.writer(), at_minute(5)).await.unwrap();
        assert_eq!((second.minutes_rolled, second.backlog), (2, false));
        assert!(!outcome.borrow().backlog);
        assert_eq!(minute_rows(&store, id).len(), 5);
    }

    #[tokio::test]
    async fn a_long_gap_is_skipped_and_its_hours_roll_after_their_minutes() {
        let store = open_test_store().await;
        let id = series(&store).await;
        let later = BASE + 3 * DAY_MS;
        sample(&store, id, BASE + 5_000, 1.0).await;
        sample(&store, id, later + 5_000, 2.0).await;
        let job = RollupJob::new();

        job.run_once(store.writer(), at_minute(1)).await.unwrap();
        let pass = job
            .run_once(store.writer(), from_unix_ms(later + MINUTE_MS + 30_000))
            .await
            .unwrap();
        assert_eq!(
            pass,
            RollupPass {
                minutes_rolled: 1,
                hours_rolled: 1,
                backlog: false
            },
            "three days of empty minutes take no bucket of the bound"
        );
        assert_eq!(minute_rows(&store, id), vec![BASE, later]);
        let hour = store
            .metrics()
            .rollup_row("rollup_1h", id, BASE)
            .expect("read hour row")
            .expect("hour rolled once its minutes were");
        assert_eq!(hour, (1.0, 1.0, 1.0, 1.0));
    }

    #[tokio::test]
    async fn without_a_mark_the_pass_starts_after_the_latest_rollup() {
        let store = open_test_store().await;
        let id = series(&store).await;
        sample_minutes(&store, id, 4).await;
        let job = RollupJob::new();
        job.compute_minute_bucket(store.writer(), from_unix_ms(BASE))
            .await
            .unwrap();

        let pass = job.run_once(store.writer(), at_minute(4)).await.unwrap();
        assert_eq!(pass.minutes_rolled, 3);
        assert_eq!(minute_rows(&store, id).len(), 4);
    }

    #[tokio::test]
    async fn a_mark_ahead_of_the_clock_follows_the_clock_back() {
        let store = open_test_store().await;
        let id = series(&store).await;
        sample_minutes(&store, id, 5).await;
        let job = RollupJob::new();
        job.run_once(store.writer(), at_minute(1)).await.unwrap();
        job.run_once(store.writer(), at_minute(5)).await.unwrap();

        let back = job.run_once(store.writer(), at_minute(2)).await.unwrap();
        assert_eq!(
            back.minutes_rolled, 1,
            "the last completed minute is rolled again"
        );
        let forward = job.run_once(store.writer(), at_minute(4)).await.unwrap();
        assert_eq!(
            forward.minutes_rolled, 2,
            "the mark moved back with the clock"
        );
    }

    #[tokio::test]
    async fn the_outcome_reports_success_and_counts_failures() {
        let store = open_test_store().await;
        let id = series(&store).await;
        sample_minutes(&store, id, 3).await;
        let job = RollupJob::new();
        let outcome = job.outcome();

        job.run_once(store.writer(), at_minute(1)).await.unwrap();
        {
            let seen = outcome.borrow();
            assert_eq!(seen.last_success, Some(at_minute(1)));
            assert_eq!(seen.consecutive_failures, 0);
            assert!(seen.last_error.is_none());
        }

        store
            .writer()
            .submit(|tx| tx.execute_batch("DROP TABLE rollup_1m"))
            .await
            .unwrap();
        job.run_once(store.writer(), at_minute(2))
            .await
            .expect_err("rollup_1m is gone");
        job.run_once(store.writer(), at_minute(3))
            .await
            .expect_err("rollup_1m is gone");
        let seen = outcome.borrow().clone();
        assert_eq!(seen.consecutive_failures, 2);
        assert_eq!(seen.last_run, Some(at_minute(3)));
        assert_eq!(seen.last_success, Some(at_minute(1)));
        assert!(seen.last_error.is_some());
    }

    #[tokio::test]
    async fn rollup_statements_seek_each_series() {
        let store = open_test_store().await;
        let conn = store.reader_for_test();
        let statements = [
            (MINUTE_INSERT_SQL, 2),
            (HOUR_INSERT_SQL, 2),
            (FIRST_RAW_SQL, 2),
            (FIRST_1M_SQL, 2),
            (LAST_1M_SQL, 0),
            (LAST_1H_SQL, 0),
        ];
        for (sql, nparams) in statements {
            let mut stmt = conn
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .expect("prepare plan");
            let details: Vec<String> = stmt
                .query_map(
                    rusqlite::params_from_iter([BASE, BASE + HOUR_MS].iter().take(nparams)),
                    |row| row.get(3),
                )
                .expect("run plan")
                .collect::<rusqlite::Result<_>>()
                .expect("plan rows");
            assert!(
                details
                    .iter()
                    .any(|d| d.starts_with("SEARCH") && d.contains("PRIMARY KEY")),
                "{sql}: {details:?}"
            );
            // The only scan is the series list driving the per-series seeks.
            assert!(
                details
                    .iter()
                    .filter(|d| d.starts_with("SCAN"))
                    .all(|d| *d == "SCAN sm" || d.starts_with("SCAN sm ")),
                "{sql}: {details:?}"
            );
        }
    }
}
