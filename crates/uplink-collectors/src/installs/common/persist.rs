//! [`InstallsPersistence`]: storage seam for the installs pillar, implemented
//! over `uplink-store` by the agent integration step.

use async_trait::async_trait;
use uplink_proto::installs::{InstallEvent, PackageRecord, PackageSourceKind, ReliabilityEvent};
use uplink_proto::query::EventQuery;

use crate::error::PersistError;

#[async_trait]
pub trait InstallsPersistence: Send + Sync {
    async fn record_events(&self, events: Vec<InstallEvent>) -> Result<(), PersistError>;

    /// Newest first, limited to `query.effective_limit()`.
    async fn query_events(
        &self,
        query: EventQuery,
        source: Option<PackageSourceKind>,
    ) -> Result<Vec<InstallEvent>, PersistError>;

    /// Last persisted inventory for one source (empty on first run).
    async fn load_inventory(
        &self,
        source: &PackageSourceKind,
    ) -> Result<Vec<PackageRecord>, PersistError>;

    async fn save_inventory(
        &self,
        source: &PackageSourceKind,
        records: Vec<PackageRecord>,
    ) -> Result<(), PersistError>;

    async fn load_cursor(&self, source: &PackageSourceKind)
        -> Result<Option<String>, PersistError>;

    async fn save_cursor(
        &self,
        source: &PackageSourceKind,
        cursor: String,
    ) -> Result<(), PersistError>;

    /// Stores without reliability history ignore records.
    async fn record_reliability(&self, _events: Vec<ReliabilityEvent>) -> Result<(), PersistError> {
        Ok(())
    }

    /// Newest first, limited to `query.effective_limit()`.
    async fn query_reliability(
        &self,
        _query: EventQuery,
    ) -> Result<Vec<ReliabilityEvent>, PersistError> {
        Err(PersistError("reliability history is not recorded".into()))
    }
}
