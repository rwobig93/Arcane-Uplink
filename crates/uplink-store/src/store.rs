//! The [`Store`] struct: the single entry point consumers use to open the
//! database and reach every typed repository.

use crate::compact::{CompactOutcome, CompactPhase, Compactor};
use crate::config::StoreConfig;
use crate::error::StoreError;
use crate::pool::ReaderPool;
use crate::recovery::DamagedCopy;
use crate::repos::alerts::AlertsRepo;
use crate::repos::app_identity::AppIdentityRepo;
use crate::repos::device_baseline::DeviceBaselineRepo;
use crate::repos::events::EventsRepo;
use crate::repos::installs::InstallsRepo;
use crate::repos::metrics::MetricsRepo;
use crate::repos::network::NetworkRepo;
use crate::repos::probes::ProbesRepo;
use crate::repos::process_usage::ProcessUsageRepo;
use crate::repos::settings::SettingsRepo;
use crate::schema::open_writer_connection;
use crate::upgrade_copy::UpgradeCopy;
use crate::writer::StoreWriter;

const NEWEST_ROW_SQL: &str = "
    SELECT MAX(ts) FROM (
        SELECT MAX(ts_unix_ms) AS ts FROM events WHERE ts_unix_ms <= ?1
        UNION ALL
        SELECT MAX(fired_at_unix_ms) FROM alerts WHERE fired_at_unix_ms <= ?1
        UNION ALL
        SELECT MAX(fired_at_unix_ms) FROM actions_log WHERE fired_at_unix_ms <= ?1
        UNION ALL
        SELECT MAX(ts_unix_ms) FROM installs_events WHERE ts_unix_ms <= ?1
        UNION ALL
        SELECT MAX(ts_unix_ms) FROM reliability_events WHERE ts_unix_ms <= ?1
        UNION ALL
        SELECT MAX(ts_unix_ms) FROM reachability_events WHERE ts_unix_ms <= ?1
        UNION ALL
        SELECT MAX(started_unix_ms) FROM probe_runs WHERE started_unix_ms <= ?1
        UNION ALL
        SELECT MAX(bucket_start_unix_ms) FROM network_flows_1m WHERE bucket_start_unix_ms <= ?1
        UNION ALL
        SELECT (SELECT MAX(ts_unix_ms) FROM samples_raw
                WHERE series_id = m.id AND ts_unix_ms <= ?1)
        FROM series_metadata m
        UNION ALL
        SELECT (SELECT MAX(bucket_start_unix_ms) FROM rollup_1h
                WHERE series_id = m.id AND bucket_start_unix_ms <= ?1)
        FROM series_metadata m
    )";

/// SQLite-backed (WAL mode) storage for every pillar's collector data.
///
/// ## Migration tool choice: `rusqlite_migration` over `refinery`
///
/// This crate uses `rusqlite_migration` rather than `refinery` for schema
/// migrations:
///
/// - **Sync fits the single-writer design.** `Store::open` applies
///   migrations once, synchronously, against the same connection the
///   [`crate::writer::StoreWriter`] then takes ownership of; `refinery`'s
///   API is built around its async runners (or a sync API that still pulls
///   in the multi-backend abstraction), which is unneeded surface here.
/// - **`user_version`-based tracking, no extra table/macros.**
///   `rusqlite_migration` tracks applied migrations via SQLite's built-in
///   `user_version` pragma instead of a migrations table, and takes plain
///   `&str` SQL (loaded via `include_str!`) rather than requiring macros or
///   a `barrel`-style schema DSL - simpler to read and faster to compile.
/// - **Single backend.** `refinery` supports postgres/mysql/tiberius in
///   addition to `rusqlite`; this crate only ever targets SQLite, so that
///   flexibility is pure unused weight.
///
/// ## Single-writer invariant
///
/// Exactly one connection in the process ever opens the database for
/// writing - see the doc comment on [`crate::writer::StoreWriter`]. Reads go
/// through a pooled set of read-only connections (WAL mode allows any
/// number of concurrent readers alongside the writer).
pub struct Store {
    config: StoreConfig,
    writer: StoreWriter,
    pool: ReaderPool,
}

impl Store {
    /// Opens (creating if necessary) the database at `config.db_path`,
    /// applies all pending migrations, and starts the writer thread. A
    /// database written by a newer build fails with
    /// [`StoreError::SchemaTooNew`] and is left unchanged.
    pub async fn open(config: StoreConfig) -> Result<Self, StoreError> {
        if let Some(parent) = config.db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = open_writer_connection(&config.db_path)?;
        Self::start(config, conn)
    }

