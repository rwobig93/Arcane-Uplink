//! Embedded migrations and connection-setup pragmas shared by the writer
//! connection (which applies migrations) and every reader-pool connection.

use std::sync::OnceLock;
use std::time::Duration;

use rusqlite::config::DbConfig;
use rusqlite::Connection;
use rusqlite_migration::{Migrations, M};

use crate::error::StoreError;

/// All schema migrations, embedded at compile time from `migrations/*.sql`
/// and tracked via SQLite's `user_version` (see the doc comment on
/// [`crate::Store`] for why `rusqlite_migration` was chosen over
/// `refinery`). Append new `M::up(include_str!(...))` entries here as the
/// schema evolves - never edit `0001_init.sql` once released.
fn migrations() -> &'static Migrations<'static> {
    static MIGRATIONS: OnceLock<Migrations<'static>> = OnceLock::new();
    MIGRATIONS.get_or_init(|| {
        Migrations::new(vec![
            M::up(include_str!("../migrations/0001_init.sql")),
            M::up(include_str!(
                "../migrations/0002_actions_log_rule_outcome.sql"
            )),
            M::up(include_str!("../migrations/0003_pillar_repositories.sql")),
            M::up(include_str!(
                "../migrations/0004_series_metadata_null_identity.sql"
            )),
            M::up(include_str!("../migrations/0005_pillar_backend_gaps.sql")),
            M::up(include_str!("../migrations/0006_geo_asn_last_rtt.sql")),
            M::up(include_str!(
                "../migrations/0007_installs_last_updated_index.sql"
            )),
            M::up(include_str!("../migrations/0008_events.sql")),
            M::up(include_str!("../migrations/0009_event_details.sql")),
            M::up(include_str!("../migrations/0010_unresolved_apps.sql")),
            M::up(include_str!(
                "../migrations/0011_event_criticality_notify.sql"
            )),
            M::up(include_str!(
                "../migrations/0012_drop_alert_fired_events.sql"
            )),
            M::up(include_str!(
                "../migrations/0013_probe_runs_started_index.sql"
            )),
            M::up(include_str!(
                "../migrations/0014_reachability_incident_analysis.sql"
            )),
            M::up(include_str!("../migrations/0015_process_usage.sql")),
            M::up(include_str!("../migrations/0016_alert_conditions.sql")),
            M::up(include_str!(
                "../migrations/0017_false_install_failures.sql"
            )),
            M::up(include_str!(
                "../migrations/0018_false_install_rule_alerts.sql"
            )),
        ])
    })
}

/// Applies pragmas that are safe (and desirable) on *every* connection,
/// reader or writer: a busy timeout so lock contention backs off instead of
/// erroring immediately, and foreign key enforcement.
pub(crate) fn apply_common_pragmas(conn: &Connection) -> Result<(), StoreError> {
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    Ok(())
}

/// WAL pages the writer lets accumulate before SQLite checkpoints them back
/// into the main file. This is SQLite's own default; it is set explicitly
/// (rather than left unset) so the value is named, tested and documented
/// here instead of relying on a driver default someone could change
/// upstream without this crate noticing.
///
/// `samples_raw` is clustered by `(series_id, ts)`, so every sample dirties
/// its own series' leaf page: a commit of N samples across N series appends
/// ~N pages to the WAL. Measurements showed raising this threshold to 10,000
/// pages, which cut writer CPU from ~7.2% to ~3.0% of one core by
/// checkpointing less often - but it also widened the window of commits a
/// power loss or OS crash can roll back (under `synchronous = NORMAL`) from
/// ~20s to an estimated ~3 minutes of telemetry, and grew the `-wal` file to
/// ~40 MB before it recycled. The default was restored to the 1,000-page default: the
/// user chose the ~20s power-loss window over the throughput gain, taking an
/// 8 MB writer `cache_size` (see [`open_writer_connection`]) instead to claw
/// back some of the CPU cost via fewer page-cache misses.
pub(crate) const WAL_AUTOCHECKPOINT_PAGES: u32 = 1_000;

/// Writer page cache size, in KiB (negative `cache_size` values are KiB, not
/// pages - see the SQLite `PRAGMA cache_size` docs). Applied only to the
/// writer connection: `samples_raw` has ~2000 hot leaf pages under the
/// product's default series count, more than fit in SQLite's ~2 MB default
/// cache, so every commit re-reads pages evicted by the previous one. 8 MB
/// holds all of them with headroom; measurement put this at 2.30% of one
/// core (paired with a 10,000-page checkpoint). Costs up to ~6 MB of agent
/// RSS, accepted by the user against the 80 MB budget.
pub(crate) const WRITER_CACHE_SIZE_KIB: i64 = -8 * 1024;

/// Opens the single writer connection: gives a new file incremental
/// auto-vacuum (see [`use_incremental_vacuum_if_new`]), sets WAL mode (persisted in the db
/// file, so reader connections opened afterwards pick it up automatically),
/// `synchronous = NORMAL` (the recommended pairing with WAL - full durability
/// on power loss is traded for throughput, acceptable for telemetry data),
/// the checkpoint threshold [`WAL_AUTOCHECKPOINT_PAGES`] and page cache
/// [`WRITER_CACHE_SIZE_KIB`] (writer-only; reader connections use SQLite's
/// default), then applies all migrations.
///
/// WAL mode requires the database file to live on a filesystem with normal
/// POSIX/Win32 locking semantics; avoid network-mounted paths (SMB/NFS) for
/// `db_path` - the documented `ProgramData`/`/var/lib` locations are always
/// local disk, so this is a non-issue in practice.
pub(crate) fn open_writer_connection(db_path: &std::path::Path) -> Result<Connection, StoreError> {
    let mut conn = Connection::open(db_path)?;
    // A database that fails to open is left exactly as it was found; without
    // this, closing it would write its log back and delete the log.
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    apply_common_pragmas(&conn)?;
    ensure_schema_not_newer(&conn)?;
    use_incremental_vacuum_if_new(&conn)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "wal_autocheckpoint", WAL_AUTOCHECKPOINT_PAGES)?;
    conn.pragma_update(None, "cache_size", WRITER_CACHE_SIZE_KIB)?;
    migrations().to_latest(&mut conn)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, false)?;
    Ok(conn)
}

/// Gives a new, still empty database `auto_vacuum = INCREMENTAL`, so the
/// retention job can hand free pages back to the file system. The mode can
/// only change before the first page is written, and switching to WAL writes
/// it, so this runs first; `0001_init.sql` setting it inside the migration is
/// too late. A database with any pages keeps the mode it has.
fn use_incremental_vacuum_if_new(conn: &Connection) -> Result<(), StoreError> {
    let pages: i64 = conn.query_row("PRAGMA page_count", [], |row| row.get(0))?;
    if pages == 0 {
        conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
    }
    Ok(())
}

/// Schema version (`user_version`) of a database migrated by this build.
pub(crate) fn supported_schema_version() -> u32 {
    static VERSION: OnceLock<u32> = OnceLock::new();
    *VERSION.get_or_init(|| {
        let conn = Connection::open_in_memory().expect("open an in-memory database");
        let pending = migrations()
            .pending_migrations(&conn)
            .expect("count migrations");
        u32::try_from(pending).expect("a positive migration count")
    })
}

