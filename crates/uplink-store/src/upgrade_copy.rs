//! [`UpgradeCopy`]: a copy of the database as it was before a newer build
//! migrates it, because migrations cannot be undone.
//!
//! One copy is kept, as `<database>.pre-upgrade`, and replaced by the next
//! migration. It is written with `VACUUM INTO`, which reads one consistent
//! state including the write-ahead log, under a temporary name first, so an
//! earlier copy stays until the new one is complete.
//!
//! The copy is a precaution, never a condition: whatever goes wrong with it is
//! logged and the store opens without one. It runs on its own connection,
//! which is closed again before the store opens the database, and so also
//! before a damaged database is set aside (see [`crate::recovery`]).

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags};

use crate::compact::{FreeSpace, STARTUP_MAX_FILE_BYTES};
use crate::error::StoreError;
use crate::schema::supported_schema_version;

const SUFFIX: &str = ".pre-upgrade";
const PARTIAL_SUFFIX: &str = ".pre-upgrade.partial";

/// Free disk the copy needs, as a multiple of the database: the copy itself
/// plus the room the migration may need after it.
const FREE_SPACE_FACTOR: u64 = 3;
/// Free disk left on top of that.
const FREE_SPACE_HEADROOM_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug)]
enum CopyOutcome {
    /// No migration is due, or there is nothing to keep.
    NotNeeded,
    Kept {
        bytes: u64,
        took: Duration,
    },
    Skipped(String),
}

pub(crate) struct UpgradeCopy {
    db_path: PathBuf,
    free_space: FreeSpace,
    /// Larger databases are not copied: the service manager only waits so long
    /// for a start.
    max_bytes: u64,
}

impl UpgradeCopy {
    pub(crate) fn new(db_path: &Path, free_space: &FreeSpace) -> Self {
        Self {
            db_path: db_path.to_path_buf(),
            free_space: Arc::clone(free_space),
            max_bytes: STARTUP_MAX_FILE_BYTES,
        }
    }

    /// Copies the database if opening it is about to migrate it.
    pub(crate) async fn keep(self) {
        let path = self.path(SUFFIX);
        let path = path.display();
        match tokio::task::spawn_blocking(move || self.try_keep()).await {
            Ok(Ok(CopyOutcome::NotNeeded)) => {}
            Ok(Ok(CopyOutcome::Kept { bytes, took })) => {
                tracing::info!(%path, bytes, ?took, "kept a copy of the database before upgrading it");
            }
            Ok(Ok(CopyOutcome::Skipped(reason))) => {
                tracing::warn!(%reason, "upgrading the database without keeping a copy");
            }
            Ok(Err(err)) => {
                tracing::warn!(%err, "upgrading the database without keeping a copy");
            }
            Err(err) => {
                tracing::warn!(%err, "upgrading the database without keeping a copy");
            }
        }
    }

