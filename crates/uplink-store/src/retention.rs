//! Retention job: deletes rows older than each table's retention window,
//! reclaims space via incremental vacuum, then (if the database is still
//! over its configured size cap) trims further, oldest-data-first.

use std::path::Path;

use rusqlite::params;
use uplink_core::time::Timestamp;

use crate::error::StoreError;
use crate::timeutil::to_unix_ms;
use crate::writer::StoreWriter;

/// Table trimming order once the size cap is exceeded after normal
/// time-based retention: `samples_raw` first (highest row count relative to
/// information density), then `probe_runs` (with its hops through the
/// foreign key cascade), then `rollup_1m`, then `network_flows_1m`, and
/// `rollup_1h` last since it is the most compact representation of the oldest
/// history.
const SIZE_CAP_TRIM_ORDER: [(&str, &str, &str); 5] = [
    ("samples_raw", "series_id", "ts_unix_ms"),
    ("probe_runs", "id", "started_unix_ms"),
    ("rollup_1m", "series_id", "bucket_start_unix_ms"),
    ("network_flows_1m", "id", "bucket_start_unix_ms"),
    ("rollup_1h", "series_id", "bucket_start_unix_ms"),
];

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
}

/// Configurable retention windows and size cap, mirroring
/// [`crate::config::StoreConfig`]'s defaults so the two stay in sync unless
/// a caller deliberately overrides one.
#[derive(Debug, Clone, Copy)]
pub struct RetentionJob {
    pub raw_retention: time::Duration,
    pub rollup_1m_retention: time::Duration,
    pub rollup_1h_retention: time::Duration,
    pub max_db_size_bytes: u64,
}

impl RetentionJob {
    pub fn new(config: &crate::config::StoreConfig) -> Self {
        Self {
            raw_retention: std_to_time_duration(config.raw_retention),
            rollup_1m_retention: std_to_time_duration(config.rollup_1m_retention),
            rollup_1h_retention: std_to_time_duration(config.rollup_1h_retention),
            max_db_size_bytes: config.max_db_size_bytes,
        }
    }

    /// Runs time-based retention for all three windows, then enforces the
    /// size cap if the database is still too large afterwards. `now` is
    /// taken as a parameter (rather than read internally) so tests can
    /// drive retention with synthetic timestamps.
    pub async fn run_once(
        &self,
        writer: &StoreWriter,
        db_path: &Path,
        now: Timestamp,
    ) -> Result<RetentionStats, StoreError> {
        let raw_cutoff_ms = to_unix_ms(now - self.raw_retention);
        let rollup_1m_cutoff_ms = to_unix_ms(now - self.rollup_1m_retention);
        let rollup_1h_cutoff_ms = to_unix_ms(now - self.rollup_1h_retention);

        let mut stats = writer
            .submit_returning(move |tx| {
                let raw_deleted = tx.execute(
                    "DELETE FROM samples_raw WHERE ts_unix_ms < ?1",
                    params![raw_cutoff_ms],
                )?;
                let rollup_1m_deleted = tx.execute(
                    "DELETE FROM rollup_1m WHERE bucket_start_unix_ms < ?1",
                    params![rollup_1m_cutoff_ms],
                )?;
                let rollup_1h_deleted = tx.execute(
                    "DELETE FROM rollup_1h WHERE bucket_start_unix_ms < ?1",
                    params![rollup_1h_cutoff_ms],
                )?;

                // `auto_vacuum = INCREMENTAL` was set at db creation
                // (see migrations/0001_init.sql); this reclaims the
                // freelist pages the deletes above just produced.
                tx.execute("PRAGMA incremental_vacuum", [])?;
                Ok(RetentionStats {
                    raw_deleted: raw_deleted as i64,
                    rollup_1m_deleted: rollup_1m_deleted as i64,
                    rollup_1h_deleted: rollup_1h_deleted as i64,
                    ..Default::default()
                })
            })
            .await?;
        checkpoint(writer).await?;

        self.enforce_size_cap(writer, db_path, &mut stats).await?;
        Ok(stats)
    }

    /// If `db_path`'s on-disk size is still over [`Self::max_db_size_bytes`]
    /// after time-based retention, trims further in
    /// [`SIZE_CAP_TRIM_ORDER`] - deleting the oldest rows of one table at a
    /// time (in bounded chunks, re-checking size after each chunk) before
    /// moving on to the next table.
    ///
    /// Size is measured as main db file + WAL sidecar file combined (WAL
    /// mode defers writes to the main file until a checkpoint), and each
    /// chunk delete is followed by a checkpoint so freed pages are both
    /// reclaimed (via `incremental_vacuum`) and visible in that combined
    /// on-disk size before the next iteration's check.
    pub async fn enforce_size_cap(
        &self,
        writer: &StoreWriter,
        db_path: &Path,
        stats: &mut RetentionStats,
    ) -> Result<(), StoreError> {
        const CHUNK_ROWS: i64 = 1000;
        checkpoint(writer).await?;

        for (table, id_col, ts_col) in SIZE_CAP_TRIM_ORDER {
            loop {
                let size = total_db_size_on_disk(db_path)?;
                if size <= self.max_db_size_bytes {
                    return Ok(());
                }

                let sql = format!(
                    "DELETE FROM {table} WHERE ({id_col}, {ts_col}) IN \
                     (SELECT {id_col}, {ts_col} FROM {table} ORDER BY {ts_col} ASC LIMIT ?1)"
                );
                let n = writer
                    .submit_returning(move |tx| {
                        let n = tx.execute(&sql, params![CHUNK_ROWS])?;
                        tx.execute("PRAGMA incremental_vacuum", [])?;
                        Ok(n as i64)
                    })
                    .await?;
                checkpoint(writer).await?;

                match table {
                    "samples_raw" => stats.size_cap_samples_raw_trimmed += n,
                    "probe_runs" => stats.size_cap_probe_runs_trimmed += n,
                    "rollup_1m" => stats.size_cap_rollup_1m_trimmed += n,
                    "network_flows_1m" => stats.size_cap_network_flows_trimmed += n,
                    "rollup_1h" => stats.size_cap_rollup_1h_trimmed += n,
                    _ => unreachable!("SIZE_CAP_TRIM_ORDER only names the tables above"),
                }
                if n == 0 {
                    // This table is exhausted; move on to the next one in
                    // the trim order.
                    break;
                }
            }
        }
        Ok(())
    }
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

/// Forces a WAL checkpoint via [`StoreWriter::checkpoint`], which runs it
/// between batched transactions. Necessary so on-disk size checks are
/// meaningful: in WAL mode, freshly written/deleted data lives in the `-wal`
/// sidecar file until checkpointed, so the main file's size alone
/// understates true usage until this runs.
async fn checkpoint(writer: &StoreWriter) -> Result<(), StoreError> {
    writer.checkpoint().await
}

/// Total on-disk footprint of the database: the main file plus its `-wal`
/// sidecar (present only while there are unchecked pointed frames).
fn total_db_size_on_disk(db_path: &Path) -> Result<u64, StoreError> {
    let mut size = std::fs::metadata(db_path)?.len();
    let wal_path = {
        let mut p = db_path.as_os_str().to_owned();
        p.push("-wal");
        std::path::PathBuf::from(p)
    };
    if let Ok(meta) = std::fs::metadata(&wal_path) {
        size += meta.len();
    }
    Ok(size)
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
}
