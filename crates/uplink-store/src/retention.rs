//! Retention job: deletes rows older than each table's retention window,
//! trims further oldest-data-first while the live data is over the
//! configured size cap, then hands free pages back to the file system
//! through incremental vacuum.
//!
//! Every delete is a primary key or time index range: tables clustered by
//! `(series, time)` are pruned one series at a time. Each write is a bounded
//! chunk declared as a full writer batch, so it commits as soon as it is
//! queued and ingest writes queued behind a pass wait for one chunk rather
//! than the whole pass.

mod history;

pub use history::{HistoryPruneStats, HistoryRetention};

use std::path::Path;
use std::time::{Duration as StdDuration, Instant};

use rusqlite::{named_params, Connection, OptionalExtension, ToSql, Transaction};
use uplink_core::time::Timestamp;

use self::history::HistoryTable;
use crate::error::StoreError;
use crate::timeutil::to_unix_ms;
use crate::writer::StoreWriter;

/// A table pruned by time.
#[derive(Debug, Clone, Copy)]
struct TimedTable {
    name: &'static str,
    /// Leading primary key column the time column is clustered under. Time
    /// ranges are only searchable per value of it, so deletes run one value
    /// at a time. `None` for tables with their own time index.
    partition: Option<&'static str>,
    ts: &'static str,
    /// One bucket of the table: the smallest time step the size cap trims.
    step_ms: i64,
}

const SAMPLES_RAW: TimedTable = TimedTable {
    name: "samples_raw",
    partition: Some("series_id"),
    ts: "ts_unix_ms",
    step_ms: 1_000,
};
const ROLLUP_1M: TimedTable = TimedTable {
    name: "rollup_1m",
    partition: Some("series_id"),
    ts: "bucket_start_unix_ms",
    step_ms: 60_000,
};
const ROLLUP_1H: TimedTable = TimedTable {
    name: "rollup_1h",
    partition: Some("series_id"),
    ts: "bucket_start_unix_ms",
    step_ms: 3_600_000,
};
const PROCESS_USAGE_10S: TimedTable = TimedTable {
    name: "process_usage_10s",
    partition: Some("metric"),
    ts: "bucket_start_unix_ms",
    step_ms: 10_000,
};
const PROCESS_USAGE_1M: TimedTable = TimedTable {
    name: "process_usage_1m",
    partition: Some("metric"),
    ts: "bucket_start_unix_ms",
    step_ms: 60_000,
};
const PROCESS_USAGE_1H: TimedTable = TimedTable {
    name: "process_usage_1h",
    partition: Some("metric"),
    ts: "bucket_start_unix_ms",
    step_ms: 3_600_000,
};
const PROBE_RUNS: TimedTable = TimedTable {
    name: "probe_runs",
    partition: None,
    ts: "started_unix_ms",
    step_ms: 60_000,
};
const NETWORK_FLOWS_1M: TimedTable = TimedTable {
    name: "network_flows_1m",
    partition: None,
    ts: "bucket_start_unix_ms",
    step_ms: 60_000,
};

/// The [`RetentionStats`] counter a table's deletes add to.
type StatSlot = fn(&mut RetentionStats) -> &mut i64;

/// Table trimming order once the size cap is exceeded after normal
/// time-based retention: `samples_raw` first (highest row count relative to
/// information density), then `probe_runs` (with its hops through the
/// foreign key cascade), then `rollup_1m`, then `network_flows_1m`, and
/// `rollup_1h` last since it is the most compact representation of the oldest
/// history. Each per-app usage table follows the system table of the same
/// granularity (the 1 hour one before `rollup_1h`). Alerts, install events
/// and reliability records are small and bounded by [`HistoryRetention`], so
/// they go after the detailed tables. The action audit log is never trimmed.
const SIZE_CAP_TRIM_ORDER: [CapTable; 11] = [
    CapTable::Timed(SAMPLES_RAW, |s| &mut s.size_cap_samples_raw_trimmed),
    CapTable::Timed(PROCESS_USAGE_10S, |s| {
        &mut s.size_cap_process_usage_10s_trimmed
    }),
    CapTable::Timed(PROBE_RUNS, |s| &mut s.size_cap_probe_runs_trimmed),
    CapTable::Timed(ROLLUP_1M, |s| &mut s.size_cap_rollup_1m_trimmed),
    CapTable::Timed(PROCESS_USAGE_1M, |s| {
        &mut s.size_cap_process_usage_1m_trimmed
    }),
    CapTable::Timed(NETWORK_FLOWS_1M, |s| &mut s.size_cap_network_flows_trimmed),
    CapTable::History(history::RELIABILITY),
    CapTable::History(history::INSTALLS),
    CapTable::History(history::ALERTS),
    CapTable::Timed(PROCESS_USAGE_1H, |s| {
        &mut s.size_cap_process_usage_1h_trimmed
    }),
    CapTable::Timed(ROLLUP_1H, |s| &mut s.size_cap_rollup_1h_trimmed),
];

/// A table the size cap trims.
#[derive(Clone, Copy)]
enum CapTable {
    Timed(TimedTable, StatSlot),
    History(HistoryTable),
}

/// Rows one retention or size cap write deletes, give or take a time step.
const CHUNK_ROWS: usize = 10_000;

/// Widest time step one size cap write trims.
const MAX_TRIM_STEP_MS: i64 = 30 * 24 * 3_600_000;

/// Pages one incremental vacuum write moves.
const RECLAIM_PAGES_PER_WRITE: u32 = 1_024;

/// `PRAGMA auto_vacuum` value of a store that can return free pages on
/// request.
const AUTO_VACUUM_INCREMENTAL: i64 = 2;

/// Rows deleted per table by one [`RetentionJob::run_once`] call, split
/// between time-based retention and (if the size cap was still exceeded
/// afterwards) size-cap trimming.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RetentionStats {
    pub raw_deleted: i64,
    pub rollup_1m_deleted: i64,
    pub rollup_1h_deleted: i64,
    pub size_cap_samples_raw_trimmed: i64,
    pub size_cap_probe_runs_trimmed: i64,
    pub size_cap_rollup_1m_trimmed: i64,
    pub size_cap_network_flows_trimmed: i64,
    pub size_cap_rollup_1h_trimmed: i64,
    pub process_usage_10s_deleted: i64,
    pub process_usage_1m_deleted: i64,
    pub process_usage_1h_deleted: i64,
    pub size_cap_process_usage_10s_trimmed: i64,
    pub size_cap_process_usage_1m_trimmed: i64,
    pub size_cap_process_usage_1h_trimmed: i64,
    /// Finished alerts, install events and reliability records.
    pub size_cap_history_trimmed: i64,
    /// `series_metadata` rows deleted because no sample or rollup row
    /// referenced them any more.
    pub orphan_series_pruned: i64,
    /// `process_apps` rows deleted because no usage row referenced them any
    /// more.
    pub orphan_process_apps_pruned: i64,
    /// Free pages returned to the file system by incremental vacuum.
    pub pages_reclaimed: i64,
}

/// How long a newly registered series is exempt from the orphan prune.
/// Registration and the first sample write are separate writer submissions,
/// and a first write that fails leaves the series briefly without samples.
pub const ORPHAN_SERIES_GRACE: time::Duration = time::Duration::hours(1);

/// Default for [`RetentionJob::pass_budget`].
pub const DEFAULT_PASS_BUDGET: StdDuration = StdDuration::from_secs(30);

/// Configurable retention windows and size cap, mirroring
/// [`crate::config::StoreConfig`]'s defaults so the two stay in sync unless
/// a caller deliberately overrides one.
#[derive(Debug, Clone, Copy)]
pub struct RetentionJob {
    pub raw_retention: time::Duration,
    pub rollup_1m_retention: time::Duration,
    pub rollup_1h_retention: time::Duration,
    /// Cap on live data: pages in use, not the file size, which only drops
    /// once free pages are reclaimed.
    pub max_db_size_bytes: u64,
    /// Series registered within this long before `now` survive the orphan
    /// prune even with no samples; see [`ORPHAN_SERIES_GRACE`].
    pub orphan_series_grace: time::Duration,
    /// Longest one pass spends trimming to the size cap and reclaiming free
    /// pages; what is left waits for the next pass so the jobs after it are
    /// not starved.
    pub pass_budget: StdDuration,
    /// Rows one write deletes.
    chunk_rows: usize,
    /// The writer's flush threshold. Every write here declares it, so it
    /// commits as soon as it is queued instead of waiting out the interval.
    flush_rows: usize,
}

