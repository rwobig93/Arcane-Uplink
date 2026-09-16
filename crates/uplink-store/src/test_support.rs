//! Test-only helpers shared by every module's `#[cfg(test)]` block.

use std::path::Path;

use crate::config::StoreConfig;
use crate::Store;

/// Opens a [`Store`] backed by a fresh temp-directory database. The temp
/// directory is intentionally leaked (`std::mem::forget`) rather than
/// dropped at the end of the test - test processes are short-lived and the
/// OS reclaims its temp directory eventually, which is a fine trade for not
/// needing every test to thread a `TempDir` guard through async helpers.
pub(crate) async fn open_test_store() -> Store {
    let dir = tempfile::tempdir().expect("create tempdir");
    let db_path = dir.path().join("store.db");
    let store = open_test_store_at(&db_path).await;
    std::mem::forget(dir);
    store
}

/// Same as [`open_test_store`], but at a caller-chosen path (for tests that
/// need to inspect the file on disk, e.g. size-cap trimming).
///
/// Uses a much shorter writer flush interval than the production default
/// (1s - see [`crate::writer::BatchConfig`]) so tests that issue a handful
/// of sequential, individually-awaited writes (below the batch size
/// threshold) aren't each throttled to the production interval; this only
/// changes *how soon* a sub-threshold batch flushes, not any of the
/// batching/retention/rollup logic under test.
pub(crate) async fn open_test_store_at(db_path: &Path) -> Store {
    let mut config = StoreConfig::at_path(db_path);
    config.writer_batch.flush_interval = std::time::Duration::from_millis(10);
    Store::open(config).await.expect("open test store")
}