/// Refuses a database a newer build migrated past this build's schema,
/// before any pragma could touch the file (an older build cannot undo
/// migrations it does not know).
fn ensure_schema_not_newer(conn: &Connection) -> Result<(), StoreError> {
    let found: u32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let supported = supported_schema_version();
    if found > supported {
        return Err(StoreError::SchemaTooNew { found, supported });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXPECTED_TABLES: &[&str] = &[
        "app_identity",
        "series_metadata",
        "samples_raw",
        "rollup_1m",
        "rollup_1h",
        "installs_events",
        "network_flows_1m",
        "probe_runs",
        "hops",
        "alerts",
        "actions_log",
        "settings",
        "install_inventory",
        "install_cursors",
        "reachability_events",
        "reachability_incident_analysis",
        "reliability_events",
        "events",
        "event_read_marks",
        "event_reads",
        "device_baseline",
        "process_apps",
        "process_usage_10s",
        "process_usage_1m",
        "process_usage_1h",
    ];

    /// `user_version` of a database migrated to the newest schema.
    fn latest_user_version() -> i64 {
        let mut conn = Connection::open_in_memory().expect("open");
        migrations().to_latest(&mut conn).expect("migrate");
        conn.query_row("PRAGMA user_version", [], |row| row.get(0))
            .expect("user_version")
    }

    #[test]
    fn migration_list_keeps_its_length_and_user_version() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
        let files = std::fs::read_dir(dir)
            .expect("read migrations dir")
            .filter(|e| {
                e.as_ref()
                    .is_ok_and(|e| e.path().extension().is_some_and(|x| x == "sql"))
            })
            .count();
        assert_eq!(files, 18);
        assert_eq!(latest_user_version(), 18);
    }

    #[test]
    fn migrating_a_brand_new_empty_database_creates_every_table() {
        let conn =
            open_writer_connection(std::path::Path::new(":memory:")).expect("migrate empty db");

        for table in EXPECTED_TABLES {
            let exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
                    [table],
                    |row| row.get(0),
                )
                .expect("query sqlite_master");
            assert!(exists, "expected migrations to create table `{table}`");
        }
    }

    #[test]
    fn the_writer_checkpoints_at_the_configured_wal_threshold() {
        let dir = tempfile::tempdir().expect("tempdir");
        let conn = open_writer_connection(&dir.path().join("store.db")).expect("open writer");
        let pages: u32 = conn
            .query_row("PRAGMA wal_autocheckpoint", [], |row| row.get(0))
            .expect("read wal_autocheckpoint");
        assert_eq!(pages, WAL_AUTOCHECKPOINT_PAGES);
    }

    #[test]
    fn the_writer_uses_the_configured_cache_size() {
        let dir = tempfile::tempdir().expect("tempdir");
        let conn = open_writer_connection(&dir.path().join("store.db")).expect("open writer");
        let cache_size: i64 = conn
            .query_row("PRAGMA cache_size", [], |row| row.get(0))
            .expect("read cache_size");
        assert_eq!(cache_size, WRITER_CACHE_SIZE_KIB);
    }

    fn auto_vacuum(conn: &Connection) -> i64 {
        conn.query_row("PRAGMA auto_vacuum", [], |row| row.get(0))
            .expect("read auto_vacuum")
    }

    #[test]
    fn a_new_database_uses_incremental_auto_vacuum_and_keeps_it_on_reopen() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("store.db");
        {
            let conn = open_writer_connection(&db_path).expect("create");
            assert_eq!(auto_vacuum(&conn), 2);
        }
        let conn = open_writer_connection(&db_path).expect("reopen");
        assert_eq!(auto_vacuum(&conn), 2);
        let journal: String = conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .expect("journal_mode");
        assert_eq!(journal, "wal");
    }

    #[test]
    fn an_existing_database_keeps_its_auto_vacuum_mode() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("store.db");
        {
            let conn = Connection::open(&db_path).expect("open");
            conn.execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE before_upgrade (x);")
                .expect("write a page");
            assert_eq!(auto_vacuum(&conn), 0);
        }
        let conn = open_writer_connection(&db_path).expect("migrate");
        assert_eq!(auto_vacuum(&conn), 0);
    }

    #[test]
    fn migrating_twice_is_a_no_op_not_an_error() {
        // Simulates a process restart against an already-migrated db: the
        // migrations table (`user_version`) should report nothing left to
        // apply, not fail or duplicate schema objects.
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("store.db");

        {
            let _conn = open_writer_connection(&db_path).expect("first open + migrate");
        }
        let conn =
            open_writer_connection(&db_path).expect("second open + migrate should be a no-op");
        let table_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'app_identity'",
                [],
                |row| row.get(0),
            )
            .expect("count tables");
        assert_eq!(
            table_count, 1,
            "re-migrating must not duplicate schema objects"
        );
    }

    /// Simulates an agent that was installed before 0002 existed: builds a
    /// database on 0001 alone, writes rows into every table 0002 touches
    /// using 0001's pre-migration names, then reopens it through the real
    /// migration runner (which applies every migration up to latest,
    /// including 0002) and asserts both that the rows survived and that
    /// 0002's renames/new columns took effect on top of them.
    ///
    /// This is also what makes the upgrade path fail loudly if 0002 is ever
    /// removed from [`migrations`]: `probe_runs`/`rule_id`/`outcome` would
    /// not exist, and the `SELECT`s below would error instead of asserting.
    #[test]
    fn upgrading_a_0001_database_with_existing_rows_preserves_them_and_applies_0002() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("store.db");

        {
            let mut conn = Connection::open(&db_path).expect("open fresh db");
            apply_common_pragmas(&conn).expect("pragmas");
            let only_0001 =
                Migrations::new(vec![M::up(include_str!("../migrations/0001_init.sql"))]);
            only_0001.to_latest(&mut conn).expect("apply 0001 only");

            conn.execute(
                "INSERT INTO actions_log (app_identity_id, action_kind, fired_at_unix_ms, context_json) \
                 VALUES (NULL, 'notify', 1000, '{}')",
                [],
            )
            .expect("insert pre-0002 actions_log row");

            conn.execute(
                "INSERT INTO probe_results (target, ts_unix_ms, latency_ms, success, error_kind) \
                 VALUES ('example.com', 2000, 12.5, 1, NULL)",
                [],
            )
            .expect("insert pre-0002 probe_results row");
            let probe_result_id = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO hops (probe_result_id, hop_index, address, rtt_ms, reachability) \
                 VALUES (?1, 1, '10.0.0.1', 1.0, 'reachable')",
                [probe_result_id],
            )
            .expect("insert pre-0002 hops row");
        }

        // Reopening through the real writer-connection path applies every
        // pending migration (just 0002, here) to the existing file.
        let conn = open_writer_connection(&db_path).expect("upgrade an existing 0001 database");

        let (action_kind, fired_at, context_json, rule_id, outcome): (
            String,
            i64,
            Option<String>,
            Option<String>,
            String,
        ) = conn
            .query_row(
                "SELECT action_kind, fired_at_unix_ms, context_json, rule_id, outcome FROM actions_log",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )
            .expect("read upgraded actions_log row");
        assert_eq!(
            action_kind, "notify",
            "pre-existing column data must survive"
        );
        assert_eq!(fired_at, 1000, "pre-existing column data must survive");
        assert_eq!(
            context_json.as_deref(),
            Some("{}"),
            "pre-existing column data must survive"
        );
        assert_eq!(
            rule_id, None,
            "0002's new rule_id column has nothing to backfill for pre-existing rows"
        );
        assert_eq!(
            outcome, "succeeded",
            "0002's new outcome column defaults pre-existing rows to succeeded"
        );

        let (target_id, started_unix_ms, finished_unix_ms, latency_ms, success): (
            String,
            i64,
            Option<i64>,
            Option<f64>,
            i64,
        ) = conn
            .query_row(
                "SELECT target_id, started_unix_ms, finished_unix_ms, latency_ms, success FROM probe_runs",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )
            .expect("read upgraded probe_runs row (renamed from probe_results)");
        assert_eq!(
            target_id, "example.com",
            "probe_results.target's data must survive its rename to target_id"
        );
        assert_eq!(
            started_unix_ms, 2000,
            "probe_results.ts_unix_ms's data must survive its rename to started_unix_ms"
        );
        assert_eq!(
            finished_unix_ms, None,
            "0002's new finished_unix_ms column has nothing to backfill for pre-existing rows"
        );
        assert_eq!(latency_ms, Some(12.5));
        assert_eq!(success, 1);

        let probe_run_id: i64 = conn
            .query_row("SELECT id FROM probe_runs", [], |row| row.get(0))
            .expect("probe_runs id");
        let (hop_probe_run_id, hop_index, address): (i64, i64, Option<String>) = conn
            .query_row(
                "SELECT probe_run_id, hop_index, address FROM hops",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("read upgraded hops row (probe_result_id renamed to probe_run_id)");
        assert_eq!(
            hop_probe_run_id, probe_run_id,
            "hops.probe_result_id's data must survive its rename to probe_run_id, still pointing \
             at the same (renamed) probe_runs row"
        );
        assert_eq!(hop_index, 1);
        assert_eq!(address.as_deref(), Some("10.0.0.1"));
    }

    /// A database at 0002 holding rows in every table 0003 rebuilds or
    /// alters upgrades without losing them, and the repositories read the
    /// upgraded rows back. Fails if 0003 is removed from [`migrations`].
    #[tokio::test]
    async fn upgrading_a_0002_database_with_existing_rows_preserves_them_and_applies_0003() {
        use std::net::{IpAddr, Ipv4Addr};

        use uplink_core::action::ActionOutcome;

        use crate::query::{Point, RowQuery, TimeRange};
        use crate::repos::installs::{InstallChange, PackageScope, TimePrecision};

        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("store.db");
        {
            let mut conn = Connection::open(&db_path).expect("open fresh db");
            apply_common_pragmas(&conn).expect("pragmas");
            Migrations::new(vec![
                M::up(include_str!("../migrations/0001_init.sql")),
                M::up(include_str!(
                    "../migrations/0002_actions_log_rule_outcome.sql"
                )),
            ])
            .to_latest(&mut conn)
            .expect("apply 0001 + 0002 only");
            conn.execute_batch(
                "INSERT INTO app_identity (id, exe_path, first_seen_unix_ms, last_seen_unix_ms)
                     VALUES ('app-1', '/usr/bin/app', 1, 2);
                 INSERT INTO installs_events (app_identity_id, event_type, version, ts_unix_ms, source)
                     VALUES ('app-1', 'update', '1.0', 1000, 'msi');
                 INSERT INTO network_flows_1m
                     (app_identity_id, bucket_start_unix_ms, remote_ip, remote_host, remote_port, proto, bytes_sent, bytes_recv, connection_count)
                     VALUES ('app-1', 60000, '93.184.216.34', 'example.com', 443, 'tcp', 100, 200, 3);
                 INSERT INTO probe_runs (target_id, started_unix_ms, finished_unix_ms, latency_ms, success, error_kind, details_json)
                     VALUES ('t1', 2000, 2050, 12.5, 1, NULL, '{\"protocol\":\"icmp\"}');
                 INSERT INTO hops (probe_run_id, hop_index, address, rtt_ms, reachability, details_json)
                     VALUES (last_insert_rowid(), 1, '10.0.0.1', 1.5, 'reachable', NULL);
                 INSERT INTO actions_log (app_identity_id, action_kind, fired_at_unix_ms, context_json, rule_id, outcome)
                     VALUES ('app-1', 'notify', 3000, '{}', 'r1', 'failed');",
            )
            .expect("insert 0002-shaped rows");
        }

        let store = crate::test_support::open_test_store_at(&db_path).await;
        let all = RowQuery::new(TimeRange::from_unix_ms(0, 10_000), 100);

        let events = store.installs().query_events(all, None).expect("events");
        assert_eq!(events.len(), 1);
        let event = &events[0];
        assert_eq!(event.change, InstallChange::Updated { from_version: None });
        assert_eq!(event.ts_unix_ms, 1_000);
        assert_eq!(event.precision, TimePrecision::Detected);
        assert_eq!(event.detected_by, "msi");
        assert_eq!(event.package.source, "msi");
        assert_eq!(event.package.version.as_deref(), Some("1.0"));
        assert_eq!(event.package.app_identity_id.as_deref(), Some("app-1"));
        assert_eq!(event.package.key, "app:app-1");
        assert_eq!(event.package.scope, PackageScope::System);

        let flows = store
            .network()
            .query_flows(
                RowQuery::new(TimeRange::from_unix_ms(0, 120_000), 100),
                None,
            )
            .expect("flows");
        assert_eq!(flows.len(), 1);
        assert_eq!(
            flows[0].key.remote_ip,
            Some(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)))
        );
        assert_eq!(flows[0].key.remote_port, Some(443));
        assert_eq!(flows[0].remote_host.as_deref(), Some("example.com"));
        assert_eq!(flows[0].remote_host_source, None);
        assert_eq!(
            (
                flows[0].bytes_sent,
                flows[0].bytes_recv,
                flows[0].connection_count
            ),
            (Some(100), Some(200), 3)
        );

        assert_eq!(
            store
                .probes()
                .latency_history("t1", TimeRange::from_unix_ms(0, 10_000), 100)
                .expect("latency"),
            vec![Point {
                ts_unix_ms: 2_000,
                value: 12.5
            }]
        );
        let conn = store.reader_for_test();
        let run: (i64, bool, Option<String>, Option<f64>) = conn
            .query_row(
                "SELECT finished_unix_ms, success, details_json, loss_pct FROM probe_runs",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .expect("upgraded run");
        assert_eq!(
            run,
            (2_050, true, Some(r#"{"protocol":"icmp"}"#.into()), None)
        );
        let hop: (i64, String, f64, Option<i64>) = conn
            .query_row(
                "SELECT hop_index, address, rtt_ms, asn FROM hops",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .expect("upgraded hop");
        assert_eq!(hop, (1, "10.0.0.1".into(), 1.5, None));

        let actions = store
            .alerts()
            .query_actions(Some("r1"), None, all)
            .expect("actions");
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].record.app_identity_id.as_deref(), Some("app-1"));
        assert_eq!(actions[0].record.context_json.as_deref(), Some("{}"));
        assert_eq!(
            actions[0].record.outcome,
            ActionOutcome::Failed {
                reason: String::new()
            },
            "0002 rows have no failure reason to carry"
        );
    }

    /// A 0003 database holding duplicate NULL-identity series (the pre-0004
    /// upsert bug) collapses to one row per series with samples and rollups
    /// remapped; the kept series wins timestamp collisions. Fails if 0004 is
    /// removed from [`migrations`].
    #[tokio::test]
    async fn upgrading_a_0003_database_deduplicates_series_and_remaps_samples() {
        use crate::query::{Point, TimeRange};

        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("store.db");
        {
            let mut conn = Connection::open(&db_path).expect("open fresh db");
            apply_common_pragmas(&conn).expect("pragmas");
            Migrations::new(vec![
                M::up(include_str!("../migrations/0001_init.sql")),
                M::up(include_str!(
                    "../migrations/0002_actions_log_rule_outcome.sql"
                )),
                M::up(include_str!("../migrations/0003_pillar_repositories.sql")),
            ])
            .to_latest(&mut conn)
            .expect("apply 0001..0003 only");
            conn.execute_batch(
                "INSERT INTO series_metadata (id, pillar, app_identity_id, series_name, series_kind, unit, created_at_unix_ms)
                     VALUES (1, 'resources', NULL, 'cpu', 'gauge', 'percent', 1),
                            (2, 'resources', NULL, 'cpu', 'gauge', 'percent', 2),
                            (3, 'resources', NULL, 'cpu', 'gauge', 'percent', 3),
                            (4, 'resources', NULL, 'mem', 'gauge', 'bytes', 4);
                 INSERT INTO samples_raw (series_id, ts_unix_ms, value)
                     VALUES (1, 1000, 1.0), (2, 1000, 99.0), (2, 2000, 2.0), (3, 3000, 3.0), (4, 1000, 7.0);
                 INSERT INTO rollup_1m (series_id, bucket_start_unix_ms, min_value, max_value, avg_value, last_value)
                     VALUES (3, 60000, 1.0, 2.0, 1.5, 2.0);
                 INSERT INTO rollup_1h (series_id, bucket_start_unix_ms, min_value, max_value, avg_value, last_value)
                     VALUES (2, 3600000, 1.0, 2.0, 1.5, 2.0);",
            )
            .expect("insert duplicate series");
        }

        let store = crate::test_support::open_test_store_at(&db_path).await;
        let repo = store.metrics();
        let series: Vec<_> = repo
            .list_series("resources")
            .expect("list")
            .into_iter()
            .map(|row| (row.id, row.series_name))
            .collect();
        assert_eq!(series, vec![(1, "cpu".into()), (4, "mem".into())]);
        let point = |ts_unix_ms, value| Point { ts_unix_ms, value };
        assert_eq!(
            repo.query_series(1, TimeRange::from_unix_ms(0, 10_000), 100)
                .expect("cpu"),
            vec![point(1_000, 1.0), point(2_000, 2.0), point(3_000, 3.0)]
        );
        assert_eq!(
            repo.rollup_row("rollup_1m", 1, 60_000).expect("1m"),
            Some((1.0, 2.0, 1.5, 2.0))
        );
        assert_eq!(
            repo.rollup_row("rollup_1h", 1, 3_600_000).expect("1h"),
            Some((1.0, 2.0, 1.5, 2.0))
        );
        let orphans: i64 = store
            .reader_for_test()
            .query_row(
                "SELECT (SELECT COUNT(*) FROM samples_raw WHERE series_id IN (2, 3))
                      + (SELECT COUNT(*) FROM rollup_1m WHERE series_id IN (2, 3))
                      + (SELECT COUNT(*) FROM rollup_1h WHERE series_id IN (2, 3))",
                [],
                |row| row.get(0),
            )
            .expect("orphans");
        assert_eq!(orphans, 0);
        assert_eq!(
            repo.upsert_series(
                "resources",
                None,
                "cpu",
                "gauge",
                None,
                uplink_core::time::now()
            )
            .await
            .expect("upsert after upgrade"),
            1
        );
    }

    /// A database at 0005 holding pre-existing `network_flows_1m` and
    /// `hops` rows (no geo/ASN/last_rtt columns yet) upgrades without
    /// losing them: the new columns read back `None`, never `0`/`0.0`, and
    /// both repos accept a fresh enriched write afterwards. Fails if 0006
    /// is removed from [`migrations`].
    #[tokio::test]
    async fn upgrading_a_0005_database_with_existing_rows_preserves_them_and_applies_0006() {
        use std::net::{IpAddr, Ipv4Addr};

        use crate::query::{RowQuery, TimeRange};
        use crate::repos::network::{EndpointEnrichmentRow, FlowKey, FlowRow};

        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("store.db");
        {
            let mut conn = Connection::open(&db_path).expect("open fresh db");
            apply_common_pragmas(&conn).expect("pragmas");
            Migrations::new(vec![
                M::up(include_str!("../migrations/0001_init.sql")),
                M::up(include_str!(
                    "../migrations/0002_actions_log_rule_outcome.sql"
                )),
                M::up(include_str!("../migrations/0003_pillar_repositories.sql")),
                M::up(include_str!(
                    "../migrations/0004_series_metadata_null_identity.sql"
                )),
                M::up(include_str!("../migrations/0005_pillar_backend_gaps.sql")),
            ])
            .to_latest(&mut conn)
            .expect("apply 0001..0005 only");
            conn.execute_batch(
                "INSERT INTO app_identity (id, exe_path, first_seen_unix_ms, last_seen_unix_ms)
                     VALUES ('app-1', '/usr/bin/app', 1, 2);
                 INSERT INTO network_flows_1m
                     (app_identity_id, bucket_start_unix_ms, remote_ip, remote_host, remote_port, proto, bytes_sent, bytes_recv, connection_count)
                     VALUES ('app-1', 60000, '93.184.216.34', 'example.com', 443, 'tcp', 100, 200, 3);
                 INSERT INTO probe_runs
                     (target_id, started_unix_ms, finished_unix_ms, latency_ms, success, error_kind, details_json, loss_pct, rtt_min_ms, rtt_max_ms, jitter_ms)
                     VALUES ('t1', 2000, 2050, 12.5, 1, NULL,
                             '{\"resolved_address\":null,\"protocol\":\"icmp\",\"port\":null,\"mode\":\"privileged\",\"sent\":1,\"received\":1,\"failure_message\":null}',
                             0.0, 12.5, 12.5, NULL);
                 INSERT INTO hops
                     (probe_run_id, hop_index, address, rtt_ms, reachability, details_json, loss_pct, rtt_min_ms, rtt_max_ms, jitter_ms, asn)
                     VALUES (last_insert_rowid(), 1, '10.0.0.1', 1.5, 'reachable', '{\"sent\":1,\"received\":1,\"enrichment\":null}', 0.0, 1.5, 1.5, NULL, NULL);",
            )
            .expect("insert 0005-shaped rows");
        }

        let store = crate::test_support::open_test_store_at(&db_path).await;
        let all = RowQuery::new(TimeRange::from_unix_ms(0, 200_000), 100);

        let flows = store.network().query_flows(all, None).expect("flows");
        assert_eq!(flows.len(), 1);
        assert_eq!(
            flows[0].enrichment, None,
            "a pre-0006 row has no enrichment to report, not an empty-but-present record"
        );

        let runs = store.probes().query_runs("t1", all).expect("runs");
        assert_eq!(runs.len(), 1);
        assert_eq!(
            runs[0].hops[0].last_rtt_ms, None,
            "a pre-0006 hop has no last_rtt_ms to report"
        );

        // A fresh, fully enriched write after the upgrade exercises the new
        // columns end-to-end on the migrated database.
        store
            .network()
            .accumulate(vec![FlowRow {
                key: FlowKey {
                    app_identity_id: "app-1".into(),
                    bucket_start_unix_ms: 120_000,
                    proto: "tcp".into(),
                    remote_ip: Some(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))),
                    remote_port: Some(443),
                },
                remote_host: None,
                remote_host_source: None,
                bytes_sent: Some(10),
                bytes_recv: Some(20),
                connection_count: 1,
                enrichment: Some(EndpointEnrichmentRow {
                    country_code: Some("AU".into()),
                    asn: Some(13_335),
                    asn_org: Some("Cloudflare".into()),
                    city: Some("Sydney".into()),
                    lat: Some(-33.8688),
                    lon: Some(151.2093),
                }),
            }])
            .await
            .expect("post-upgrade accumulate");
        let flows = store
            .network()
            .query_flows(all, None)
            .expect("flows after upgrade");
        let new_row = flows
            .iter()
            .find(|r| r.key.bucket_start_unix_ms == 120_000)
            .expect("newly written bucket");
        assert_eq!(
            new_row
                .enrichment
                .as_ref()
                .and_then(|e| e.country_code.as_deref()),
            Some("AU")
        );
    }

    /// A database at 0007 with existing rows upgrades to 0008 without losing
    /// them, and the new event and baseline repositories work on it. Fails
    /// if 0008 is removed from [`migrations`].
    #[tokio::test]
    async fn upgrading_a_0007_database_applies_0008() {
        use crate::query::TimeRange;
        use crate::repos::device_baseline::DeviceSighting;
        use crate::repos::events::{EventCriticality, EventFilter, NewEvent};

        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("store.db");
        {
            let mut conn = Connection::open(&db_path).expect("open fresh db");
            apply_common_pragmas(&conn).expect("pragmas");
            Migrations::new(vec![
                M::up(include_str!("../migrations/0001_init.sql")),
                M::up(include_str!(
                    "../migrations/0002_actions_log_rule_outcome.sql"
                )),
                M::up(include_str!("../migrations/0003_pillar_repositories.sql")),
                M::up(include_str!(
                    "../migrations/0004_series_metadata_null_identity.sql"
                )),
                M::up(include_str!("../migrations/0005_pillar_backend_gaps.sql")),
                M::up(include_str!("../migrations/0006_geo_asn_last_rtt.sql")),
                M::up(include_str!(
                    "../migrations/0007_installs_last_updated_index.sql"
                )),
            ])
            .to_latest(&mut conn)
            .expect("apply 0001..0007 only");
            conn.execute(
                "INSERT INTO settings (key, value, updated_at_unix_ms) VALUES ('events.settings', x'80', 1)",
                [],
            )
            .expect("insert 0007-shaped row");
        }

        let store = crate::test_support::open_test_store_at(&db_path).await;
        assert_eq!(
            store
                .settings()
                .get("events.settings")
                .expect("settings")
                .map(|row| row.value),
            Some(vec![0x80])
        );

        let events = store.events();
        events.ensure_user("unix:1000", 1).await.expect("ensure");
        let id = events
            .insert(NewEvent {
                ts_unix_ms: 2,
                kind: "device_added".into(),
                criticality: EventCriticality::Event,
                title: "Device added".into(),
                summary: "USB mouse".into(),
                details: None,
                source_ref: None,
                dedup_key: None,
                fields: Vec::new(),
                path: None,
            })
            .await
            .expect("insert event");
        assert_eq!(events.unread_count("unix:1000").expect("count"), 1);
        let rows = events
            .list(
                "unix:1000",
                &EventFilter::new(TimeRange::from_unix_ms(0, 10), 10),
            )
            .expect("list");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, id);

        store
            .device_baseline()
            .upsert_many(vec![DeviceSighting {
                device_id: "usb:1".into(),
                class: "usb".into(),
                name: "Mouse".into(),
                details: None,
                seen_unix_ms: 3,
            }])
            .await
            .expect("baseline");
        assert_eq!(store.device_baseline().load_all().expect("load").len(), 1);

        let version: i64 = store
            .reader_for_test()
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .expect("user_version");
        assert_eq!(version, latest_user_version());
    }

    /// A database at 0008 with an existing event row upgrades to 0009: the old
    /// row reads with no fields or path and new rows store both.
    #[tokio::test]
    async fn upgrading_a_0008_database_adds_event_detail_columns() {
        use crate::query::TimeRange;
        use crate::repos::events::{EventCriticality, EventFilter, NewEvent};

        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("store.db");
        {
            let mut conn = Connection::open(&db_path).expect("open fresh db");
            apply_common_pragmas(&conn).expect("pragmas");
            Migrations::new(vec![
                M::up(include_str!("../migrations/0001_init.sql")),
                M::up(include_str!(
                    "../migrations/0002_actions_log_rule_outcome.sql"
                )),
                M::up(include_str!("../migrations/0003_pillar_repositories.sql")),
                M::up(include_str!(
                    "../migrations/0004_series_metadata_null_identity.sql"
                )),
                M::up(include_str!("../migrations/0005_pillar_backend_gaps.sql")),
                M::up(include_str!("../migrations/0006_geo_asn_last_rtt.sql")),
                M::up(include_str!(
                    "../migrations/0007_installs_last_updated_index.sql"
                )),
                M::up(include_str!("../migrations/0008_events.sql")),
            ])
            .to_latest(&mut conn)
            .expect("apply 0001..0008 only");
            conn.execute(
                "INSERT INTO events (ts_unix_ms, kind, criticality, title, summary)
                 VALUES (1, 'device_added', 1, 'Device added', 'USB mouse')",
                [],
            )
            .expect("insert 0008-shaped row");
        }

        let store = crate::test_support::open_test_store_at(&db_path).await;
        let events = store.events();
        let new_id = events
            .insert(NewEvent {
                ts_unix_ms: 2,
                kind: "device_added".into(),
                criticality: EventCriticality::Event,
                title: "Device added".into(),
                summary: "USB keyboard".into(),
                details: None,
                source_ref: None,
                dedup_key: None,
                fields: vec![("device_id".into(), "usb:2".into())],
                path: Some("/dev/input/event3".into()),
            })
            .await
            .expect("insert event");
        let rows = events
            .list(
                "unix:1000",
                &EventFilter::new(TimeRange::from_unix_ms(0, 10), 10),
            )
            .expect("list");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, new_id);
        assert_eq!(
            rows[0].fields,
            vec![("device_id".to_string(), "usb:2".to_string())]
        );
        assert_eq!(rows[0].path.as_deref(), Some("/dev/input/event3"));
        assert!(rows[1].fields.is_empty());
        assert_eq!(rows[1].path, None);
        assert_eq!(
            rows[1].criticality,
            EventCriticality::Notify,
            "an old Event row (which notified) reads as Notify"
        );
    }

    /// A database at 0010 holding events at every old level, read state and
    /// detail columns upgrades to 0011: levels map Log -> Log, Event ->
    /// Notify, Alert -> Alert; ids, columns, indexes and read state survive;
    /// and an id freed before the upgrade is never handed out again. Fails if
    /// 0011 is removed from [`migrations`].
    #[tokio::test]
    async fn upgrading_a_0010_database_maps_event_criticality_to_four_levels() {
        use crate::query::TimeRange;
        use crate::repos::events::{EventCriticality, EventFilter, NewEvent};

        const ALICE: &str = "unix:1000";
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("store.db");
        {
            let mut conn = Connection::open(&db_path).expect("open fresh db");
            apply_common_pragmas(&conn).expect("pragmas");
            Migrations::new(vec![
                M::up(include_str!("../migrations/0001_init.sql")),
                M::up(include_str!(
                    "../migrations/0002_actions_log_rule_outcome.sql"
                )),
                M::up(include_str!("../migrations/0003_pillar_repositories.sql")),
                M::up(include_str!(
                    "../migrations/0004_series_metadata_null_identity.sql"
                )),
                M::up(include_str!("../migrations/0005_pillar_backend_gaps.sql")),
                M::up(include_str!("../migrations/0006_geo_asn_last_rtt.sql")),
                M::up(include_str!(
                    "../migrations/0007_installs_last_updated_index.sql"
                )),
                M::up(include_str!("../migrations/0008_events.sql")),
                M::up(include_str!("../migrations/0009_event_details.sql")),
                M::up(include_str!("../migrations/0010_unresolved_apps.sql")),
            ])
            .to_latest(&mut conn)
            .expect("apply 0001..0010 only");
            conn.execute_batch(
                r#"INSERT INTO events (ts_unix_ms, kind, criticality, title, summary, details, source_ref, dedup_key, fields, path)
                   VALUES (1, 'device_removed', 0, 'Log row', 's1', 'd1', NULL, NULL, NULL, NULL),
                          (2, 'install_added', 1, 'Event row', 's2', NULL, '{"InstallPackage":{"key":"msi:a"}}', 'install:a',
                           '[{"key":"publisher","value":"Contoso"}]', 'C:\Program Files\A'),
                          (3, 'device_added', 2, 'Alert row', 's3', NULL, NULL, 'dev:1', NULL, NULL),
                          (4, 'install_added', 1, 'Read Event row', 's4', NULL, NULL, NULL, NULL, NULL),
                          (5, 'install_added', 1, 'Pruned row', 's5', NULL, NULL, NULL, NULL, NULL);
                   DELETE FROM events WHERE id = 5;
                   INSERT INTO event_read_marks (user_key, up_to_id, updated_unix_ms) VALUES ('unix:1000', 0, 1);
                   INSERT INTO event_reads (user_key, event_id, read_at_unix_ms) VALUES ('unix:1000', 4, 1);"#,
            )
            .expect("insert 0010-shaped rows");
        }

        let store = crate::test_support::open_test_store_at(&db_path).await;
        let conn = store.reader_for_test();
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .expect("user_version");
        assert_eq!(version, latest_user_version());

        let columns: Vec<String> = conn
            .prepare("SELECT name FROM pragma_table_info('events') ORDER BY cid")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            columns,
            [
                "id",
                "ts_unix_ms",
                "kind",
                "criticality",
                "title",
                "summary",
                "details",
                "source_ref",
                "dedup_key",
                "fields",
                "path"
            ]
        );
        let indexes: Vec<String> = conn
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'events' \
                 AND name NOT LIKE 'sqlite_%' ORDER BY name",
            )
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            indexes,
            [
                "idx_events_criticality",
                "idx_events_dedup",
                "idx_events_kind",
                "idx_events_ts"
            ]
        );
        let leftover: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'events_new'",
                [],
                |row| row.get(0),
            )
            .expect("leftover");
        assert_eq!(leftover, 0);
        drop(conn);

        let events = store.events();
        let rows = events
            .list(ALICE, &EventFilter::new(TimeRange::from_unix_ms(0, 10), 10))
            .expect("list");
        let summary: Vec<_> = rows
            .iter()
            .map(|row| (row.id, row.criticality, row.read))
            .collect();
        assert_eq!(
            summary,
            vec![
                (4, EventCriticality::Notify, true),
                (3, EventCriticality::Alert, false),
                (2, EventCriticality::Notify, false),
                (1, EventCriticality::Log, true),
            ]
        );
        let detailed = &rows[2];
        assert_eq!(detailed.title, "Event row");
        assert_eq!(
            detailed.source_ref.as_deref(),
            Some(r#"{"InstallPackage":{"key":"msi:a"}}"#)
        );
        assert_eq!(detailed.dedup_key.as_deref(), Some("install:a"));
        assert_eq!(
            detailed.fields,
            vec![("publisher".to_string(), "Contoso".to_string())]
        );
        assert_eq!(detailed.path.as_deref(), Some(r"C:\Program Files\A"));
        assert_eq!(rows[3].details.as_deref(), Some("d1"));
        assert_eq!(events.unread_count(ALICE).expect("count"), 2);

        let next = events
            .insert(NewEvent {
                ts_unix_ms: 6,
                kind: "install_added".into(),
                criticality: EventCriticality::Notify,
                title: "After upgrade".into(),
                summary: "s6".into(),
                details: None,
                source_ref: None,
                dedup_key: None,
                fields: Vec::new(),
                path: None,
            })
            .await
            .expect("insert after upgrade");
        assert_eq!(next, 6, "id 5 was handed out before the upgrade");

        let raw = Connection::open(&db_path).expect("open raw connection");
        apply_common_pragmas(&raw).expect("pragmas");
        let insert = |level: i64| {
            raw.execute(
                "INSERT INTO events (ts_unix_ms, kind, criticality, title, summary) VALUES (7, 'x', ?1, 't', 's')",
                [level],
            )
        };
        assert!(insert(3).is_ok(), "Alert is stored as 3");
        assert!(insert(4).is_err(), "the CHECK refuses levels above Alert");
    }

    /// Upgrading a 0011 database removes only `alert_fired` rows and never
    /// hands out a freed id again. Fails if 0012 is removed from [`migrations`].
    #[test]
    fn migration_0012_drops_only_alert_fired_events() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut conn = Connection::open(dir.path().join("store.db")).expect("open");
        apply_common_pragmas(&conn).expect("pragmas");
        migrations()
            .to_version(&mut conn, 11)
            .expect("apply to 0011");
        conn.execute_batch(
            "INSERT INTO events (ts_unix_ms, kind, criticality, title, summary)
             VALUES (1, 'alert_fired', 3, 'a', 's'),
                    (2, 'install_added', 1, 'b', 's'),
                    (3, 'alert_fired', 3, 'c', 's'),
                    (4, 'device_added', 2, 'd', 's');",
        )
        .expect("seed");

        migrations().to_latest(&mut conn).expect("apply 0012");

        let kept: Vec<(i64, String)> = conn
            .prepare("SELECT id, kind FROM events ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            kept,
            [
                (2, "install_added".to_string()),
                (4, "device_added".to_string())
            ]
        );

        conn.execute(
            "INSERT INTO events (ts_unix_ms, kind, criticality, title, summary) VALUES (5, 'x', 0, 't', 's')",
            [],
        )
        .expect("insert");
        assert_eq!(conn.last_insert_rowid(), 5);
    }

    /// Upgrading a 0012 database keeps its runs and adds the start-time
    /// index. Fails if 0013 is removed from [`migrations`].
    #[test]
    fn migration_0013_indexes_probe_runs_by_start_time() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut conn = Connection::open(dir.path().join("store.db")).expect("open");
        apply_common_pragmas(&conn).expect("pragmas");
        migrations()
            .to_version(&mut conn, 12)
            .expect("apply to 0012");
        conn.execute(
            "INSERT INTO probe_runs (target_id, started_unix_ms, success) VALUES ('t', 1, 1)",
            [],
        )
        .expect("seed");

        migrations().to_latest(&mut conn).expect("apply 0013");

        let runs: i64 = conn
            .query_row("SELECT COUNT(*) FROM probe_runs", [], |row| row.get(0))
            .unwrap();
        assert_eq!(runs, 1);
        let plan: String = conn
            .query_row(
                "EXPLAIN QUERY PLAN DELETE FROM probe_runs WHERE started_unix_ms < 5",
                [],
                |row| row.get(3),
            )
            .unwrap();
        assert!(plan.contains("idx_probe_runs_started"), "{plan}");
    }

    /// Upgrading a 0013 database keeps its events and adds an empty analysis
    /// table with a unique incident triple. Fails if 0014 is removed from
    /// [`migrations`].
    #[test]
    fn migration_0014_adds_the_incident_analysis_table() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut conn = Connection::open(dir.path().join("store.db")).expect("open");
        apply_common_pragmas(&conn).expect("pragmas");
        migrations()
            .to_version(&mut conn, 13)
            .expect("apply to 0013");
        conn.execute(
            "INSERT INTO reachability_events (target_id, ts_unix_ms, kind, summary, event_json)
             VALUES ('t', 1, 'endpoint_down', 's', '{}')",
            [],
        )
        .expect("seed");

        migrations().to_latest(&mut conn).expect("apply 0014");

        let events: i64 = conn
            .query_row("SELECT COUNT(*) FROM reachability_events", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(events, 1);
        let insert = "INSERT INTO reachability_incident_analysis
             (target_id, kind, ts_unix_ms, cause_ttl, basis, analysis_json)
             VALUES ('t', 'endpoint_down', 1, 4, 'LastAnsweringHop', '{}')";
        conn.execute(insert, []).expect("first analysis row");
        assert!(
            conn.execute(insert, []).is_err(),
            "one analysis per incident triple"
        );
    }

    /// Upgrading a 0013 database keeps its rows, adds the per-app usage
    /// tables and seeds the reserved Other and Total apps; reopening is a
    /// no-op.
    #[test]
    fn migration_0015_adds_process_usage_tables() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("store.db");
        {
            let mut conn = Connection::open(&path).expect("open");
            apply_common_pragmas(&conn).expect("pragmas");
            migrations()
                .to_version(&mut conn, 13)
                .expect("apply to 0013");
            conn.execute(
                "INSERT INTO probe_runs (target_id, started_unix_ms, success) VALUES ('t', 1, 1)",
                [],
            )
            .expect("seed");
            migrations().to_latest(&mut conn).expect("apply latest");
        }
        let conn = open_writer_connection(&path).expect("reopen is a no-op");
        let runs: i64 = conn
            .query_row("SELECT COUNT(*) FROM probe_runs", [], |row| row.get(0))
            .unwrap();
        assert_eq!(runs, 1);
        let reserved: Vec<String> = conn
            .prepare("SELECT app_key FROM process_apps ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(reserved, ["__other", "__total"]);
    }

    /// Alerts saved by 1.4.0 keep their acknowledgements and snoozes, get a
    /// dedup key per condition, and only the newest alert of each condition
    /// that can still end stays open. Fails if 0016 is removed from
    /// [`migrations`].
    #[test]
    fn migration_0016_separates_conditions_and_closes_alerts_left_active() {
        const LATER: i64 = i64::MAX;
        let dir = tempfile::tempdir().expect("tempdir");
        let mut conn = Connection::open(dir.path().join("store.db")).expect("open");
        apply_common_pragmas(&conn).expect("pragmas");
        migrations()
            .to_version(&mut conn, 15)
            .expect("apply to 0015");
        let context = |key: &str, summary: &str, details: serde_json::Value| {
            serde_json::json!({
                "context": { "summary": summary, "dedup_key": key, "details": details },
                "notifications_suppressed": true,
            })
            .to_string()
        };
        let down = || {
            context(
                "r|t1",
                "t1 did not respond for 3 checks in a row; the failing hop is unknown",
                serde_json::json!({ "target": "t1", "consecutive_failures": "3" }),
            )
        };
        let latency = || {
            context(
                "r|t1",
                "t1 took 90.0 ms to respond, above the limit of 50.0 ms",
                serde_json::json!({ "target": "t1", "rtt_ms": "90", "threshold_ms": "50" }),
            )
        };
        let hop = context(
            "r|t1",
            "t1: the problem starts at hop 4 (3 checks in a row failed)",
            serde_json::json!({ "target": "t1", "hop_ttl": "4", "consecutive_failures": "3" }),
        );
        let path = context(
            "r|t1",
            "t1 now takes a different route (4 -> 5 hops, first at hop 2)",
            serde_json::json!({ "target": "t1" }),
        );
        let metric = context(
            "cpu",
            "CPU: 95% is above your limit of 90%",
            serde_json::json!({ "value": "95", "threshold": "90" }),
        );
        let bandwidth = context(
            "net|app-1|Outbound",
            "Firefox is using more bandwidth than your limit (500 KB/s)",
            serde_json::json!({ "app": "Firefox", "observed_bps": "9" }),
        );
        let package = context(
            "pkg|winget:git",
            "Updated package Git",
            serde_json::json!({ "package": "Git", "source": "winget" }),
        );
        let builtin = context(
            "builtin:events:install_failed:7",
            "Git failed",
            serde_json::json!({ "event_id": "7" }),
        );
        // rule, fired, resolved, context, acknowledged, snoozed until
        type Row = (
            &'static str,
            i64,
            Option<i64>,
            Option<String>,
            Option<i64>,
            Option<i64>,
        );
        let rows: [Row; 15] = [
            ("r", 100, None, Some(down()), None, None),
            ("r", 200, None, Some(down()), Some(250), None),
            ("r", 210, None, Some(latency()), None, None),
            ("r", 220, None, Some(latency()), Some(230), None),
            ("r", 230, None, Some(latency()), None, Some(LATER)),
            ("r", 240, None, Some(hop), None, Some(1)),
            ("r", 250, None, Some(path), None, None),
            ("r", 50, Some(60), Some(down()), None, None),
            ("cpu", 300, None, Some(metric), None, None),
            ("net", 310, None, Some(bandwidth), None, None),
            ("pkg", 320, None, Some(package), None, None),
            (
                "builtin:events:install_failed",
                330,
                None,
                Some(builtin),
                None,
                None,
            ),
            ("r", 340, None, Some("{broken".into()), None, None),
            ("r", 350, None, None, None, None),
            ("r", 360, None, Some("[]".into()), None, None),
        ];
        for (rule, fired, resolved, context, acknowledged, snoozed) in &rows {
            conn.execute(
                "INSERT INTO alerts (rule_id, fired_at_unix_ms, resolved_at_unix_ms, severity,
                                     context_json, acknowledged_at_unix_ms, snoozed_until_unix_ms)
                 VALUES (?1, ?2, ?3, 'warning', ?4, ?5, ?6)",
                rusqlite::params![rule, fired, resolved, context, acknowledged, snoozed],
            )
            .expect("seed");
        }

        migrations().to_latest(&mut conn).expect("apply 0016");

        type Upgraded = (
            Option<i64>,
            bool,
            bool,
            Option<i64>,
            Option<i64>,
            Option<String>,
        );
        let upgraded: Vec<Upgraded> = conn
            .prepare(
                "SELECT resolved_at_unix_ms, pairs_with_resolve, clear_quietly,
                        acknowledged_at_unix_ms, snoozed_until_unix_ms, context_json
                 FROM alerts ORDER BY id",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        // resolved, pairs, quiet, dedup key
        let expected: [(Option<i64>, bool, bool, Option<&str>); 15] = [
            (Some(200), true, false, Some("r|t1|down")),
            (None, true, false, Some("r|t1|down")),
            (Some(210), false, false, Some("r|t1|latency")),
            (None, false, false, Some("r|t1|latency")),
            (None, false, false, Some("r|t1|latency")),
            (Some(240), false, false, Some("r|t1|hop")),
            (Some(250), false, false, Some("r|t1|path")),
            (Some(60), true, false, Some("r|t1|down")),
            (None, true, true, Some("cpu")),
            (None, true, true, Some("net|app-1|Outbound")),
            (Some(320), false, false, Some("pkg|winget:git|updated")),
            (
                Some(330),
                false,
                false,
                Some("builtin:events:install_failed:7"),
            ),
            (Some(340), false, false, None),
            (Some(350), false, false, None),
            (Some(360), false, false, None),
        ];
        for (n, (row, expected)) in upgraded.iter().zip(&expected).enumerate() {
            let context: Option<serde_json::Value> = row
                .5
                .as_deref()
                .and_then(|json| serde_json::from_str(json).ok());
            let key = context
                .as_ref()
                .and_then(|json| json["context"]["dedup_key"].as_str());
            assert_eq!((row.0, row.1, row.2, key), *expected, "alert {}", n + 1);
            if key.is_some() {
                assert_eq!(
                    context.expect("context")["notifications_suppressed"],
                    serde_json::Value::Bool(true)
                );
            }
            assert_eq!((row.3, row.4), (rows[n].4, rows[n].5), "alert {}", n + 1);
        }
        assert_eq!(upgraded[12].5.as_deref(), Some("{broken"));
        let left_over: i64 = conn
            .query_row("SELECT COUNT(*) FROM temp.sqlite_master", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(left_over, 0, "the migration drops its working tables");
    }

    /// Rows stored as failed because of a misread Windows Installer status
    /// are repaired or removed; real failures and everything else stay.
    #[test]
    fn migration_0017_repairs_false_install_failures() {
        const FALSE: &str = "MSI installer error (NULL)";
        const REAL: &str = "MSI installer error 1603";
        let dir = tempfile::tempdir().expect("tempdir");
        let mut conn = Connection::open(dir.path().join("store.db")).expect("open");
        apply_common_pragmas(&conn).expect("pragmas");
        migrations()
            .to_version(&mut conn, 16)
            .expect("apply to 0016");

        // id, time, package key, change, reason
        let history = [
            (1, 100, "msi:present", "failed", Some(FALSE)),
            (2, 200, "msi:present", "failed", Some(FALSE)),
            (3, 100, "msi:gone", "failed", Some(FALSE)),
            (4, 100, "msi:later", "failed", Some(FALSE)),
            (5, 200, "msi:later", "uninstalled", None),
            (6, 100, "msi:real", "failed", Some(REAL)),
            (7, 100, "msi:good", "installed", None),
        ];
        for (id, ts, key, change, reason) in history {
            conn.execute(
                "INSERT INTO installs_events
                     (id, ts_unix_ms, change_kind, precision, detected_by, source, package_key,
                      name, failure_reason)
                 VALUES (?1, ?2, ?3, 'exact', 'msi', 'windows_registry', ?4, ?4, ?5)",
                rusqlite::params![id, ts, change, key, reason],
            )
            .expect("seed history");
        }
        for (ordinal, key) in ["msi:present", "msi:real"].into_iter().enumerate() {
            conn.execute(
                "INSERT INTO install_inventory
                     (scan_source, ordinal, package_key, name, source, package_json)
                 VALUES ('windows_registry', ?1, ?2, ?2, 'windows_registry', '{}')",
                rusqlite::params![ordinal as i64, key],
            )
            .expect("seed inventory");
        }
        for (id, kind, reason) in [
            (1, "install_failed", FALSE),
            (2, "install_failed", REAL),
            (3, "install_added", FALSE),
        ] {
            conn.execute(
                "INSERT INTO events (id, ts_unix_ms, kind, criticality, title, summary)
                 VALUES (?1, 1, ?2, 3, 't', 'App failed to install: ' || ?3)",
                rusqlite::params![id, kind, reason],
            )
            .expect("seed event");
            conn.execute(
                "INSERT INTO event_reads (user_key, event_id, read_at_unix_ms)
                 VALUES ('u', ?1, 1)",
                [id],
            )
            .expect("seed read");
        }
        // rule, event id, reason; event 9 was already pruned
        for (rule, event_id, reason) in [
            ("builtin:events:install_failed", 1, FALSE),
            ("builtin:events:install_failed", 2, REAL),
            ("builtin:events:install_failed", 9, FALSE),
            ("builtin:events:install_added", 3, FALSE),
        ] {
            let context = serde_json::json!({ "context": {
                "summary": format!("App failed to install: {reason}"),
                "dedup_key": format!("{rule}:{event_id}"),
            }});
            conn.execute(
                "INSERT INTO alerts (rule_id, fired_at_unix_ms, severity, context_json)
                 VALUES (?1, 1, 'warning', ?2)",
                rusqlite::params![rule, context.to_string()],
            )
            .expect("seed alert");
        }
        conn.execute(
            "INSERT INTO alerts (rule_id, fired_at_unix_ms, severity, context_json)
             VALUES ('builtin:events:install_failed', 1, 'warning', '{broken')",
            [],
        )
        .expect("seed unreadable alert");

        migrations().to_latest(&mut conn).expect("apply 0017");

        let rows: Vec<(i64, String, Option<String>)> = conn
            .prepare("SELECT id, change_kind, failure_reason FROM installs_events ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let row = |id, change: &str, reason: Option<&str>| {
            (id, change.to_string(), reason.map(str::to_string))
        };
        assert_eq!(
            rows,
            [
                row(2, "installed", None),
                row(5, "uninstalled", None),
                row(6, "failed", Some(REAL)),
                row(7, "installed", None),
            ]
        );
        let ids = |sql: &str| -> Vec<i64> {
            conn.prepare(sql)
                .unwrap()
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        assert_eq!(ids("SELECT id FROM events ORDER BY id"), [2, 3]);
        assert_eq!(ids("SELECT event_id FROM event_reads ORDER BY 1"), [2, 3]);
        assert_eq!(ids("SELECT id FROM alerts ORDER BY id"), [2, 4, 5]);
        assert_eq!(
            ids("SELECT COUNT(*) FROM temp.sqlite_master"),
            [0],
            "the migration drops its working tables"
        );
    }

    /// A user rule's install failure alert goes when nothing records that
    /// failure; every alert that may be right stays.
    #[test]
    fn migration_0018_removes_false_install_alerts_of_user_rules() {
        const RULE: &str = "my_rule%1";
        let dir = tempfile::tempdir().expect("tempdir");
        let mut conn = Connection::open(dir.path().join("store.db")).expect("open");
        apply_common_pragmas(&conn).expect("pragmas");
        migrations()
            .to_version(&mut conn, 17)
            .expect("apply to 0017");

        // time, package key, change
        for (ts, key, change) in [
            (100, "np:repaired|", "installed"),
            (200, "np:genuine|", "failed"),
            (400, "np:normal|", "installed"),
            (500, "np:other|", "failed"),
            (601, "np:later|", "failed"),
        ] {
            conn.execute(
                "INSERT INTO installs_events
                     (ts_unix_ms, change_kind, precision, detected_by, source, package_key, name)
                 VALUES (?1, ?2, 'exact', 'msi', 'windows_registry', ?3, ?3)",
                rusqlite::params![ts, change, key],
            )
            .expect("seed history");
        }
        for (ts, kind) in [(300, "install_failed"), (400, "install_added")] {
            conn.execute(
                "INSERT INTO events (ts_unix_ms, kind, criticality, title, summary)
                 VALUES (?1, ?2, 3, 't', 's')",
                rusqlite::params![ts, kind],
            )
            .expect("seed event");
        }

        let context = |rule: &str, summary: &str, package: &str, condition: &str| {
            serde_json::json!({ "context": {
                "summary": summary,
                "dedup_key": format!("{rule}|{package}|{condition}"),
            }})
            .to_string()
        };
        let failed =
            |rule: &str, package: &str| context(rule, "Install failed: App", package, "failed");
        let builtin = "builtin:events:install_failed";
        // rule, time, context
        let alerts = [
            // 1: its history row was repaired
            (RULE, 100, failed(RULE, "np:repaired|")),
            // 2: its history row was deleted
            (RULE, 150, failed(RULE, "np:deleted|")),
            // 3: a failed history row
            (RULE, 200, failed(RULE, "np:genuine|")),
            // 4: only the event
            (RULE, 300, failed(RULE, "np:event|")),
            // 5: the same rule on a normal install
            (
                RULE,
                400,
                context(RULE, "Installed package App", "np:normal|", "installed"),
            ),
            // 6: the failed row of that time is another package's
            (RULE, 500, failed(RULE, "np:mismatch|")),
            // 7: the failed row of that package is of another time
            (RULE, 600, failed(RULE, "np:later|")),
            // 8, 9: other rule types
            (
                "cpu",
                700,
                serde_json::json!({ "context": {
                    "summary": "Install failed: 95% is above your limit of 90%",
                    "dedup_key": "cpu",
                }})
                .to_string(),
            ),
            (
                "net",
                700,
                context("net", "App connected", "app-1", "failed"),
            ),
            // 10: a key that is not this rule's
            (RULE, 700, failed("myXrule-1", "np:deleted|")),
            // 11: a built-in rule
            (builtin, 700, failed(builtin, "np:deleted|")),
            // 12, 13: unreadable
            (RULE, 700, "{broken".to_string()),
            (RULE, 700, "[]".to_string()),
        ];
        for (rule, fired, context) in &alerts {
            conn.execute(
                "INSERT INTO alerts (rule_id, fired_at_unix_ms, severity, context_json)
                 VALUES (?1, ?2, 'warning', ?3)",
                rusqlite::params![rule, fired, context],
            )
            .expect("seed alert");
        }
        conn.execute(
            "INSERT INTO alerts (rule_id, fired_at_unix_ms, severity) VALUES ('r', 1, 'warning')",
            [],
        )
        .expect("seed alert without context");
        conn.execute(
            "INSERT INTO actions_log (rule_id, action_kind, fired_at_unix_ms)
             VALUES (?1, 'notify', 100)",
            [RULE],
        )
        .expect("seed audit entry");

        migrations().to_latest(&mut conn).expect("apply 0018");

        let ids: Vec<i64> = conn
            .prepare("SELECT id FROM alerts ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(ids, [3, 4, 5, 8, 9, 10, 11, 12, 13, 14]);
        let audit: i64 = conn
            .query_row("SELECT COUNT(*) FROM actions_log", [], |row| row.get(0))
            .unwrap();
        assert_eq!(audit, 1, "the audit trail stays");
    }

    #[test]
    fn actions_log_rejects_an_outcome_outside_the_fixed_set() {
        let conn =
            open_writer_connection(std::path::Path::new(":memory:")).expect("migrate empty db");
        let result = conn.execute(
            "INSERT INTO actions_log (action_kind, fired_at_unix_ms, outcome) VALUES ('notify', 1000, 'maybe')",
            [],
        );
        assert!(
            result.is_err(),
            "the outcome CHECK constraint should reject values outside ('succeeded', 'failed')"
        );
    }
}
