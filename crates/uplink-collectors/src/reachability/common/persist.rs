//! [`ProbePersistence`]: storage seam for the reachability pillar,
//! implemented over `uplink_store::repos::probes::ProbesRepo` (plus 2-6's
//! additive `probe_runs`/`hops` migration) by the agent integration step.
//! Target configuration is stored through `service::SettingsStore`.

use async_trait::async_trait;
use uplink_proto::query::{EventQuery, HistoryQuery, SeriesPoint};
use uplink_proto::reachability::{ProbeRun, ReachabilityEvent, ReachabilityEventRecord};

use crate::error::PersistError;

#[async_trait]
pub trait ProbePersistence: Send + Sync {
    async fn record_run(&self, run: &ProbeRun) -> Result<(), PersistError>;

    /// Newest first.
    async fn query_runs(
        &self,
        target_id: &str,
        query: EventQuery,
    ) -> Result<Vec<ProbeRun>, PersistError>;

    /// Destination average RTT (ms), downsampled.
    async fn latency_history(
        &self,
        target_id: &str,
        query: HistoryQuery,
    ) -> Result<Vec<SeriesPoint>, PersistError>;

    /// Records one emitted event, with the name of its target for the stored
    /// incident summary; stores without event history ignore it.
    async fn record_event(
        &self,
        _event: &ReachabilityEvent,
        _target_name: &str,
    ) -> Result<(), PersistError> {
        Ok(())
    }

    /// Newest first, with incident summary text.
    async fn query_events(
        &self,
        _target_id: Option<&str>,
        _query: EventQuery,
    ) -> Result<Vec<ReachabilityEventRecord>, PersistError> {
        Err(PersistError(
            "reachability event history is not recorded".into(),
        ))
    }
}
