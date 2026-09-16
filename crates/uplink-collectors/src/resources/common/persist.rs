//! [`MetricSink`]: storage seam for the resources pillar, implemented over
//! `uplink_store::repos::metrics::MetricsRepo` by the agent integration step.

use async_trait::async_trait;
use uplink_proto::query::{HistoryQuery, SeriesPoint};
use uplink_proto::resources::{SeriesDescriptor, SeriesKey};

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
}
