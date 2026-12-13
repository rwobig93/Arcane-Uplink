//! [`MetricSink`]: storage seam for the resources pillar, implemented over
//! `uplink_store::repos::metrics::MetricsRepo` by the agent integration step.

use async_trait::async_trait;
use uplink_proto::query::{HistoryQuery, SeriesPoint};
use uplink_proto::resources::{ProcessHistory, ProcessHistoryQuery, SeriesDescriptor, SeriesKey};

use super::process_usage::UsageTickRows;
use super::sampler::MetricSample;
use crate::error::PersistError;

#[async_trait]
pub trait MetricSink: Send + Sync {
    async fn record(&self, samples: Vec<MetricSample>) -> Result<(), PersistError>;

    async fn list_series(&self) -> Result<Vec<SeriesDescriptor>, PersistError>;

    /// LTTB-downsampled to `query.effective_max_points()`.
    async fn history(
        &self,
        key: &SeriesKey,
        query: HistoryQuery,
    ) -> Result<Vec<SeriesPoint>, PersistError>;

    /// Stores one per-app usage tick. A sink without per-app storage keeps
    /// this default, which reports it as unsupported.
    async fn record_process_usage(&self, _rows: UsageTickRows) -> Result<(), PersistError> {
        Err(PersistError(
            "per-app usage storage is not supported".into(),
        ))
    }

    /// Bucketed top apps of one metric. `io_scope` and `recording` are left
    /// for the runtime to fill in.
    async fn process_history(
        &self,
        _query: ProcessHistoryQuery,
    ) -> Result<ProcessHistory, PersistError> {
        Err(PersistError(
            "per-app usage storage is not supported".into(),
        ))
    }
}
