//! [`FlowPersistence`]: storage seam for the network pillar, implemented over
//! `uplink-store` (`network_flows_1m`, `app_identity`) by the agent
//! integration step.

use async_trait::async_trait;
use uplink_core::identity::AppIdentity;
use uplink_proto::network::{
    AppRef, FlowRollup, FlowTable, FlowTableQuery, MapActivity, MapActivityQuery, MapSnapshot, MapSnapshotQuery,
    TrafficHistory,
};
use uplink_proto::query::{EventQuery, HistoryQuery};

use crate::error::PersistError;

#[async_trait]
pub trait FlowPersistence: Send + Sync {
    /// Inserts or refreshes (`last_seen`) an attributed app identity.
    async fn upsert_identity(&self, identity: AppIdentity) -> Result<(), PersistError>;

    /// Accumulates completed 1-minute buckets.
    async fn record_rollups(&self, rows: Vec<FlowRollup>) -> Result<(), PersistError>;

    async fn query_flows(
        &self,
        query: EventQuery,
        app_identity_id: Option<String>,
    ) -> Result<Vec<FlowRollup>, PersistError>;

    async fn traffic_history(
        &self,
        app_identity_id: Option<String>,
        query: HistoryQuery,
    ) -> Result<TrafficHistory, PersistError>;

    /// Apps with recorded flows in the query range, ordered by display name.
    async fn list_apps(&self, query: EventQuery) -> Result<Vec<AppRef>, PersistError>;

    /// The busiest endpoints in the query's window, from stored rollups.
    async fn map_snapshot(&self, query: MapSnapshotQuery) -> Result<MapSnapshot, PersistError>;

    /// Traffic and endpoint count per time bucket over the query's range.
    async fn map_activity(&self, query: MapActivityQuery) -> Result<MapActivity, PersistError>;

    /// The busiest endpoints over the query's range, optionally for one app.
    async fn flow_table(&self, query: FlowTableQuery) -> Result<FlowTable, PersistError>;

    /// Every app identity id with recorded traffic, used to preload
    /// `FirstSeenTracker` so restarts do not re-announce known apps.
    async fn known_app_ids(&self) -> Result<Vec<String>, PersistError>;
}