    /// [`Self::open`], keeping a copy of a database that is about to be
    /// migrated (see [`UpgradeCopy`]) and running `compactor` once migrations
    /// are applied and before any reader or write job touches the database.
    /// The compaction's own result is handed back separately: a store it
    /// skipped or failed to compact still opens.
    pub async fn open_with_compaction(
        config: StoreConfig,
        compactor: &Compactor,
    ) -> Result<(Self, Result<CompactOutcome, StoreError>), StoreError> {
        if let Some(parent) = config.db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        UpgradeCopy::new(&config.db_path, compactor.free_space())
            .keep()
            .await;
        let conn = open_writer_connection(&config.db_path)?;
        let compactor = compactor.clone();
        let db_path = config.db_path.clone();
        let (conn, outcome) = tokio::task::spawn_blocking(move || {
            let outcome = compactor.run(&conn, &db_path, &|_| {});
            (conn, outcome)
        })
        .await
        .map_err(|err| StoreError::Io(std::io::Error::other(err)))?;
        Ok((Self::start(config, conn)?, outcome))
    }

    /// [`Self::open_with_compaction`], starting with a new database when the
    /// existing one is damaged. The damaged files are kept under another
    /// name, see [`DamagedCopy`]; any other error leaves them as they are.
    pub async fn open_or_recover(
        config: StoreConfig,
        compactor: &Compactor,
    ) -> Result<(Self, Result<CompactOutcome, StoreError>), StoreError> {
        let mut damage = None;
        // Twice, so one bad read does not cost the user their data.
        for _ in 0..2 {
            match Self::open_with_compaction(config.clone(), compactor).await {
                Err(err) if err.is_corruption() => {
                    tracing::error!(%err, path = %config.db_path.display(), "the database is damaged");
                    damage = Some(err);
                }
                other => return other,
            }
        }
        if let Some(damage) = damage {
            let copy = DamagedCopy::set_aside(&config.db_path, &damage, uplink_core::time::now())?;
            tracing::error!(kept_as = %copy.path.display(), "starting with a new database");
        }
        Self::open_with_compaction(config, compactor).await
    }

    fn start(config: StoreConfig, conn: rusqlite::Connection) -> Result<Self, StoreError> {
        let pool = ReaderPool::open(&config.db_path, config.reader_pool_size)?;
        let writer = StoreWriter::spawn(conn, config.writer_batch)?;
        Ok(Self {
            config,
            writer,
            pool,
        })
    }

    /// Whether the store returns free pages to the file system, which a
    /// store created before incremental auto-vacuum only does once it has
    /// been compacted.
    pub fn reclaims_free_pages(&self) -> Result<bool, StoreError> {
        let conn = self.pool.get()?;
        Ok(crate::compact::reclaims_free_pages(&conn)?)
    }

    /// Compacts the running store on its writer; see [`Compactor::compact`].
    pub async fn compact(
        &self,
        compactor: &Compactor,
        progress: impl Fn(CompactPhase) + Send + Sync + 'static,
    ) -> Result<CompactOutcome, StoreError> {
        compactor
            .compact(&self.writer, &self.config.db_path, progress)
            .await
    }

    /// Schema version (`PRAGMA user_version`) this build migrates to. A
    /// database above it is refused with [`StoreError::SchemaTooNew`].
    pub fn supported_schema_version() -> u32 {
        crate::schema::supported_schema_version()
    }

    pub fn config(&self) -> &StoreConfig {
        &self.config
    }

    /// The write handle. Repositories hold their own clone; exposed here
    /// too for background jobs ([`crate::rollup::RollupJob`],
    /// [`crate::retention::RetentionJob`]) that aren't domain repositories.
    pub fn writer(&self) -> &StoreWriter {
        &self.writer
    }

    pub fn app_identities(&self) -> AppIdentityRepo {
        AppIdentityRepo {
            writer: self.writer.clone(),
            pool: self.pool.clone(),
        }
    }

    pub fn metrics(&self) -> MetricsRepo {
        MetricsRepo {
            writer: self.writer.clone(),
            pool: self.pool.clone(),
        }
    }

    pub fn installs(&self) -> InstallsRepo {
        InstallsRepo {
            writer: self.writer.clone(),
            pool: self.pool.clone(),
        }
    }

    pub fn network(&self) -> NetworkRepo {
        NetworkRepo {
            writer: self.writer.clone(),
            pool: self.pool.clone(),
        }
    }

    pub fn probes(&self) -> ProbesRepo {
        ProbesRepo {
            writer: self.writer.clone(),
            pool: self.pool.clone(),
        }
    }

    pub fn process_usage(&self) -> ProcessUsageRepo {
        ProcessUsageRepo {
            writer: self.writer.clone(),
            pool: self.pool.clone(),
        }
    }

    pub fn alerts(&self) -> AlertsRepo {
        AlertsRepo {
            writer: self.writer.clone(),
            pool: self.pool.clone(),
        }
    }

