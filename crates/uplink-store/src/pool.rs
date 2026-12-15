//! Read-only reader pool. WAL mode allows any number of concurrent readers
//! alongside the single writer connection owned by [`crate::writer::StoreWriter`],
//! so repositories borrow a connection from here for every query and never
//! construct one themselves (connection construction is crate-private,
//! see `schema.rs` / this module).

use std::path::Path;

use r2d2::PooledConnection;
use r2d2_sqlite::SqliteConnectionManager;
use rusqlite::OpenFlags;

use crate::error::StoreError;
use std::time::Duration;

pub(crate) type PooledConn = PooledConnection<SqliteConnectionManager>;

/// Pool of read-only connections. Cheap to clone (wraps an `r2d2::Pool`,
/// itself an `Arc`).
#[derive(Clone)]
pub(crate) struct ReaderPool {
    pool: r2d2::Pool<SqliteConnectionManager>,
}

impl ReaderPool {
    pub(crate) fn open(db_path: &Path, size: u32) -> Result<Self, StoreError> {
        // Opened read-only, so any change to the database fails with
        // `SQLITE_READONLY` and a write can only go through the writer.
        // `VACUUM INTO` (`Store::snapshot_to`) still works: it writes only
        // its output file. `PRAGMA query_only` would refuse that too.
        let manager = SqliteConnectionManager::file(db_path)
            .with_flags(
                OpenFlags::SQLITE_OPEN_READ_ONLY
                    | OpenFlags::SQLITE_OPEN_URI
                    | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .with_init(|conn| {
                conn.busy_timeout(Duration::from_secs(5))?;
                conn.pragma_update(None, "foreign_keys", "ON")?;
                Ok(())
            });
        let pool = r2d2::Pool::builder()
            .max_size(size.max(1))
            .build(manager)
            .map_err(StoreError::Pool)?;
        Ok(Self { pool })
    }

    pub(crate) fn get(&self) -> Result<PooledConn, StoreError> {
        self.pool.get().map_err(StoreError::Pool)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::{Connection, ErrorCode};

    /// A WAL database with its writer connection still open, as under a
    /// running store.
    fn seeded_db() -> (tempfile::TempDir, std::path::PathBuf, Connection) {
        let dir = tempfile::tempdir().expect("create tempdir");
        let path = dir.path().join("pool.db");
        let conn = Connection::open(&path).expect("open db file");
        conn.pragma_update(None, "journal_mode", "WAL")
            .expect("wal mode");
        conn.execute_batch("CREATE TABLE t (v INTEGER); INSERT INTO t (v) VALUES (1);")
            .expect("seed");
        (dir, path, conn)
    }

    fn is_read_only(err: &rusqlite::Error) -> bool {
        err.sqlite_error_code() == Some(ErrorCode::ReadOnly)
    }

    #[test]
    fn reader_connections_read_but_refuse_writes() {
        let (_dir, path, _writer) = seeded_db();
        let pool = ReaderPool::open(&path, 2).expect("open pool");
        let conn = pool.get().expect("checkout");

        let v: i64 = conn
            .query_row("SELECT v FROM t", [], |row| row.get(0))
            .expect("reads work");
        assert_eq!(v, 1);

        for write in [
            "INSERT INTO t (v) VALUES (2)",
            "UPDATE t SET v = 3",
            "DELETE FROM t",
            "CREATE TABLE other (v INTEGER)",
        ] {
            let err = conn.execute(write, []).expect_err(write);
            assert!(is_read_only(&err), "{write}: {err}");
        }
        let unchanged: i64 = conn
            .query_row("SELECT COUNT(*) FROM t WHERE v = 1", [], |row| row.get(0))
            .expect("count");
        assert_eq!(unchanged, 1);
    }

    #[test]
    fn reader_connections_can_still_snapshot_with_vacuum_into() {
        let (dir, path, _writer) = seeded_db();
        let pool = ReaderPool::open(&path, 1).expect("open pool");
        let target = dir.path().join("copy.db");
        pool.get()
            .expect("checkout")
            .execute(
                "VACUUM INTO ?1",
                [target.to_string_lossy().into_owned()],
            )
            .expect("vacuum into a new file");
        let copied: i64 = Connection::open(&target)
            .expect("open copy")
            .query_row("SELECT v FROM t", [], |row| row.get(0))
            .expect("copy has the row");
        assert_eq!(copied, 1);
    }
}
