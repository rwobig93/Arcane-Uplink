//! [`ProbePersistence`]: storage seam for the reachability pillar,
//! implemented over `uplink_store::repos::probes::ProbesRepo` (plus the additive
//! `probe_runs`/`hops` migration) by the agent integration step.
//! Target configuration is stored through `service::SettingsStore`.

use std::net::IpAddr;

use async_trait::async_trait;

use uplink_proto::query::{EventQuery, HistoryQuery, SeriesPoint, UnixMs};
use uplink_proto::reachability::{
    HopBlameRecord, IncidentAnalysis, ProbeRun, ReachabilityEvent, ReachabilityEventKind,
    ReachabilityEventRecord,
};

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

    /// Records the explanation of an incident the engine just emitted, keyed by the
    /// incident's kind, target and timestamp; stores without incident history ignore it.
    async fn record_analysis(
        &self,
        _event: &ReachabilityEvent,
        _analysis: &IncidentAnalysis,
    ) -> Result<(), PersistError> {
        Ok(())
    }

    /// The explanation recorded for one incident; `None` when it was recorded without one.
    async fn query_analysis(
        &self,
        _target_id: &str,
        _kind: ReachabilityEventKind,
        _ts_unix_ms: UnixMs,
    ) -> Result<Option<IncidentAnalysis>, PersistError> {
        Ok(None)
    }

    /// Past incidents that blamed one hop, newest first: the hop at `address`, or else the
    /// hop at `ttl` on `target_id`. `target_name` of each record is the target id; callers
    /// substitute the configured name.
    async fn query_blame_history(
        &self,
        _address: Option<IpAddr>,
        _target_id: Option<&str>,
        _ttl: Option<u8>,
        _query: EventQuery,
    ) -> Result<Vec<HopBlameRecord>, PersistError> {
        Err(PersistError(
            "reachability blame history is not recorded".into(),
        ))
    }
}
