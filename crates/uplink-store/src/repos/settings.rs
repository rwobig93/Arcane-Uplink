//! `settings` repository: opaque per-key values (agent-protected config)
//! with change timestamps. Callers choose the encoding; [`SettingsRepo::set_json`]
//! and [`SettingsRepo::get_json`] are typed JSON helpers over the same rows.

use rusqlite::{params, OptionalExtension, Transaction};
use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::error::StoreError;
use crate::pool::ReaderPool;
use crate::writer::StoreWriter;

/// One stored setting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingRow {
    pub key: String,
    pub value: Vec<u8>,
    pub updated_at_unix_ms: i64,
}

#[derive(Clone)]
pub struct SettingsRepo {
    pub(crate) writer: StoreWriter,
    pub(crate) pool: ReaderPool,
}

impl SettingsRepo {
    /// Inserts or replaces the value for `key`, recording when it changed.
    pub async fn set(
        &self,
        key: impl Into<String>,
        value: Vec<u8>,
        updated_at_unix_ms: i64,
    ) -> Result<(), StoreError> {
        let key = key.into();
        self.writer
            .submit(move |tx| Self::set_in(tx, &key, &value, updated_at_unix_ms))
            .await
    }

    /// [`Self::set`] inside a caller's transaction, so a setting can commit
    /// together with the change it records.
    pub(crate) fn set_in(
        tx: &Transaction<'_>,
        key: &str,
        value: &[u8],
        updated_at_unix_ms: i64,
    ) -> rusqlite::Result<()> {
        tx.execute(
            "INSERT INTO settings (key, value, updated_at_unix_ms) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at_unix_ms = excluded.updated_at_unix_ms",
            params![key, value, updated_at_unix_ms],
        )?;
        Ok(())
    }

    /// Returns the setting stored under `key`, if any.
    pub fn get(&self, key: &str) -> Result<Option<SettingRow>, StoreError> {
        let conn = self.pool.get()?;
        conn.query_row(
            "SELECT key, value, updated_at_unix_ms FROM settings WHERE key = ?1",
            params![key],
            Self::from_row,
        )
        .optional()
        .map_err(StoreError::from)
    }

    /// Returns every stored setting ordered by key.
    pub fn list(&self) -> Result<Vec<SettingRow>, StoreError> {
        let conn = self.pool.get()?;
        let mut stmt =
            conn.prepare("SELECT key, value, updated_at_unix_ms FROM settings ORDER BY key")?;
        let rows = stmt
            .query_map([], Self::from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Serialises `value` as JSON and stores it under `key`.
    pub async fn set_json<T: Serialize>(
        &self,
        key: impl Into<String>,
        value: &T,
        updated_at_unix_ms: i64,
    ) -> Result<(), StoreError> {
        let bytes = serde_json::to_vec(value)?;
        self.set(key, bytes, updated_at_unix_ms).await
    }

    /// Decodes the JSON value stored under `key`, if any.
    pub fn get_json<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>, StoreError> {
        self.get(key)?
            .map(|row| serde_json::from_slice(&row.value).map_err(StoreError::from))
            .transpose()
    }

    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SettingRow> {
        Ok(SettingRow {
            key: row.get(0)?,
            value: row.get(1)?,
            updated_at_unix_ms: row.get(2)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::open_test_store;

    #[tokio::test]
    async fn set_get_list_round_trip_and_track_changes() {
        let store = open_test_store().await;
        let repo = store.settings();
        assert_eq!(repo.get("network.settings").expect("get"), None);

        repo.set("network.settings", vec![0x81, 0x00, 0xff], 1_000)
            .await
            .expect("set");
        repo.set("alerts.rules", Vec::new(), 2_000)
            .await
            .expect("set empty");
        repo.set("network.settings", vec![1, 2, 3], 3_000)
            .await
            .expect("overwrite");

        let expected = vec![
            SettingRow {
                key: "alerts.rules".into(),
                value: Vec::new(),
                updated_at_unix_ms: 2_000,
            },
            SettingRow {
                key: "network.settings".into(),
                value: vec![1, 2, 3],
                updated_at_unix_ms: 3_000,
            },
        ];
        assert_eq!(repo.list().expect("list"), expected);
        assert_eq!(
            repo.get("network.settings").expect("get"),
            Some(expected[1].clone())
        );
    }

    #[tokio::test]
    async fn typed_json_helpers_round_trip() {
        let store = open_test_store().await;
        let repo = store.settings();
        let value = serde_json::json!({ "interval_ms": 1000, "hosts": ["a", "b"], "note": null });
        repo.set_json("reachability.targets", &value, 5)
            .await
            .expect("set json");
        let back: Option<serde_json::Value> =
            repo.get_json("reachability.targets").expect("get json");
        assert_eq!(back, Some(value));
        let missing: Option<serde_json::Value> = repo.get_json("missing").expect("get missing");
        assert_eq!(missing, None);
    }
}
