//! In-memory [`FlowPersistence`] for pump tests: logs commits in order and
//! can hold every write at a gate or fail every write.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use tokio::sync::Semaphore;
use uplink_core::identity::AppIdentity;
use uplink_proto::network::{
    AppRef, FlowRollup, FlowTable, FlowTableQuery, MapActivity, MapActivityQuery, MapSnapshot,
    MapSnapshotQuery, TrafficHistory,
};
use uplink_proto::query::{EventQuery, HistoryQuery};

use super::persist::FlowPersistence;
use crate::error::PersistError;

#[derive(Default)]
pub struct TestStore {
    /// Every write waits for a permit (returned afterwards), so one permit
    /// opens the gate for good.
    pub gate: Option<Arc<Semaphore>>,
    pub fail: bool,
    /// Store calls that started, including ones still waiting at the gate.
    pub entered: AtomicUsize,
    /// `id:<id>` per identity and `rows:<app ids>` per rollup batch.
    pub log: Mutex<Vec<String>>,
    pub rows: Mutex<Vec<FlowRollup>>,
}

impl TestStore {
    pub fn gated(gate: Arc<Semaphore>) -> Self {
        Self {
            gate: Some(gate),
            ..Self::default()
        }
    }

    pub fn failing() -> Self {
        Self {
            fail: true,
            ..Self::default()
        }
    }

    async fn pass(&self) -> Result<(), PersistError> {
        self.entered.fetch_add(1, Ordering::SeqCst);
        if let Some(gate) = &self.gate {
            drop(gate.acquire().await.expect("gate never closes"));
        }
        if self.fail {
            return Err(PersistError("disk full".into()));
        }
        Ok(())
    }

    pub fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    pub fn rows(&self) -> Vec<FlowRollup> {
        self.rows.lock().unwrap().clone()
    }
}

#[async_trait]
impl FlowPersistence for TestStore {
    async fn upsert_identity(&self, identity: AppIdentity) -> Result<(), PersistError> {
        self.pass().await?;
        self.log.lock().unwrap().push(format!("id:{}", identity.id));
        Ok(())
    }

    async fn record_rollups(&self, rows: Vec<FlowRollup>) -> Result<(), PersistError> {
        self.pass().await?;
        let ids: Vec<&str> = rows
            .iter()
            .map(|row| row.app_identity_id.as_str())
            .collect();
        self.log
            .lock()
            .unwrap()
            .push(format!("rows:{}", ids.join(",")));
        self.rows.lock().unwrap().extend(rows);
        Ok(())
    }

    async fn query_flows(
        &self,
        _: EventQuery,
        _: Option<String>,
    ) -> Result<Vec<FlowRollup>, PersistError> {
        Ok(Vec::new())
    }

    async fn traffic_history(
        &self,
        _: Option<String>,
        _: HistoryQuery,
    ) -> Result<TrafficHistory, PersistError> {
        Err(PersistError("unused".into()))
    }

    async fn list_apps(&self, _: EventQuery) -> Result<Vec<AppRef>, PersistError> {
        Ok(Vec::new())
    }

    async fn map_snapshot(&self, _: MapSnapshotQuery) -> Result<MapSnapshot, PersistError> {
        Err(PersistError("unused".into()))
    }

    async fn map_activity(&self, _: MapActivityQuery) -> Result<MapActivity, PersistError> {
        Err(PersistError("unused".into()))
    }

    async fn flow_table(&self, _: FlowTableQuery) -> Result<FlowTable, PersistError> {
        Err(PersistError("unused".into()))
    }

    async fn known_app_ids(&self) -> Result<Vec<String>, PersistError> {
        Ok(Vec::new())
    }
}