    fn try_keep(&self) -> Result<CopyOutcome, StoreError> {
        if !self.db_path.exists() {
            return Ok(CopyOutcome::NotNeeded);
        }
        let conn = Connection::open_with_flags(
            &self.db_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        // Closing must leave the write-ahead log for the store to handle.
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        let version: u32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version == 0 || version >= supported_schema_version() {
            return Ok(CopyOutcome::NotNeeded);
        }
        let partial = self.path(PARTIAL_SUFFIX);
        if partial.exists() {
            // The start that wrote it was ended in the middle, perhaps for
            // taking too long, which another copy would only repeat.
            self.discard_partial();
            return Ok(CopyOutcome::Skipped(
                "an earlier start was interrupted while copying".into(),
            ));
        }
        if let Some(reason) = self.no_room()? {
            return Ok(CopyOutcome::Skipped(reason));
        }
        let started = Instant::now();
        let written = self.write(&conn, &partial);
        if written.is_err() {
            self.discard_partial();
        }
        Ok(CopyOutcome::Kept {
            bytes: written?,
            took: started.elapsed(),
        })
    }

    /// Why the copy does not fit, `None` when it does.
    fn no_room(&self) -> Result<Option<String>, StoreError> {
        let wal = std::fs::metadata(self.path("-wal")).map_or(0, |meta| meta.len());
        let bytes = std::fs::metadata(&self.db_path)?.len() + wal;
        if bytes > self.max_bytes {
            let limit = self.max_bytes;
            return Ok(Some(format!(
                "the database is {bytes} bytes, over the {limit} byte copy limit"
            )));
        }
        let folder = self
            .db_path
            .parent()
            .filter(|folder| !folder.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let needed = bytes * FREE_SPACE_FACTOR + FREE_SPACE_HEADROOM_BYTES;
        Ok(match (self.free_space)(folder) {
            Some(free) if free >= needed => None,
            Some(free) => Some(format!("{free} bytes free on the disk, {needed} needed")),
            None => Some("the free disk space could not be read".into()),
        })
    }

    /// Writes the copy to `partial` and moves it into place.
    fn write(&self, conn: &Connection, partial: &Path) -> Result<u64, StoreError> {
        let target = partial
            .to_str()
            .ok_or_else(|| io::Error::other("the database path is not valid Unicode"))?;
        // SQLite accepts an existing empty file, so the permissions are set
        // before there is anything to read.
        let empty = File::create_new(partial)?;
        empty.set_permissions(std::fs::metadata(&self.db_path)?.permissions())?;
        drop(empty);
        conn.execute("VACUUM INTO ?1", [target])?;
        let copy = OpenOptions::new().write(true).open(partial)?;
        copy.sync_all()?;
        let bytes = copy.metadata()?.len();
        drop(copy);
        std::fs::rename(partial, self.path(SUFFIX))?;
        Ok(bytes)
    }

    fn discard_partial(&self) {
        for suffix in [
            PARTIAL_SUFFIX.to_owned(),
            format!("{PARTIAL_SUFFIX}-journal"),
        ] {
            match std::fs::remove_file(self.path(&suffix)) {
                Err(err) if err.kind() != io::ErrorKind::NotFound => {
                    tracing::warn!(%err, "incomplete database copy not deleted");
                }
                _ => {}
            }
        }
    }

    fn path(&self, suffix: &str) -> PathBuf {
        let mut path = self.db_path.clone().into_os_string();
        path.push(suffix);
        PathBuf::from(path)
    }
}

#[cfg(test)]
mod tests {
    use rusqlite_migration::{Migrations, M};
    use tempfile::TempDir;

    use super::*;
    use crate::compact::Compactor;
    use crate::{Store, StoreConfig};

    const PLENTY: Option<u64> = Some(u64::MAX);

    /// A database of an old schema with one row that is only in its
    /// write-ahead log.
    struct Fixture {
        _dir: TempDir,
        path: PathBuf,
        _writer: Connection,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("store.db");
            let mut writer = Connection::open(&path).expect("open");
            writer
                .pragma_update(None, "journal_mode", "WAL")
                .expect("wal");
            Migrations::new(vec![
                M::up(include_str!("../migrations/0001_init.sql")),
                M::up(include_str!(
                    "../migrations/0002_actions_log_rule_outcome.sql"
                )),
                M::up(include_str!("../migrations/0003_pillar_repositories.sql")),
            ])
            .to_latest(&mut writer)
            .expect("an old schema");
            writer
                .execute_batch(
                    "PRAGMA wal_checkpoint(TRUNCATE); PRAGMA wal_autocheckpoint = 0;
                     INSERT INTO settings (key, value, updated_at_unix_ms) VALUES ('kept', x'01', 1);",
                )
                .expect("a row in the log");
            Self {
                _dir: dir,
                path,
                _writer: writer,
            }
        }

        fn copy(&self) -> PathBuf {
            self.file(SUFFIX)
        }

        fn file(&self, suffix: &str) -> PathBuf {
            UpgradeCopy::new(&self.path, &free(None)).path(suffix)
        }

        async fn open(&self, available: Option<u64>) -> Store {
            open(&self.path, available).await
        }
    }

    fn free(bytes: Option<u64>) -> FreeSpace {
        Arc::new(move |_| bytes)
    }

    async fn open(path: &Path, available: Option<u64>) -> Store {
        let compactor = Compactor::startup(free(available));
        Store::open_or_recover(StoreConfig::at_path(path), &compactor)
            .await
            .expect("the store opens")
            .0
    }

    fn schema_and_rows(path: &Path) -> (u32, i64) {
        let conn = Connection::open(path).expect("open");
        let check: String = conn
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .expect("check");
        assert_eq!(check, "ok");
        (
            conn.query_row("PRAGMA user_version", [], |row| row.get(0))
                .expect("version"),
            conn.query_row(
                "SELECT COUNT(*) FROM settings WHERE key = 'kept'",
                [],
                |row| row.get(0),
            )
            .expect("rows"),
        )
    }

    #[tokio::test]
    async fn a_migration_leaves_one_complete_copy_of_the_old_database() {
        let fixture = Fixture::new();
        std::fs::write(fixture.copy(), b"an earlier copy").expect("write");
        let store = fixture.open(PLENTY).await;
        assert!(store.settings().get("kept").expect("read").is_some());
        assert_eq!(schema_and_rows(&fixture.copy()), (3, 1));
        assert!(!fixture.file(PARTIAL_SUFFIX).exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| {
                let meta = std::fs::metadata(path).expect("metadata");
                meta.permissions().mode() & 0o777
            };
            assert_eq!(mode(&fixture.copy()), mode(&fixture.path));
        }

        drop(store);
        let before = std::fs::read(fixture.copy()).expect("read");
        fixture.open(PLENTY).await;
        let after = std::fs::read(fixture.copy()).expect("read");
        assert!(before == after, "a migrated database is not copied again");
    }

    #[tokio::test]
    async fn a_new_database_is_not_copied() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("store.db");
        open(&path, PLENTY).await;
        open(&path, PLENTY).await;
        assert!(!UpgradeCopy::new(&path, &free(None)).path(SUFFIX).exists());
    }

