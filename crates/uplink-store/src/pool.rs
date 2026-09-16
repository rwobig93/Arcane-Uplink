//! Read-only reader pool. WAL mode allows any number of concurrent readers
//! alongside the single writer connection owned by [`crate::writer::StoreWriter`],
//! so repositories borrow a connection from here for every query and never
//! construct one themselves (connection construction is crate-private,
//! see `schema.rs` / this module).

use std::path::Path;

use r2d2::PooledConnection;
use r2d2_sqlite::SqliteConnectionManager;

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
        let manager = SqliteConnectionManager::file(db_path).with_init(|conn| {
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