impl RetentionJob {
    pub fn new(config: &crate::config::StoreConfig) -> Self {
        Self {
            raw_retention: std_to_time_duration(config.raw_retention),
            rollup_1m_retention: std_to_time_duration(config.rollup_1m_retention),
            rollup_1h_retention: std_to_time_duration(config.rollup_1h_retention),
            max_db_size_bytes: config.max_db_size_bytes,
            orphan_series_grace: ORPHAN_SERIES_GRACE,
            pass_budget: DEFAULT_PASS_BUDGET,
            chunk_rows: CHUNK_ROWS,
            flush_rows: config.writer_batch.max_rows.max(1),
        }
    }

    /// Runs time-based retention for all three windows, enforces the size
    /// cap if the live data is still too large afterwards, prunes series
    /// that no longer have any data, then reclaims free pages and
    /// checkpoints once. `now` is taken as a parameter (rather than read
    /// internally) so tests can drive retention with synthetic timestamps.
    ///
    /// `_db_path` is unused: size is measured from the database's pages.
    pub async fn run_once(
        &self,
        writer: &StoreWriter,
        _db_path: &Path,
        now: Timestamp,
    ) -> Result<RetentionStats, StoreError> {
        let raw_cutoff_ms = to_unix_ms(now - self.raw_retention);
        let rollup_1m_cutoff_ms = to_unix_ms(now - self.rollup_1m_retention);
        let rollup_1h_cutoff_ms = to_unix_ms(now - self.rollup_1h_retention);

        let mut stats = RetentionStats::default();
        let windows: [(TimedTable, i64, StatSlot); 6] = [
            (SAMPLES_RAW, raw_cutoff_ms, |s| &mut s.raw_deleted),
            (ROLLUP_1M, rollup_1m_cutoff_ms, |s| &mut s.rollup_1m_deleted),
            (ROLLUP_1H, rollup_1h_cutoff_ms, |s| &mut s.rollup_1h_deleted),
            (PROCESS_USAGE_10S, raw_cutoff_ms, |s| {
                &mut s.process_usage_10s_deleted
            }),
            (PROCESS_USAGE_1M, rollup_1m_cutoff_ms, |s| {
                &mut s.process_usage_1m_deleted
            }),
            (PROCESS_USAGE_1H, rollup_1h_cutoff_ms, |s| {
                &mut s.process_usage_1h_deleted
            }),
        ];
        for (table, before_ms, slot) in windows {
            *slot(&mut stats) += self.delete_older(writer, table, before_ms).await?;
        }

        let deadline = Instant::now() + self.pass_budget;
        self.trim_to_size_cap(writer, &mut stats, now, deadline)
            .await?;
        stats.orphan_series_pruned = self.prune_orphan_series(writer, now).await?;
        stats.orphan_process_apps_pruned = self.prune_orphan_process_apps(writer, now).await?;
        stats.pages_reclaimed = self.reclaim_until(writer, deadline).await?;
        writer.checkpoint().await?;
        Ok(stats)
    }

    /// Deletes every row of `table` older than `before_ms`, in chunks of
    /// about [`Self::chunk_rows`]. Returns the number deleted.
    async fn delete_older(
        &self,
        writer: &StoreWriter,
        table: TimedTable,
        before_ms: i64,
    ) -> Result<i64, StoreError> {
        let max_rows = self.chunk_rows;
        let mut deleted = 0;
        let mut from = Some(i64::MIN);
        while let Some(start) = from {
            let (rows, next) = writer
                .submit_rows_returning(self.flush_rows, move |tx| {
                    table.delete_older_chunk(tx, start, before_ms, max_rows)
                })
                .await?;
            deleted += rows as i64;
            from = next;
        }
        Ok(deleted)
    }

    /// Deletes `series_metadata` rows that no `samples_raw`, `rollup_1m` or
    /// `rollup_1h` row references, other than those registered within
    /// [`Self::orphan_series_grace`] of `now`. Returns the number deleted.
    ///
    /// Runs on the single writer, so it is ordered against sample writes:
    /// `MetricsRepo::insert_samples` checks its series still exist in the
    /// same transaction and reports any that were pruned instead of failing,
    /// leaving re-registration to the caller.
    pub async fn prune_orphan_series(
        &self,
        writer: &StoreWriter,
        now: Timestamp,
    ) -> Result<i64, StoreError> {
        let registered_before_ms = to_unix_ms(now - self.orphan_series_grace);
        writer
            .submit_rows_returning(self.flush_rows, move |tx| {
                let n = tx.execute(
                    "DELETE FROM series_metadata
                     WHERE created_at_unix_ms < ?1
                       AND NOT EXISTS (SELECT 1 FROM samples_raw WHERE series_id = series_metadata.id)
                       AND NOT EXISTS (SELECT 1 FROM rollup_1m WHERE series_id = series_metadata.id)
                       AND NOT EXISTS (SELECT 1 FROM rollup_1h WHERE series_id = series_metadata.id)",
                    rusqlite::params![registered_before_ms],
                )?;
                Ok(n as i64)
            })
            .await
    }

    /// Deletes `process_apps` rows no usage row references, other than apps
    /// seen within [`Self::orphan_series_grace`] of `now`; the reserved
    /// `Other` and `Total` rows stay. Returns the number deleted.
    pub async fn prune_orphan_process_apps(
        &self,
        writer: &StoreWriter,
        now: Timestamp,
    ) -> Result<i64, StoreError> {
        let seen_before_ms = to_unix_ms(now - self.orphan_series_grace);
        writer
            .submit_rows_returning(self.flush_rows, move |tx| {
                let n = tx.execute(
                    "DELETE FROM process_apps
                     WHERE id > 2 AND last_seen_unix_ms < ?1
                       AND id NOT IN (
                           SELECT app_id FROM process_usage_10s
                           UNION SELECT app_id FROM process_usage_1m
                           UNION SELECT app_id FROM process_usage_1h)",
                    rusqlite::params![seen_before_ms],
                )?;
                Ok(n as i64)
            })
            .await
    }

    /// While the live data (pages in use) is over
    /// [`Self::max_db_size_bytes`], trims in [`SIZE_CAP_TRIM_ORDER`] -
    /// deleting the oldest time step of one table at a time across all its
    /// series before moving on to the next table - then reclaims the freed
    /// pages and checkpoints once. Stops after [`Self::pass_budget`]; the
    /// next pass carries on.
    ///
    /// `_db_path` is unused: size is measured from the database's pages.
    pub async fn enforce_size_cap(
        &self,
        writer: &StoreWriter,
        _db_path: &Path,
        stats: &mut RetentionStats,
    ) -> Result<(), StoreError> {
        let deadline = Instant::now() + self.pass_budget;
        self.trim_to_size_cap(writer, stats, uplink_core::time::now(), deadline)
            .await?;
        stats.pages_reclaimed += self.reclaim_until(writer, deadline).await?;
        writer.checkpoint().await
    }