    #[tokio::test]
    async fn without_room_the_store_still_upgrades_and_an_earlier_copy_stays() {
        for available in [Some(FREE_SPACE_HEADROOM_BYTES), Some(0), None] {
            let fixture = Fixture::new();
            std::fs::write(fixture.copy(), b"an earlier copy").expect("write");
            let store = fixture.open(available).await;
            assert!(store.settings().get("kept").expect("read").is_some());
            let copy = std::fs::read(fixture.copy()).expect("read");
            assert_eq!(copy, b"an earlier copy");
        }
    }

    #[test]
    fn a_database_over_the_limit_is_not_copied() {
        let fixture = Fixture::new();
        let mut copy = UpgradeCopy::new(&fixture.path, &free(PLENTY));
        copy.max_bytes = 1;
        assert!(matches!(copy.try_keep(), Ok(CopyOutcome::Skipped(_))));
        assert!(!fixture.copy().exists());
    }

    #[tokio::test]
    async fn a_failed_copy_does_not_stop_the_store_from_opening() {
        let fixture = Fixture::new();
        // A folder in its place makes the last step fail.
        std::fs::create_dir(fixture.copy()).expect("create");
        let store = fixture.open(PLENTY).await;
        assert!(store.settings().get("kept").expect("read").is_some());
        assert!(!fixture.file(PARTIAL_SUFFIX).exists());
    }

    #[tokio::test]
    async fn an_interrupted_copy_is_removed_and_not_repeated() {
        let fixture = Fixture::new();
        std::fs::write(fixture.file(PARTIAL_SUFFIX), b"half").expect("write");
        let store = fixture.open(PLENTY).await;
        assert!(store.settings().get("kept").expect("read").is_some());
        assert!(!fixture.file(PARTIAL_SUFFIX).exists());
        assert!(!fixture.copy().exists());
    }

    #[tokio::test]
    async fn a_damaged_database_is_set_aside_and_an_earlier_copy_stays() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("store.db");
        std::fs::write(&path, vec![7; 8192]).expect("write");
        let copy = UpgradeCopy::new(&path, &free(None)).path(SUFFIX);
        std::fs::write(&copy, b"an earlier copy").expect("write");
        let store = open(&path, PLENTY).await;
        assert!(store.settings().get("kept").expect("read").is_none());
        assert_eq!(std::fs::read(&copy).expect("read"), b"an earlier copy");
        let damaged = crate::recovery::DamagedCopy::list(&path).expect("list");
        assert_eq!(damaged.len(), 1);
    }
}
