//! In-memory [`InstallsPersistence`] for tests of the installs backends.

use std::collections::HashMap;

use async_trait::async_trait;
use tokio::sync::Mutex;
use uplink_proto::installs::{InstallEvent, PackageRecord, PackageSourceKind};
use uplink_proto::query::EventQuery;

use super::persist::InstallsPersistence;
use crate::error::PersistError;

#[derive(Default)]
pub struct MemoryPersistence {
    pub events: Mutex<Vec<InstallEvent>>,
    pub inventories: Mutex<HashMap<String, Vec<PackageRecord>>>,
    pub cursors: Mutex<HashMap<String, String>>,
}

#[async_trait]
impl InstallsPersistence for MemoryPersistence {
    async fn record_events(&self, events: Vec<InstallEvent>) -> Result<(), PersistError> {
        self.events.lock().await.extend(events);
        Ok(())
    }

    async fn query_events(
        &self,
        _query: EventQuery,
        _source: Option<PackageSourceKind>,
    ) -> Result<Vec<InstallEvent>, PersistError> {
        Ok(self.events.lock().await.clone())
    }

    async fn load_inventory(
        &self,
        source: &PackageSourceKind,
    ) -> Result<Vec<PackageRecord>, PersistError> {
        Ok(self
            .inventories
            .lock()
            .await
            .get(source.label())
            .cloned()
            .unwrap_or_default())
    }

    async fn save_inventory(
        &self,
        source: &PackageSourceKind,
        records: Vec<PackageRecord>,
    ) -> Result<(), PersistError> {
        self.inventories
            .lock()
            .await
            .insert(source.label().to_string(), records);
        Ok(())
    }

    async fn load_cursor(
        &self,
        source: &PackageSourceKind,
    ) -> Result<Option<String>, PersistError> {
        Ok(self.cursors.lock().await.get(source.label()).cloned())
    }

    async fn save_cursor(
        &self,
        source: &PackageSourceKind,
        cursor: String,
    ) -> Result<(), PersistError> {
        self.cursors
            .lock()
            .await
            .insert(source.label().to_string(), cursor);
        Ok(())
    }
}