    async fn trim_to_size_cap(
        &self,
        writer: &StoreWriter,
        stats: &mut RetentionStats,
        now: Timestamp,
        deadline: Instant,
    ) -> Result<(), StoreError> {
        let cap = self.max_db_size_bytes;
        let now_ms = to_unix_ms(now);
        for table in SIZE_CAP_TRIM_ORDER {
            let mut step_ms = match table {
                CapTable::Timed(timed, _) => timed.step_ms,
                CapTable::History(_) => 0,
            };
            loop {
                if Instant::now() >= deadline {
                    return Ok(());
                }
                let chunk = writer
                    .submit_rows_returning(self.flush_rows, move |tx| {
                        if live_bytes(tx)? <= cap {
                            return Ok(CapChunk::UnderCap);
                        }
                        let trimmed = match table {
                            CapTable::Timed(timed, _) => timed.trim_oldest_step(tx, step_ms)?,
                            CapTable::History(history) => history.trim_oldest(tx, now_ms)?,
                        };
                        Ok(match trimmed {
                            None => CapChunk::Exhausted,
                            Some(rows) => CapChunk::Trimmed {
                                rows,
                                live_after: live_bytes(tx)?,
                            },
                        })
                    })
                    .await?;
                match chunk {
                    CapChunk::UnderCap => return Ok(()),
                    CapChunk::Exhausted => break,
                    CapChunk::Trimmed { rows, live_after } => {
                        match table {
                            CapTable::Timed(timed, slot) => {
                                *slot(stats) += rows as i64;
                                step_ms = next_trim_step(timed, step_ms, rows, self.chunk_rows);
                            }
                            CapTable::History(_) => stats.size_cap_history_trimmed += rows as i64,
                        }
                        if live_after <= cap {
                            return Ok(());
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Returns free pages to the file system in bounded writes until none
    /// are left or [`Self::pass_budget`] runs out. Only a store created with
    /// `auto_vacuum = INCREMENTAL` can; elsewhere free pages stay in the file
    /// for reuse and this returns 0. Returns the pages reclaimed; the file
    /// itself shrinks at the next checkpoint.
    pub async fn reclaim_free_pages(&self, writer: &StoreWriter) -> Result<i64, StoreError> {
        self.reclaim_until(writer, Instant::now() + self.pass_budget)
            .await
    }

    /// Always runs at least one write, so a pass whose trimming used up the
    /// budget still makes progress.
    async fn reclaim_until(
        &self,
        writer: &StoreWriter,
        deadline: Instant,
    ) -> Result<i64, StoreError> {
        let mut reclaimed = 0;
        loop {
            let (freed, left) = writer
                .submit_rows_returning(self.flush_rows, |tx| {
                    let mode: i64 = tx.query_row("PRAGMA auto_vacuum", [], |row| row.get(0))?;
                    let before = pragma_i64(tx, "freelist_count")?;
                    if mode != AUTO_VACUUM_INCREMENTAL || before == 0 {
                        return Ok((0, 0));
                    }
                    incremental_vacuum(tx, RECLAIM_PAGES_PER_WRITE)?;
                    let after = pragma_i64(tx, "freelist_count")?;
                    Ok((before - after, after))
                })
                .await?;
            reclaimed += freed;
            if freed <= 0 || left == 0 || Instant::now() >= deadline {
                return Ok(reclaimed);
            }
        }
    }
}

/// Outcome of one size cap write.
enum CapChunk {
    /// Live data was already within the cap; nothing was deleted.
    UnderCap,
    /// The table has no rows left to trim.
    Exhausted,
    Trimmed {
        rows: usize,
        live_after: u64,
    },
}

/// Scales the size cap's time step so the next write deletes about
/// `target_rows`, changing it at most eightfold per write so a sparse stretch
/// does not size the step for a dense one.
fn next_trim_step(table: TimedTable, step_ms: i64, deleted: usize, target_rows: usize) -> i64 {
    let step = i128::from(step_ms);
    let scaled = step * target_rows as i128 / deleted.max(1) as i128;
    let bounded = scaled.clamp(step / 8, step * 8);
    i64::try_from(bounded)
        .unwrap_or(MAX_TRIM_STEP_MS)
        .clamp(table.step_ms, MAX_TRIM_STEP_MS)
}

impl TimedTable {
    /// `WHERE <partition> = :partition` for partitioned tables.
    fn partition_filter(&self) -> String {
        self.partition
            .map(|column| format!(" WHERE {column} = :partition"))
            .unwrap_or_default()
    }

    /// `<partition> = :partition AND ` for partitioned tables.
    fn partition_and(&self) -> String {
        self.partition
            .map(|column| format!("{column} = :partition AND "))
            .unwrap_or_default()
    }

    fn next_partition_sql(&self) -> Option<String> {
        self.partition.map(|column| {
            format!(
                "SELECT MIN({column}) FROM {} WHERE {column} >= :from",
                self.name
            )
        })
    }

    fn oldest_sql(&self) -> String {
        format!(
            "SELECT MIN({}) FROM {}{}",
            self.ts,
            self.name,
            self.partition_filter()
        )
    }

    /// Time of the `:offset`-th (0-based) row older than `:before`.
    fn boundary_sql(&self) -> String {
        format!(
            "SELECT {ts} FROM {} WHERE {}{ts} < :before ORDER BY {ts} LIMIT 1 OFFSET :offset",
            self.name,
            self.partition_and(),
            ts = self.ts
        )
    }

    fn delete_sql(&self) -> String {
        format!(
            "DELETE FROM {} WHERE {}{} < :before",
            self.name,
            self.partition_and(),
            self.ts
        )
    }

    /// Prepends `:partition` for partitioned tables.
    fn params<'a>(
        &self,
        partition: &'a i64,
        rest: &[(&'a str, &'a dyn ToSql)],
    ) -> Vec<(&'a str, &'a dyn ToSql)> {
        let mut params = Vec::with_capacity(rest.len() + 1);
        if self.partition.is_some() {
            params.push((":partition", partition as &dyn ToSql));
        }
        params.extend_from_slice(rest);
        params
    }

    /// First partition value at or above `from`, or `None` past the last.
    /// An unpartitioned table has the single partition 0.
    fn next_partition(&self, tx: &Transaction<'_>, from: i64) -> rusqlite::Result<Option<i64>> {
        match self.next_partition_sql() {
            Some(sql) => tx
                .prepare_cached(&sql)?
                .query_row(named_params! { ":from": from }, |row| row.get(0)),
            None => Ok((from <= 0).then_some(0)),
        }
    }

    fn oldest_in(&self, tx: &Transaction<'_>, partition: i64) -> rusqlite::Result<Option<i64>> {
        tx.prepare_cached(&self.oldest_sql())?
            .query_row(&*self.params(&partition, &[]), |row| row.get(0))
    }

    fn delete_before(
        &self,
        tx: &Transaction<'_>,
        partition: i64,
        before_ms: i64,
    ) -> rusqlite::Result<usize> {
        tx.prepare_cached(&self.delete_sql())?
            .execute(&*self.params(&partition, &[(":before", &before_ms)]))
    }

    /// From partition `from` on, deletes rows older than `before_ms` until
    /// about `max_rows` are gone. Rows sharing a timestamp go together, so a
    /// chunk can run slightly over. Returns the rows deleted and the
    /// partition to resume from, `None` once every partition is done.
    fn delete_older_chunk(
        &self,
        tx: &Transaction<'_>,
        mut from: i64,
        before_ms: i64,
        max_rows: usize,
    ) -> rusqlite::Result<(usize, Option<i64>)> {
        let mut deleted = 0;
        loop {
            let Some(partition) = self.next_partition(tx, from)? else {
                return Ok((deleted, None));
            };
            let budget = max_rows.saturating_sub(deleted).max(1);
            let offset = i64::try_from(budget - 1).unwrap_or(i64::MAX);
            let boundary: Option<i64> = tx
                .prepare_cached(&self.boundary_sql())?
                .query_row(
                    &*self.params(&partition, &[(":before", &before_ms), (":offset", &offset)]),
                    |row| row.get(0),
                )
                .optional()?;
            match boundary {
                // At least `budget` rows are older: delete up to that one and
                // come back to this partition in the next chunk.
                Some(ts) => {
                    deleted += self.delete_before(tx, partition, ts.saturating_add(1))?;
                    return Ok((deleted, Some(partition)));
                }
                None => {
                    deleted += self.delete_before(tx, partition, before_ms)?;
                    let Some(next) = partition.checked_add(1) else {
                        return Ok((deleted, None));
                    };
                    if deleted >= max_rows {
                        return Ok((deleted, Some(next)));
                    }
                    from = next;
                }
            }
        }
    }

    /// Deletes the table's oldest `step_ms`, measured from its oldest row
    /// across every partition. Returns the rows deleted, `None` if the table
    /// is empty.
    fn trim_oldest_step(
        &self,
        tx: &Transaction<'_>,
        step_ms: i64,
    ) -> rusqlite::Result<Option<usize>> {
        let mut oldest = Vec::new();
        let mut from = i64::MIN;
        while let Some(partition) = self.next_partition(tx, from)? {
            if let Some(ts) = self.oldest_in(tx, partition)? {
                oldest.push((partition, ts));
            }
            match partition.checked_add(1) {
                Some(next) => from = next,
                None => break,
            }
        }
        let Some(first) = oldest.iter().map(|(_, ts)| *ts).min() else {
            return Ok(None);
        };
        let before_ms = first.saturating_add(step_ms);
        let mut deleted = 0;
        for (partition, ts) in oldest {
            if ts < before_ms {
                deleted += self.delete_before(tx, partition, before_ms)?;
            }
        }
        Ok(Some(deleted))
    }
}

fn pragma_i64(conn: &Connection, name: &str) -> rusqlite::Result<i64> {
    conn.query_row(&format!("PRAGMA {name}"), [], |row| row.get(0))
}

/// Bytes of pages in use: the file size less its free pages, and what the
/// file shrinks to once those are reclaimed.
fn live_bytes(conn: &Connection) -> rusqlite::Result<u64> {
    let used = pragma_i64(conn, "page_count")? - pragma_i64(conn, "freelist_count")?;
    let page_size = pragma_i64(conn, "page_size")?;
    Ok(u64::try_from(used.max(0) * page_size).unwrap_or(0))
}

/// Returns up to `pages` free pages to the file system. The pragma yields a
/// row per page and stops at the first row left unread, so every row is
/// read.
fn incremental_vacuum(conn: &Connection, pages: u32) -> rusqlite::Result<()> {
    let mut statement = conn.prepare(&format!("PRAGMA incremental_vacuum({pages})"))?;
    let mut rows = statement.query([])?;
    while rows.next()?.is_some() {}
    Ok(())
}

/// Event log retention: events older than `max_age` go first, then the
/// oldest beyond the newest `max_rows`. Separate from [`RetentionJob`]
/// because the event log is bounded by row count rather than the database
/// size cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventsRetention {
    pub max_age: time::Duration,
    pub max_rows: u64,
}

impl Default for EventsRetention {
    fn default() -> Self {
        Self {
            max_age: time::Duration::days(90),
            max_rows: 50_000,
        }
    }
}

impl EventsRetention {
    /// Prunes once against `now` (a parameter so tests can use synthetic
    /// time).
    pub async fn run_once(
        &self,
        repo: &crate::repos::events::EventsRepo,
        now: Timestamp,
    ) -> Result<crate::repos::events::EventsPruneStats, StoreError> {
        repo.prune(to_unix_ms(now - self.max_age), self.max_rows)
            .await
    }
}

/// Route change history retention: `path_changed` reachability events older
/// than `max_age` are deleted; every other event kind is left alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PathHistoryRetention {
    pub max_age: time::Duration,
}

impl Default for PathHistoryRetention {
    fn default() -> Self {
        Self {
            max_age: time::Duration::days(90),
        }
    }
}

impl PathHistoryRetention {
    /// Prunes once against `now` (a parameter so tests can use synthetic
    /// time). Returns the number of rows deleted.
    pub async fn run_once(
        &self,
        repo: &crate::repos::probes::ProbesRepo,
        now: Timestamp,
    ) -> Result<u64, StoreError> {
        repo.prune_path_changes(to_unix_ms(now - self.max_age))
            .await
    }
}

/// Network connection history retention: `network_flows_1m` buckets older
/// than `max_age` are deleted; app identities stay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetworkHistoryRetention {
    pub max_age: time::Duration,
}

impl Default for NetworkHistoryRetention {
    fn default() -> Self {
        Self {
            max_age: time::Duration::days(14),
        }
    }
}

impl NetworkHistoryRetention {
    /// Prunes once against `now` (a parameter so tests can use synthetic
    /// time). Returns the number of rows deleted.
    pub async fn run_once(
        &self,
        repo: &crate::repos::network::NetworkRepo,
        now: Timestamp,
    ) -> Result<u64, StoreError> {
        repo.prune_flows(to_unix_ms(now - self.max_age)).await
    }
}

/// Reachability retention: probe runs (and their hops) older than
/// `detail_max_age`, and incident events older than `events_max_age` other
/// than route changes, which [`PathHistoryRetention`] owns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReachabilityRetention {
    pub detail_max_age: time::Duration,
    pub events_max_age: time::Duration,
}

impl Default for ReachabilityRetention {
    fn default() -> Self {
        Self {
            detail_max_age: time::Duration::days(30),
            events_max_age: time::Duration::days(90),
        }
    }
}

/// Rows deleted by one [`ReachabilityRetention::run_once`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ReachabilityPruneStats {
    pub runs: u64,
    pub events: u64,
}

