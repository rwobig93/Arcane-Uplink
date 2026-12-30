//! Databases written by released agents upgrade to the current schema without
//! losing rows, and a database from a newer build is refused untouched.
//!
//! The fixtures under `tests/fixtures/released/` were created by the released
//! agents themselves (see the README there), never by this build's migrations.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::Connection;
use tempfile::TempDir;
use uplink_store::compact::{CompactOutcome, Compactor};
use uplink_store::{Store, StoreConfig, StoreError};

/// A released fixture copied into a scratch directory, so tests never modify
/// the committed file.
struct ReleasedDb {
    _dir: TempDir,
    path: PathBuf,
}

impl ReleasedDb {
    fn copy(release: &str) -> Self {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/released")
            .join(format!("store-{release}.db"));
        let dir = tempfile::tempdir().expect("scratch dir");
        let path = dir.path().join("store.db");
        std::fs::copy(&fixture, &path).expect("copy the released fixture");
        Self { _dir: dir, path }
    }

    fn connection(&self) -> Connection {
        let conn = Connection::open(&self.path).expect("open the fixture copy");
        // A dropped store finishes writing in the background, slowly on a busy disk.
        conn.busy_timeout(std::time::Duration::from_secs(60))
            .expect("busy timeout");
        conn
    }

    fn user_version(&self) -> u32 {
        self.connection()
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .expect("user_version")
    }

    /// Row count of every user table.
    fn row_counts(&self) -> BTreeMap<String, i64> {
        let conn = self.connection();
        let tables: Vec<String> = conn
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = 'table' \
                 AND name NOT LIKE 'sqlite_%' ORDER BY name",
            )
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        tables
            .into_iter()
            .map(|table| {
                let count = conn
                    .query_row(&format!("SELECT COUNT(*) FROM \"{table}\""), [], |row| {
                        row.get(0)
                    })
                    .unwrap();
                (table, count)
            })
            .collect()
    }

    fn schema(&self) -> Vec<(String, String)> {
        self.connection()
            .prepare("SELECT name, IFNULL(sql, '') FROM sqlite_master ORDER BY name")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.connection()
            .query_row(sql, [], |row| row.get(0))
            .unwrap()
    }

    async fn open(&self) -> Result<Store, StoreError> {
        Store::open(StoreConfig::at_path(&self.path)).await
    }
}

/// Opens a released fixture and checks that every table it had keeps its rows,
/// apart from `expected_loss`, and that a second open changes nothing.
async fn assert_upgrades(release: &str, released_version: u32, expected_loss: &[(&str, i64)]) {
    let db = ReleasedDb::copy(release);
    assert_eq!(db.user_version(), released_version, "fixture {release}");
    let before = db.row_counts();

    drop(db.open().await.expect("upgrade the released database"));

    assert_eq!(db.user_version(), Store::supported_schema_version());
    let after = db.row_counts();
    for (table, rows) in &before {
        let lost = expected_loss
            .iter()
            .find(|(name, _)| name == table)
            .map_or(0, |(_, lost)| *lost);
        assert_eq!(
            after.get(table),
            Some(&(rows - lost)),
            "{release}: rows of `{table}`"
        );
    }
    for key in [
        "settings",
        "alerts",
        "install_inventory",
        "events",
        "probe_runs",
    ] {
        assert!(before[key] > 0, "{release}: the fixture has `{key}` rows");
    }

    let schema = db.schema();
    drop(db.open().await.expect("reopen the upgraded database"));
    assert_eq!(
        db.schema(),
        schema,
        "{release}: a second open migrates nothing"
    );
    assert_eq!(
        db.row_counts(),
        after,
        "{release}: a second open keeps every row"
    );
}

#[tokio::test]
async fn a_0_5_0_database_upgrades_without_losing_rows() {
    assert_upgrades("v0.5.0", 13, &[]).await;
}