    /// Time of the newest stored row at or before `until_unix_ms`, `None`
    /// without one. Covers the tables that receive rows while the agent runs,
    /// each through its time index.
    pub fn newest_row_until(&self, until_unix_ms: i64) -> Result<Option<i64>, StoreError> {
        let conn = self.pool.get()?;
        Ok(conn.query_row(NEWEST_ROW_SQL, [until_unix_ms], |row| row.get(0))?)
    }

    pub fn settings(&self) -> SettingsRepo {
        SettingsRepo {
            writer: self.writer.clone(),
            pool: self.pool.clone(),
        }
    }

    pub fn events(&self) -> EventsRepo {
        EventsRepo {
            writer: self.writer.clone(),
            pool: self.pool.clone(),
        }
    }

    pub fn device_baseline(&self) -> DeviceBaselineRepo {
        DeviceBaselineRepo {
            writer: self.writer.clone(),
            pool: self.pool.clone(),
        }
    }

    /// Writes a consistent copy of the database, including changes still in
    /// the WAL, to `path` (`VACUUM INTO`). Fails when `path` exists. Blocks
    /// for as long as the copy takes.
    pub fn snapshot_to(&self, path: &std::path::Path) -> Result<(), StoreError> {
        let conn = self.pool.get()?;
        conn.execute(
            "VACUUM INTO ?1",
            rusqlite::params![path.to_string_lossy().into_owned()],
        )?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn reader_for_test(&self) -> crate::pool::PooledConn {
        self.pool.get().expect("reader pool checkout")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::open_test_store;

    #[tokio::test]
    async fn the_newest_row_is_found_in_every_table_and_never_after_the_limit() {
        const LATER: i64 = 1_000_000;
        let inserts = [
            "INSERT INTO events (ts_unix_ms, kind, criticality, title, summary) VALUES (?1, 'k', 0, 't', 's')",
            "INSERT INTO alerts (rule_id, fired_at_unix_ms, severity) VALUES ('r', ?1, 'warning')",
            "INSERT INTO actions_log (action_kind, fired_at_unix_ms) VALUES ('k', ?1)",
            "INSERT INTO installs_events (ts_unix_ms, change_kind, precision, detected_by, source, package_key, name)
             VALUES (?1, 'installed', 'exact', 'd', 's', 'p', 'n')",
            "INSERT INTO reliability_events (ts_unix_ms, kind, provider, source_record_id, app_name, details_json)
             VALUES (?1, 'crash', 'p', ?1, 'a', '{}')",
            "INSERT INTO reachability_events (target_id, ts_unix_ms, kind, summary, event_json)
             VALUES ('t', ?1, 'k', 's', '{}')",
            "INSERT INTO probe_runs (target_id, started_unix_ms, success) VALUES ('t', ?1, 1)",
            "INSERT INTO network_flows_1m (app_identity_id, bucket_start_unix_ms, proto) VALUES ('a', ?1, 'tcp')",
            "INSERT INTO samples_raw VALUES (1, ?1, 1)",
            "INSERT INTO rollup_1h VALUES (1, ?1, 1, 1, 1, 1)",
        ];
        let store = open_test_store().await;
        store
            .writer()
            .submit(|tx| {
                tx.execute_batch(
                    "INSERT INTO app_identity (id, exe_path, first_seen_unix_ms, last_seen_unix_ms)
                         VALUES ('a', '/a', 0, 0);
                     INSERT INTO series_metadata (id, pillar, series_name, series_kind, created_at_unix_ms)
                         VALUES (1, 'test', 's', 'gauge', 0);",
                )
            })
            .await
            .expect("seed");
        assert_eq!(store.newest_row_until(LATER).expect("read"), None);
        for (index, insert) in inserts.into_iter().enumerate() {
            let ts = 1_000 + i64::try_from(index).expect("small");
            store
                .writer()
                .submit(move |tx| {
                    tx.execute(insert, [ts])?;
                    tx.execute(insert, [LATER + ts]).map(drop)
                })
                .await
                .expect("insert");
            let newest = store.newest_row_until(LATER).expect("read");
            assert_eq!(newest, Some(ts), "{insert}");
        }
    }

    #[tokio::test]
    async fn the_newest_row_is_found_through_indexes() {
        let store = open_test_store().await;
        let conn = store.reader_for_test();
        let mut plan = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {NEWEST_ROW_SQL}"))
            .expect("prepare");
        let scans: Vec<String> = plan
            .query_map([0], |row| row.get::<_, String>(3))
            .expect("plan")
            .map(|detail| detail.expect("row"))
            .filter(|detail| detail.starts_with("SCAN") && !detail.contains("SCAN m"))
            .filter(|detail| !detail.contains("SCAN (") && !detail.contains("SCAN CONSTANT"))
            .collect();
        assert!(scans.is_empty(), "{scans:?}");
    }
}