impl ReachabilityRetention {
    /// Prunes once against `now` (a parameter so tests can use synthetic
    /// time).
    pub async fn run_once(
        &self,
        repo: &crate::repos::probes::ProbesRepo,
        now: Timestamp,
    ) -> Result<ReachabilityPruneStats, StoreError> {
        Ok(ReachabilityPruneStats {
            runs: repo
                .prune_probe_runs(to_unix_ms(now - self.detail_max_age))
                .await?,
            events: repo
                .prune_events(to_unix_ms(now - self.events_max_age))
                .await?,
        })
    }
}

fn std_to_time_duration(d: std::time::Duration) -> time::Duration {
    time::Duration::try_from(d).unwrap_or(time::Duration::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::StoreConfig;
    use crate::test_support::open_test_store_at;
    use rusqlite::params;
    use tempfile::tempdir;

    #[tokio::test]
    async fn deletes_rows_older_than_each_retention_window_and_keeps_newer_rows() {
        let dir = tempdir().expect("tempdir");
        let db_path = dir.path().join("store.db");
        let store = open_test_store_at(&db_path).await;

        let now = uplink_core::time::now();
        let series_id = store
            .metrics()
            .upsert_series("resources", None, "cpu_percent", "gauge", None, now)
            .await
            .expect("upsert series");

        let old_raw = now - time::Duration::hours(25);
        let new_raw = now - time::Duration::hours(1);
        store
            .metrics()
            .insert_sample(series_id, old_raw, 1.0)
            .await
            .expect("old raw");
        store
            .metrics()
            .insert_sample(series_id, new_raw, 2.0)
            .await
            .expect("new raw");

        // Insert rollup rows directly (bypassing the rollup job, which is
        // tested separately) to exercise rollup retention windows.
        let old_1m = now - time::Duration::days(31);
        let new_1m = now - time::Duration::days(1);
        let old_1h = now - time::Duration::days(366);
        let new_1h = now - time::Duration::days(2);
        for (table, ts) in [("rollup_1m", old_1m), ("rollup_1m", new_1m)] {
            insert_rollup_row(&store, table, series_id, ts).await;
        }
        for (table, ts) in [("rollup_1h", old_1h), ("rollup_1h", new_1h)] {
            insert_rollup_row(&store, table, series_id, ts).await;
        }

        let job = RetentionJob::new(&StoreConfig::at_path(&db_path));
        let stats = job
            .run_once(store.writer(), &db_path, now)
            .await
            .expect("run retention");

        assert_eq!(stats.raw_deleted, 1);
        assert_eq!(stats.rollup_1m_deleted, 1);
        assert_eq!(stats.rollup_1h_deleted, 1);

        let raw_count: i64 = store
            .reader_for_test()
            .query_row("SELECT COUNT(*) FROM samples_raw", [], |r| r.get(0))
            .expect("count raw");
        assert_eq!(raw_count, 1, "only the newer raw sample should survive");
    }

    #[tokio::test]
    async fn prunes_series_left_without_data_and_keeps_rollup_only_and_new_series() {
        let dir = tempdir().expect("tempdir");
        let db_path = dir.path().join("store.db");
        let store = open_test_store_at(&db_path).await;
        let metrics = store.metrics();

        let now = uplink_core::time::now();
        let registered = now - time::Duration::days(2);
        let series = |name: &'static str, created_at: Timestamp| {
            let metrics = metrics.clone();
            async move {
                metrics
                    .upsert_series("resources", None, name, "gauge", None, created_at)
                    .await
                    .expect("upsert series")
            }
        };
        let aged_out = series("disk.read[Data]", registered).await;
        let minute_only = series("disk.read[D:]", registered).await;
        let hour_only = series("disk.read[E:]", registered).await;
        let live = series("cpu.total", registered).await;
        let just_registered = series("gpu.util", now - time::Duration::minutes(1)).await;

        metrics
            .insert_sample(aged_out, now - time::Duration::hours(25), 1.0)
            .await
            .expect("old raw");
        metrics
            .insert_sample(live, now - time::Duration::hours(1), 1.0)
            .await
            .expect("new raw");
        insert_rollup_row(
            &store,
            "rollup_1m",
            minute_only,
            now - time::Duration::days(1),
        )
        .await;
        insert_rollup_row(
            &store,
            "rollup_1h",
            hour_only,
            now - time::Duration::days(2),
        )
        .await;

        let stats = RetentionJob::new(&StoreConfig::at_path(&db_path))
            .run_once(store.writer(), &db_path, now)
            .await
            .expect("run retention");

        assert_eq!(stats.raw_deleted, 1);
        assert_eq!(stats.orphan_series_pruned, 1);
        let mut kept: Vec<i64> = metrics
            .list_series("resources")
            .expect("list")
            .into_iter()
            .map(|row| row.id)
            .collect();
        kept.sort_unstable();
        assert_eq!(kept, vec![minute_only, hour_only, live, just_registered]);
    }

    /// A caller holding a pruned series id gets it reported back instead of
    /// a foreign key failure, which would also fail every write batched with
    /// it, and re-registering gives a fresh id that accepts the samples.
    #[tokio::test]
    async fn a_pruned_series_id_is_reported_and_re_registered_on_the_next_write() {
        use crate::repos::metrics::Sample;

        let store = crate::test_support::open_test_store().await;
        let metrics = store.metrics();
        let now = uplink_core::time::now();
        let register = |name: &'static str| {
            let metrics = metrics.clone();
            async move {
                metrics
                    .upsert_series("resources", None, name, "gauge", None, now)
                    .await
                    .expect("upsert series")
            }
        };
        let stale = register("disk.read[Data]").await;
        let other = register("cpu.total").await;
        let sample = |series_id: i64, offset_ms: i64, value: f64| Sample {
            series_id,
            ts: now + time::Duration::milliseconds(offset_ms),
            value,
        };
        assert!(metrics
            .insert_samples(vec![sample(other, 0, 1.0)])
            .await
            .expect("seed other")
            .is_complete());

        let mut job = RetentionJob::new(store.config());
        job.orphan_series_grace = time::Duration::ZERO;
        let pruned = job
            .prune_orphan_series(store.writer(), now + time::Duration::seconds(1))
            .await
            .expect("prune");
        assert_eq!(pruned, 1, "only the series without samples goes");
        assert_eq!(
            metrics
                .find_series("resources", None, "disk.read[Data]")
                .expect("find"),
            None
        );

        let (with_stale, unrelated) = tokio::join!(
            metrics.insert_samples(vec![sample(other, 500, 2.0), sample(stale, 500, 3.0)]),
            metrics.insert_samples(vec![sample(other, 250, 4.0)]),
        );
        assert_eq!(with_stale.expect("stale write").missing_series, vec![stale]);
        assert!(
            unrelated
                .expect("a write batched with it commits")
                .is_complete(),
            "the unrelated write is unaffected"
        );
        let other_values: Vec<f64> = metrics
            .query_series(
                other,
                crate::query::TimeRange::new(now, now + time::Duration::seconds(1)),
                10,
            )
            .expect("query")
            .into_iter()
            .map(|p| p.value)
            .collect();
        assert_eq!(
            other_values,
            vec![1.0, 4.0],
            "nothing from the write naming a pruned series landed"
        );

        let fresh = register("disk.read[Data]").await;
        assert_ne!(fresh, stale, "a pruned id is never reused");
        assert!(metrics
            .insert_samples(vec![sample(fresh, 500, 3.0)])
            .await
            .expect("retry")
            .is_complete());
        assert_eq!(
            metrics
                .find_series("resources", None, "disk.read[Data]")
                .expect("find"),
            Some(fresh)
        );
    }

    async fn insert_rollup_row(
        store: &crate::Store,
        table: &str,
        series_id: i64,
        bucket_start: Timestamp,
    ) {
        let bucket_ms = crate::timeutil::to_unix_ms(bucket_start);
        let sql = format!(
            "INSERT INTO {table} (series_id, bucket_start_unix_ms, min_value, max_value, avg_value, last_value)
             VALUES (?1, ?2, 0, 0, 0, 0)"
        );
        store
            .writer()
            .submit(move |tx| {
                tx.execute(&sql, params![series_id, bucket_ms])?;
                Ok(())
            })
            .await
            .expect("insert rollup row");
    }

    #[tokio::test]
    async fn events_retention_defaults_and_prunes_by_age() {
        use crate::repos::events::{EventCriticality, NewEvent};

        let policy = EventsRetention::default();
        assert_eq!(policy.max_age, time::Duration::days(90));
        assert_eq!(policy.max_rows, 50_000);

        let store = crate::test_support::open_test_store().await;
        let now = uplink_core::time::now();
        for age in [time::Duration::days(91), time::Duration::days(1)] {
            store
                .events()
                .insert(NewEvent {
                    ts_unix_ms: crate::timeutil::to_unix_ms(now - age),
                    kind: "install_added".into(),
                    criticality: EventCriticality::Event,
                    title: "t".into(),
                    summary: "s".into(),
                    details: None,
                    source_ref: None,
                    dedup_key: None,
                    fields: Vec::new(),
                    path: None,
                })
                .await
                .expect("insert");
        }
        let stats = policy.run_once(&store.events(), now).await.expect("prune");
        assert_eq!(stats.aged_out, 1);
        assert_eq!(stats.over_cap, 0);
        assert_eq!(store.events().max_id().expect("max"), 2);
    }

    #[tokio::test]
    async fn path_history_retention_prunes_only_old_path_changes() {
        use crate::query::{RowQuery, TimeRange};
        use crate::repos::probes::ReachabilityEventRow;

        let policy = PathHistoryRetention::default();
        assert_eq!(policy.max_age, time::Duration::days(90));

        let store = crate::test_support::open_test_store().await;
        let now = uplink_core::time::now();
        let at = |days: i64| crate::timeutil::to_unix_ms(now - time::Duration::days(days));
        for (kind, ts) in [
            ("path_changed", at(91)),
            ("path_changed", at(1)),
            ("endpoint_down", at(91)),
        ] {
            store
                .probes()
                .record_event(ReachabilityEventRow {
                    target_id: "t1".into(),
                    ts_unix_ms: ts,
                    kind: kind.into(),
                    summary: "s".into(),
                    event_json: "{}".into(),
                })
                .await
                .expect("record");
        }
        let deleted = policy.run_once(&store.probes(), now).await.expect("prune");
        assert_eq!(deleted, 1);
        let range = TimeRange::from_unix_ms(at(400), crate::timeutil::to_unix_ms(now) + 1);
        let left = store
            .probes()
            .query_events(None, RowQuery::new(range, 10))
            .expect("query");
        let mut kept: Vec<_> = left
            .iter()
            .map(|r| (r.kind.as_str(), r.ts_unix_ms))
            .collect();
        kept.sort();
        assert_eq!(
            kept,
            vec![("endpoint_down", at(91)), ("path_changed", at(1))]
        );
    }

    #[tokio::test]
    async fn network_history_retention_prunes_only_old_flow_buckets() {
        use crate::query::{RowQuery, TimeRange};
        use crate::repos::network::{FlowKey, FlowRow};

        let policy = NetworkHistoryRetention::default();
        assert_eq!(policy.max_age, time::Duration::days(14));

        let store = crate::test_support::open_test_store().await;
        let now = uplink_core::time::now();
        let at = |days: i64| crate::timeutil::to_unix_ms(now - time::Duration::days(days));
        let identity = uplink_core::identity::AppIdentity::new("/usr/bin/zed", None, None, now);
        store
            .app_identities()
            .upsert(&identity)
            .await
            .expect("identity");
        let flow = |bucket: i64| FlowRow {
            key: FlowKey {
                app_identity_id: identity.id.clone(),
                bucket_start_unix_ms: bucket,
                proto: "tcp".into(),
                remote_ip: Some("93.184.216.34".parse().unwrap()),
                remote_port: Some(443),
            },
            remote_host: None,
            remote_host_source: None,
            bytes_sent: Some(1),
            bytes_recv: Some(1),
            connection_count: 1,
            enrichment: None,
        };
        store
            .network()
            .accumulate(vec![flow(at(15)), flow(at(1))])
            .await
            .expect("accumulate");

        assert_eq!(
            policy.run_once(&store.network(), now).await.expect("prune"),
            1
        );
        let range = TimeRange::from_unix_ms(at(400), crate::timeutil::to_unix_ms(now) + 1);
        let left = store
            .network()
            .query_flows(RowQuery::new(range, 10), None)
            .expect("query");
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].key.bucket_start_unix_ms, at(1));
        assert_eq!(store.network().known_app_ids().expect("ids"), [identity.id]);
    }

    fn seed_run(started: i64) -> crate::repos::probes::ProbeRunRow {
        use crate::repos::probes::{PingSummaryRow, ProbeRunRow};
        ProbeRunRow {
            target_id: "t1".into(),
            started_unix_ms: started,
            finished_unix_ms: started,
            resolved_address: None,
            protocol: "icmp".into(),
            port: None,
            mode: "privileged".into(),
            ping: PingSummaryRow::default(),
            hops: Vec::new(),
            destination_reached: true,
            failure: None,
        }
    }

    #[tokio::test]
    async fn reachability_retention_uses_separate_windows_for_runs_and_events() {
        use crate::query::{RowQuery, TimeRange};
        use crate::repos::probes::ReachabilityEventRow;

        let policy = ReachabilityRetention::default();
        assert_eq!(policy.detail_max_age, time::Duration::days(30));
        assert_eq!(policy.events_max_age, time::Duration::days(90));

        let store = crate::test_support::open_test_store().await;
        let now = uplink_core::time::now();
        let at = |days: i64| crate::timeutil::to_unix_ms(now - time::Duration::days(days));
        for days in [31, 1] {
            store
                .probes()
                .record_run(seed_run(at(days)))
                .await
                .expect("run");
        }
        for (kind, ts) in [("high_latency", at(60)), ("high_latency", at(91))] {
            store
                .probes()
                .record_event(ReachabilityEventRow {
                    target_id: "t1".into(),
                    ts_unix_ms: ts,
                    kind: kind.into(),
                    summary: "s".into(),
                    event_json: "{}".into(),
                })
                .await
                .expect("event");
        }

        let stats = policy.run_once(&store.probes(), now).await.expect("prune");
        assert_eq!(stats, ReachabilityPruneStats { runs: 1, events: 1 });
        let range = TimeRange::from_unix_ms(at(400), crate::timeutil::to_unix_ms(now) + 1);
        let runs = store
            .probes()
            .query_runs("t1", RowQuery::new(range, 10))
            .expect("runs");
        assert_eq!(
            runs.iter().map(|r| r.started_unix_ms).collect::<Vec<_>>(),
            vec![at(1)]
        );
        let events = store
            .probes()
            .query_events(None, RowQuery::new(range, 10))
            .expect("events");
        assert_eq!(
            events.iter().map(|e| e.ts_unix_ms).collect::<Vec<_>>(),
            vec![at(60)]
        );
    }

    #[tokio::test]
    async fn size_cap_trims_probe_runs_after_samples_raw_and_before_rollups() {
        let dir = tempdir().expect("tempdir");
        let db_path = dir.path().join("store.db");
        let store = open_test_store_at(&db_path).await;

        let now = uplink_core::time::now();
        let base_ms = crate::timeutil::to_unix_ms(now);
        store
            .writer()
            .submit(move |tx| {
                for i in 0..2000i64 {
                    tx.execute(
                        "INSERT INTO probe_runs (target_id, started_unix_ms, details_json, success)
                         VALUES ('t1', ?1, ?2, 1)",
                        params![base_ms - i * 1000, "x".repeat(200)],
                    )?;
                }
                Ok(())
            })
            .await
            .expect("bulk insert runs");

        let mut config = StoreConfig::at_path(&db_path);
        config.max_db_size_bytes = 4096;
        let stats = RetentionJob::new(&config)
            .run_once(store.writer(), &db_path, now)
            .await
            .expect("run retention");

        assert!(
            stats.size_cap_probe_runs_trimmed > 0,
            "expected probe_runs to be trimmed under a tight size cap, got {stats:?}"
        );
        assert_eq!(stats.size_cap_samples_raw_trimmed, 0);
    }

    #[tokio::test]
    async fn size_cap_trims_samples_raw_before_rollups() {
        let dir = tempdir().expect("tempdir");
        let db_path = dir.path().join("store.db");
        let store = open_test_store_at(&db_path).await;

        let now = uplink_core::time::now();
        let series_id = store
            .metrics()
            .upsert_series("resources", None, "cpu_percent", "gauge", None, now)
            .await
            .expect("upsert series");

        // Insert enough raw samples (well within the 24h retention window,
        // so time-based retention won't remove them) that the size-cap
        // trimming path - not the retention-window path - is what removes
        // them. Inserted as one bulk write (rather than 2000 individually
        // awaited `insert_sample` calls) so this only exercises one
        // writer-batch flush instead of being throttled by the writer's
        // flush interval.
        let base_ms = crate::timeutil::to_unix_ms(now);
        store
            .writer()
            .submit(move |tx| {
                for i in 0..2000i64 {
                    tx.execute(
                        "INSERT INTO samples_raw (series_id, ts_unix_ms, value) VALUES (?1, ?2, ?3)",
                        params![series_id, base_ms - i * 1000, i as f64],
                    )?;
                }
                Ok(())
            })
            .await
            .expect("bulk insert samples");

        let mut config = StoreConfig::at_path(&db_path);
        // Cap far below the current on-disk size so the trim loop must run.
        config.max_db_size_bytes = 4096;
        let job = RetentionJob::new(&config);
        let stats = job
            .run_once(store.writer(), &db_path, now)
            .await
            .expect("run retention");

        assert!(
            stats.size_cap_samples_raw_trimmed > 0,
            "expected samples_raw to be trimmed under a tight size cap, got {stats:?}"
        );
    }

    fn insert_usage(tx: &rusqlite::Transaction<'_>, table: &str, bucket: i64, app: i64) {
        tx.execute(
            &format!("INSERT INTO {table} VALUES (0, ?1, ?2, 1.0, 1.0)"),
            params![bucket, app],
        )
        .expect("insert usage row");
    }

    fn usage_count(store: &crate::Store, table: &str) -> i64 {
        store
            .reader_for_test()
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .expect("count")
    }

    #[tokio::test]
    async fn process_usage_follows_each_retention_window_and_orphan_apps_are_pruned() {
        let dir = tempdir().expect("tempdir");
        let db_path = dir.path().join("store.db");
        let store = open_test_store_at(&db_path).await;
        let now = uplink_core::time::now();
        let job = RetentionJob::new(&StoreConfig::at_path(&db_path));
        let ms = |d: time::Duration| to_unix_ms(now - d);
        let (raw_old, raw_new) = (
            ms(job.raw_retention + time::Duration::hours(1)),
            ms(time::Duration::hours(1)),
        );
        let (m_old, m_new) = (
            ms(job.rollup_1m_retention + time::Duration::hours(1)),
            ms(time::Duration::hours(2)),
        );
        let (h_old, h_new) = (
            ms(job.rollup_1h_retention + time::Duration::hours(1)),
            ms(time::Duration::hours(3)),
        );
        let long_ago = ms(time::Duration::days(1000));
        let recent = ms(time::Duration::minutes(1));
        store
            .writer()
            .submit(move |tx| {
                for (id, key, seen) in [
                    (10, "kept", recent),
                    (11, "gone", long_ago),
                    (12, "fresh", recent),
                ] {
                    tx.execute(
                        "INSERT INTO process_apps (id, app_key, label, kind, last_seen_unix_ms)
                         VALUES (?1, ?2, ?2, 'app', ?3)",
                        params![id, key, seen],
                    )?;
                }
                insert_usage(tx, "process_usage_10s", raw_old, 10);
                insert_usage(tx, "process_usage_10s", raw_new, 10);
                insert_usage(tx, "process_usage_1m", m_old, 10);
                insert_usage(tx, "process_usage_1m", m_new, 10);
                insert_usage(tx, "process_usage_1h", h_old, 10);
                insert_usage(tx, "process_usage_1h", h_new, 10);
                Ok(())
            })
            .await
            .expect("seed");

        let stats = job
            .run_once(store.writer(), &db_path, now)
            .await
            .expect("run retention");

        assert_eq!(stats.process_usage_10s_deleted, 1);
        assert_eq!(stats.process_usage_1m_deleted, 1);
        assert_eq!(stats.process_usage_1h_deleted, 1);
        for table in ["process_usage_10s", "process_usage_1m", "process_usage_1h"] {
            assert_eq!(usage_count(&store, table), 1, "{table}");
        }
        assert_eq!(stats.orphan_process_apps_pruned, 1);
        let keys: Vec<String> = store
            .reader_for_test()
            .prepare("SELECT app_key FROM process_apps ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(keys, ["__other", "__total", "kept", "fresh"]);
    }

    #[tokio::test]
    async fn size_cap_trims_process_usage_after_samples_raw_and_before_probe_runs() {
        let dir = tempdir().expect("tempdir");
        let db_path = dir.path().join("store.db");
        let store = open_test_store_at(&db_path).await;
        let now = uplink_core::time::now();
        let base = to_unix_ms(now);
        store
            .writer()
            .submit(move |tx| {
                tx.execute(
                    "INSERT INTO process_apps (id, app_key, label, kind, last_seen_unix_ms)
                     VALUES (10, 'a', 'a', 'app', ?1)",
                    params![base],
                )?;
                for i in 0..2000i64 {
                    insert_usage(tx, "process_usage_10s", base - i * 10_000, 10);
                }
                tx.execute(
                    "INSERT INTO probe_runs (target_id, started_unix_ms, success) VALUES ('t', ?1, 1)",
                    params![base],
                )?;
                Ok(())
            })
            .await
            .expect("seed");

        let mut config = StoreConfig::at_path(&db_path);
        config.max_db_size_bytes = 4096;
        let stats = RetentionJob::new(&config)
            .run_once(store.writer(), &db_path, now)
            .await
            .expect("run retention");

        assert!(stats.size_cap_process_usage_10s_trimmed > 0, "{stats:?}");
        assert_eq!(stats.size_cap_samples_raw_trimmed, 0);
    }

    fn reader_pragma(store: &crate::Store, name: &str) -> i64 {
        pragma_i64(&store.reader_for_test(), name).expect("pragma")
    }

    fn live(store: &crate::Store) -> u64 {
        live_bytes(&store.reader_for_test()).expect("live bytes")
    }

    fn file_bytes(db_path: &Path) -> u64 {
        let mut wal = db_path.as_os_str().to_owned();
        wal.push("-wal");
        std::fs::metadata(db_path).expect("db file").len()
            + std::fs::metadata(wal).map(|m| m.len()).unwrap_or(0)
    }

    async fn register_series(store: &crate::Store, count: usize, now: Timestamp) -> Vec<i64> {
        let mut ids = Vec::with_capacity(count);
        for i in 0..count {
            ids.push(
                store
                    .metrics()
                    .upsert_series("resources", None, &format!("s{i}"), "gauge", None, now)
                    .await
                    .expect("upsert series"),
            );
        }
        ids
    }

    /// One raw sample per second per series over `[start_ms, start_ms + seconds s)`.
    async fn seed_raw(store: &crate::Store, series: &[i64], start_ms: i64, seconds: i64) {
        let series = series.to_vec();
        store
            .writer()
            .submit(move |tx| {
                let mut insert = tx.prepare(
                    "INSERT INTO samples_raw (series_id, ts_unix_ms, value) VALUES (?1, ?2, ?3)",
                )?;
                for i in 0..seconds {
                    for id in &series {
                        insert.execute(params![id, start_ms + i * 1000, i as f64])?;
                    }
                }
                Ok(())
            })
            .await
            .expect("seed samples_raw");
    }

    /// Per series: oldest timestamp, newest timestamp, row count.
    fn raw_spans(store: &crate::Store) -> Vec<(i64, i64, i64)> {
        store
            .reader_for_test()
            .prepare(
                "SELECT MIN(ts_unix_ms), MAX(ts_unix_ms), COUNT(*) FROM samples_raw
                 GROUP BY series_id ORDER BY series_id",
            )
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    #[tokio::test]
    async fn retention_deletes_series_by_series_in_bounded_chunks() {
        let dir = tempdir().expect("tempdir");
        let db_path = dir.path().join("store.db");
        let store = open_test_store_at(&db_path).await;
        let now = uplink_core::time::now();
        let series = register_series(&store, 3, now).await;
        let old_start = to_unix_ms(now - time::Duration::hours(30));
        seed_raw(&store, &series, old_start, 500).await;
        seed_raw(
            &store,
            &series,
            to_unix_ms(now - time::Duration::hours(1)),
            5,
        )
        .await;
        store
            .writer()
            .submit(move |tx| {
                tx.execute(
                    "INSERT INTO process_apps (id, app_key, label, kind, last_seen_unix_ms)
                     VALUES (10, 'a', 'a', 'app', ?1)",
                    params![to_unix_ms(now)],
                )?;
                for metric in [0, 1] {
                    for i in 0..300i64 {
                        tx.execute(
                            "INSERT INTO process_usage_10s VALUES (?1, ?2, 10, 1.0, 1.0)",
                            params![metric, old_start + i * 10_000],
                        )?;
                    }
                }
                Ok(())
            })
            .await
            .expect("seed usage");

        let mut job = RetentionJob::new(&StoreConfig::at_path(&db_path));
        job.chunk_rows = 70;
        let stats = job
            .run_once(store.writer(), &db_path, now)
            .await
            .expect("run retention");

        assert_eq!(stats.raw_deleted, 1500);
        assert_eq!(stats.process_usage_10s_deleted, 600);
        let newest = to_unix_ms(now - time::Duration::hours(1));
        assert_eq!(
            raw_spans(&store),
            vec![(newest, newest + 4000, 5); 3],
            "every series keeps exactly its newer samples"
        );
        assert_eq!(usage_count(&store, "process_usage_10s"), 0);
    }

    #[tokio::test]
    async fn a_new_store_shrinks_once_retention_reclaims_its_free_pages() {
        let dir = tempdir().expect("tempdir");
        let db_path = dir.path().join("store.db");
        let store = open_test_store_at(&db_path).await;
        assert_eq!(
            reader_pragma(&store, "auto_vacuum"),
            AUTO_VACUUM_INCREMENTAL
        );

        let now = uplink_core::time::now();
        let series = register_series(&store, 8, now).await;
        seed_raw(
            &store,
            &series,
            to_unix_ms(now - time::Duration::hours(30)),
            3000,
        )
        .await;
        store.writer().checkpoint().await.expect("checkpoint");
        let before = file_bytes(&db_path);

        let stats = RetentionJob::new(&StoreConfig::at_path(&db_path))
            .run_once(store.writer(), &db_path, now)
            .await
            .expect("run retention");

        assert_eq!(stats.raw_deleted, 24_000);
        assert!(stats.pages_reclaimed > 0, "{stats:?}");
        assert_eq!(reader_pragma(&store, "freelist_count"), 0);
        let after = file_bytes(&db_path);
        let page_size = reader_pragma(&store, "page_size") as u64;
        assert!(
            after + stats.pages_reclaimed as u64 * page_size <= before,
            "the file shrank by the reclaimed pages: {before} -> {after} bytes"
        );
    }

    /// A store created before incremental vacuum keeps its free pages in the
    /// file, so only a cap on live data can be met by trimming.
    #[tokio::test]
    async fn the_size_cap_trims_only_the_oldest_rows_and_stops_once_live_data_fits() {
        let dir = tempdir().expect("tempdir");
        let db_path = dir.path().join("store.db");
        {
            let conn = Connection::open(&db_path).expect("open");
            conn.execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE legacy_marker (x);")
                .expect("write an existing store");
        }
        let store = open_test_store_at(&db_path).await;
        assert_eq!(reader_pragma(&store, "auto_vacuum"), 0);

        let now = uplink_core::time::now();
        let series = register_series(&store, 8, now).await;
        let start = to_unix_ms(now - time::Duration::hours(2));
        let seconds = 3000;
        let before_raw = live(&store);
        seed_raw(&store, &series, start, seconds).await;
        let raw_bytes = live(&store) - before_raw;
        let rollup_series = series.clone();
        store
            .writer()
            .submit(move |tx| {
                for id in &rollup_series {
                    for hours_ago in 1..=48i64 {
                        tx.execute(
                            "INSERT INTO rollup_1h (series_id, bucket_start_unix_ms, min_value, max_value, avg_value, last_value)
                             VALUES (?1, ?2, 0, 0, 0, 0)",
                            params![id, to_unix_ms(now - time::Duration::hours(hours_ago))],
                        )?;
                    }
                }
                for i in 0..300 {
                    tx.execute(
                        "INSERT INTO settings (key, value, updated_at_unix_ms) VALUES (?1, ?2, 0)",
                        params![format!("filler{i}"), vec![7u8; 2000]],
                    )?;
                }
                Ok(())
            })
            .await
            .expect("fill");
        store
            .writer()
            .submit(|tx| {
                tx.execute("DELETE FROM settings WHERE key LIKE 'filler%'", [])
                    .map(drop)
            })
            .await
            .expect("free");
        let free_before = reader_pragma(&store, "freelist_count");
        assert!(free_before > 100, "{free_before} free pages");

        let mut job = RetentionJob::new(&StoreConfig::at_path(&db_path));
        job.max_db_size_bytes = live(&store) - raw_bytes / 2;
        job.chunk_rows = 400;
        let mut stats = RetentionStats::default();
        job.enforce_size_cap(store.writer(), &db_path, &mut stats)
            .await
            .expect("enforce size cap");

        assert!(live(&store) <= job.max_db_size_bytes);
        assert!(
            reader_pragma(&store, "freelist_count") >= free_before,
            "free pages stay in the file"
        );
        assert_eq!(stats.size_cap_rollup_1h_trimmed, 0, "{stats:?}");
        assert_eq!(usage_count(&store, "rollup_1h"), 8 * 48);

        let spans = raw_spans(&store);
        assert_eq!(spans.len(), 8, "every series keeps samples");
        let (oldest_left, newest, _) = spans[0];
        let end = start + (seconds - 1) * 1000;
        for (oldest, newest_left, count) in &spans {
            assert_eq!(
                (*oldest, *newest_left),
                (oldest_left, end),
                "the same oldest time step left every series"
            );
            assert_eq!(*count, (end - oldest_left) / 1000 + 1, "no gaps");
        }
        assert_eq!(newest, end);
        let kept = spans.iter().map(|(_, _, count)| count).sum::<i64>();
        assert_eq!(stats.size_cap_samples_raw_trimmed, 8 * seconds - kept);
        assert!(
            kept * 10 >= 8 * seconds * 3,
            "trimming stopped near the cap: kept {kept} of {} rows",
            8 * seconds
        );
    }

    #[tokio::test]
    async fn without_a_time_to_prune_by_only_the_size_cap_deletes() {
        let dir = tempdir().expect("tempdir");
        let db_path = dir.path().join("store.db");
        let store = open_test_store_at(&db_path).await;
        let now = uplink_core::time::now();
        let series = register_series(&store, 8, now).await;
        let start = to_unix_ms(now - time::Duration::days(3650));
        let seconds = 3000;
        let empty = live(&store);
        seed_raw(&store, &series, start, seconds).await;

        let mut job = RetentionJob::new(&StoreConfig::at_path(&db_path));
        let stats = job
            .run_once(store.writer(), &db_path, Timestamp::UNIX_EPOCH)
            .await
            .expect("run");
        assert_eq!(stats.size_cap_samples_raw_trimmed, 0);
        let count = |spans: Vec<(i64, i64, i64)>| spans.iter().map(|span| span.2).sum::<i64>();
        assert_eq!(count(raw_spans(&store)), 8 * seconds);

        job.max_db_size_bytes = empty + (live(&store) - empty) / 2;
        job.chunk_rows = 400;
        job.run_once(store.writer(), &db_path, Timestamp::UNIX_EPOCH)
            .await
            .expect("run");
        assert!(live(&store) <= job.max_db_size_bytes);
        for (oldest, newest, _) in raw_spans(&store) {
            assert!(oldest > start, "the oldest rows went");
            assert_eq!(newest, start + (seconds - 1) * 1000);
        }
    }

    #[test]
    fn every_retention_and_size_cap_statement_searches_a_key() {
        let conn = crate::schema::open_writer_connection(Path::new(":memory:")).expect("migrate");
        for table in SIZE_CAP_TRIM_ORDER {
            let CapTable::Timed(table, _) = table else {
                continue;
            };
            let mut statements = vec![table.oldest_sql(), table.boundary_sql(), table.delete_sql()];
            statements.extend(table.next_partition_sql());
            for sql in statements {
                let mut plan = conn
                    .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                    .expect("prepare plan");
                let nulls = vec![rusqlite::types::Null; plan.parameter_count()];
                let details: Vec<String> = plan
                    .query_map(rusqlite::params_from_iter(nulls), |row| row.get(3))
                    .expect("plan")
                    .collect::<rusqlite::Result<_>>()
                    .expect("plan rows");
                assert!(
                    details
                        .iter()
                        .any(|d| d.starts_with(&format!("SEARCH {}", table.name)))
                        && !details
                            .iter()
                            .any(|d| d.starts_with(&format!("SCAN {}", table.name))),
                    "{sql}: {details:?}"
                );
            }
        }
    }

    #[test]
    fn the_trim_step_follows_the_target_row_count_within_bounds() {
        assert_eq!(next_trim_step(SAMPLES_RAW, 10_000, 1_000, 2_000), 20_000);
        assert_eq!(next_trim_step(SAMPLES_RAW, 10_000, 1, 1_000_000), 80_000);
        assert_eq!(next_trim_step(SAMPLES_RAW, 80_000, 1_000_000, 1), 10_000);
        assert_eq!(next_trim_step(SAMPLES_RAW, 1_000, 1_000_000, 1), 1_000);
        assert_eq!(
            next_trim_step(ROLLUP_1H, MAX_TRIM_STEP_MS, 1, 1_000),
            MAX_TRIM_STEP_MS
        );
    }
}