#[tokio::test]
async fn a_0_1_0_database_upgrades_and_only_drops_retired_alert_events() {
    // Migration 0012 deletes the retired `alert_fired` event kind; the 0.1.0
    // fixture holds one such row.
    assert_upgrades("v0.1.0", 10, &[("events", 1)]).await;
}

/// A released store converts to incremental auto-vacuum when the agent opens
/// it, keeping every row, and opens like any upgraded store afterwards.
#[tokio::test]
async fn a_released_database_converts_at_open_and_keeps_its_rows() {
    for (release, expected_loss) in [("v0.5.0", 0), ("v0.1.0", 1)] {
        let db = ReleasedDb::copy(release);
        assert_eq!(db.count("PRAGMA auto_vacuum"), 0, "{release}");
        let before = db.row_counts();

        let compactor = Compactor::startup(Arc::new(|_: &Path| Some(u64::MAX)));
        let (store, outcome) =
            Store::open_with_compaction(StoreConfig::at_path(&db.path), &compactor)
                .await
                .expect("upgrade and convert the released database");
        assert!(
            matches!(outcome, Ok(CompactOutcome::Compacted(report)) if report.incremental),
            "{release}: {outcome:?}"
        );
        assert!(store.reclaims_free_pages().unwrap());
        drop(store);

        assert_eq!(db.user_version(), Store::supported_schema_version());
        assert_eq!(db.count("PRAGMA auto_vacuum"), 2, "{release}");
        let after = db.row_counts();
        let lost: i64 = before
            .iter()
            .map(|(table, rows)| rows - after.get(table).copied().unwrap_or(0))
            .sum();
        assert_eq!(lost, expected_loss, "{release}: only migrations drop rows");
        let integrity: String = db
            .connection()
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .unwrap();
        assert_eq!(integrity, "ok", "{release}");

        let schema = db.schema();
        drop(db.open().await.expect("reopen the converted database"));
        assert_eq!(
            db.schema(),
            schema,
            "{release}: a second open migrates nothing"
        );
        assert_eq!(
            db.row_counts(),
            after,
            "{release}: a second open keeps every row"
        );
    }
}

#[tokio::test]
async fn a_0_1_0_database_maps_event_criticality_to_four_levels() {
    let db = ReleasedDb::copy("v0.1.0");
    let old_alerts =
        db.count("SELECT COUNT(*) FROM events WHERE criticality = 2 AND kind != 'alert_fired'");
    let old_events = db.count("SELECT COUNT(*) FROM events WHERE criticality = 1");
    assert!(old_alerts > 0 && old_events > 0);

    drop(db.open().await.expect("upgrade"));

    assert_eq!(
        db.count("SELECT COUNT(*) FROM events WHERE criticality = 3"),
        old_alerts
    );
    assert_eq!(
        db.count("SELECT COUNT(*) FROM events WHERE criticality = 2"),
        old_events
    );
    assert_eq!(
        db.count("SELECT COUNT(*) FROM events WHERE kind = 'alert_fired'"),
        0
    );
}

#[tokio::test]
async fn a_database_from_a_newer_build_is_refused_and_left_unchanged() {
    let db = ReleasedDb::copy("v0.5.0");
    let supported = Store::supported_schema_version();
    let found = supported + 1;
    db.connection()
        .pragma_update(None, "user_version", found)
        .unwrap();
    let bytes = std::fs::read(&db.path).unwrap();

    let err = match db.open().await {
        Ok(_) => panic!("a newer database must not open"),
        Err(err) => err,
    };

    assert!(
        matches!(err, StoreError::SchemaTooNew { found: f, supported: s } if f == found && s == supported),
        "got {err:?}"
    );
    assert!(err.is_schema_too_new());
    let message = err.to_string();
    assert!(
        message.contains("newer version of Arcane Uplink"),
        "{message}"
    );
    assert!(message.contains(&format!("schema {found}")), "{message}");
    assert_eq!(
        std::fs::read(&db.path).unwrap(),
        bytes,
        "the file is untouched"
    );
    assert_eq!(db.user_version(), found);
}
