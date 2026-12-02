//! [`StoreSettingsStore`]: `uplink_collectors::service::SettingsStore` over the
//! store `settings` table, with a one-time import of the MessagePack files
//! earlier agents kept beside the database.

use std::path::Path;

use async_trait::async_trait;
use uplink_collectors::error::PersistError;
use uplink_collectors::service::SettingsStore;
use uplink_store::repos::settings::SettingsRepo;

use super::persistence::StoreBridge;

const LEGACY_EXTENSION: &str = "msgpack";

pub struct StoreSettingsStore {
    repo: SettingsRepo,
}

impl StoreSettingsStore {
    pub fn new(repo: SettingsRepo) -> Self {
        Self { repo }
    }

    /// Imports every `<key>.msgpack` file in `dir` whose key is not stored yet
    /// and returns how many were imported. Files are left in place.
    pub async fn import_files(&self, dir: &Path) -> Result<usize, PersistError> {
        let io_error = |err: std::io::Error| PersistError(format!("{}: {err}", dir.display()));
        let mut entries = match tokio::fs::read_dir(dir).await {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(err) => return Err(io_error(err)),
        };
        let mut imported = 0;
        while let Some(entry) = entries.next_entry().await.map_err(io_error)? {
            let path = entry.path();
            let key = match path.file_stem().and_then(|stem| stem.to_str()) {
                Some(key) if path.extension().is_some_and(|ext| ext == LEGACY_EXTENSION) => key,
                _ => continue,
            };
            if self.load(key).await?.is_some() {
                continue;
            }
            let value = tokio::fs::read(&path).await.map_err(io_error)?;
            self.save(key, value).await?;
            imported += 1;
        }
        Ok(imported)
    }
}

#[async_trait]
impl SettingsStore for StoreSettingsStore {
    async fn load(&self, key: &str) -> Result<Option<Vec<u8>>, PersistError> {
        let row = self.repo.get(key).map_err(StoreBridge::error)?;
        Ok(row.map(|row| row.value))
    }

    async fn save(&self, key: &str, value: Vec<u8>) -> Result<(), PersistError> {
        self.repo
            .set(key, value, uplink_core::time::now_unix_ms())
            .await
            .map_err(StoreBridge::error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_support::TempStore;

    #[tokio::test]
    async fn round_trips_and_overwrites_values() {
        let temp = TempStore::open().await;
        let store = StoreSettingsStore::new(temp.store.settings());
        assert_eq!(store.load("resources.settings").await.unwrap(), None);
        store.save("resources.settings", vec![1, 2]).await.unwrap();
        store.save("resources.settings", vec![3]).await.unwrap();
        assert_eq!(
            store.load("resources.settings").await.unwrap(),
            Some(vec![3])
        );
    }

    #[tokio::test]
    async fn imports_legacy_files_once_without_overwriting_or_deleting() {
        let temp = TempStore::open().await;
        let dir = temp.path("settings");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("alerts.rules.msgpack"), [1, 2, 3]).unwrap();
        std::fs::write(dir.join("agent.maintenance.msgpack"), [9]).unwrap();
        std::fs::write(dir.join("agent.maintenance.msgpack.tmp"), [8]).unwrap();
        let store = StoreSettingsStore::new(temp.store.settings());
        store.save("agent.maintenance", vec![4]).await.unwrap();

        assert_eq!(store.import_files(&dir).await.unwrap(), 1);
        assert_eq!(
            store.load("alerts.rules").await.unwrap(),
            Some(vec![1, 2, 3])
        );
        assert_eq!(
            store.load("agent.maintenance").await.unwrap(),
            Some(vec![4]),
            "stored values win over legacy files"
        );
        assert_eq!(store.load("agent.maintenance.msgpack").await.unwrap(), None);

        store.save("alerts.rules", vec![5]).await.unwrap();
        assert_eq!(store.import_files(&dir).await.unwrap(), 0);
        assert_eq!(store.load("alerts.rules").await.unwrap(), Some(vec![5]));
        assert!(dir.join("alerts.rules.msgpack").exists(), "files are kept");
    }

    /// Item 20-1: `link_speed_overrides` survives the real store, including
    /// an override for an interface that is not currently present.
    #[tokio::test]
    async fn resource_link_speed_overrides_round_trip_through_the_store() {
        use std::collections::BTreeMap;
        use uplink_collectors::service::settings_key;
        use uplink_proto::resources::{ResourceSettings, PILLAR};

        let temp = TempStore::open().await;
        let store: std::sync::Arc<dyn SettingsStore> =
            std::sync::Arc::new(StoreSettingsStore::new(temp.store.settings()));
        let key = settings_key(PILLAR, "settings");
        let settings = ResourceSettings {
            link_speed_overrides: BTreeMap::from([
                ("Ethernet".to_string(), 2_500_000_000),
                ("Absent Adapter".to_string(), 866_000_000),
            ]),
            ..ResourceSettings::default()
        };

        store.save_typed(&key, &settings).await.unwrap();
        let loaded: ResourceSettings = store.load_or_default(&key).await.unwrap();

        assert_eq!(loaded, settings);
        assert_eq!(
            loaded.link_speed_override("Absent Adapter"),
            Some(866_000_000)
        );
    }

    #[tokio::test]
    async fn a_missing_settings_directory_imports_nothing() {
        let temp = TempStore::open().await;
        let store = StoreSettingsStore::new(temp.store.settings());
        assert_eq!(store.import_files(&temp.path("absent")).await.unwrap(), 0);
    }
}
