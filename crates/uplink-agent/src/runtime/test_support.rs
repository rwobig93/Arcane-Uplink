//! Test-only helpers for runtime unit tests.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tempfile::TempDir;
use uplink_store::{Store, StoreConfig};

pub(crate) struct TempStore {
    pub store: Arc<Store>,
    dir: TempDir,
}

impl TempStore {
    /// Fresh database with a short writer flush interval.
    pub async fn open() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut config = StoreConfig::at_path(dir.path().join("store.db"));
        config.writer_batch.flush_interval = Duration::from_millis(10);
        let store = Store::open(config).await.expect("open store");
        Self {
            store: Arc::new(store),
            dir,
        }
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Raw sample values for one series name, oldest first.
    pub fn sample_values(&self, series_name: &str) -> Vec<f64> {
        let conn = rusqlite::Connection::open(&self.store.config().db_path).expect("open reader");
        let mut statement = conn
            .prepare(
                "SELECT s.value FROM samples_raw s JOIN series_metadata m ON m.id = s.series_id
                 WHERE m.series_name = ?1 ORDER BY s.ts_unix_ms",
            )
            .expect("prepare");
        let values = statement
            .query_map([series_name], |row| row.get(0))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows");
        values
    }
}
