//! Collector persistence adapters over `uplink-store`, one file per pillar;
//! proto enum labels are mapped in [`labels`].

pub mod device_baseline;
pub mod flows;
pub mod installs;
pub(crate) mod labels;
pub mod metrics;
pub mod probes;

use std::future::Future;

use tokio::task::JoinSet;
use uplink_collectors::error::PersistError;
use uplink_core::time::Timestamp;
use uplink_proto::query::{EventQuery, SeriesPoint, TimeRange as ProtoRange, UnixMs};
use uplink_store::{Point, RowQuery, StoreError, TimeRange};

pub use device_baseline::StoreBaselineStore;
pub use flows::StoreFlowPersistence;
pub use installs::StoreInstallsPersistence;
pub use metrics::StoreMetricSink;
pub use probes::StoreProbePersistence;

/// Store-side conversions shared by the adapters.
pub(crate) struct StoreBridge;

impl StoreBridge {
    pub(crate) fn error(err: StoreError) -> PersistError {
        PersistError(err.to_string())
    }

    pub(crate) fn timestamp(ms: UnixMs) -> Result<Timestamp, PersistError> {
        Timestamp::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
            .map_err(|err| PersistError(format!("timestamp {ms} out of range: {err}")))
    }

    pub(crate) fn now_unix_ms() -> UnixMs {
        (uplink_core::time::now().unix_timestamp_nanos() / 1_000_000) as UnixMs
    }

    /// Clamps unrepresentable bounds.
    pub(crate) fn range(range: ProtoRange) -> TimeRange {
        TimeRange::from_unix_ms(range.start_unix_ms, range.end_unix_ms)
    }

    pub(crate) fn rows(query: EventQuery) -> RowQuery {
        RowQuery::new(Self::range(query.range), query.effective_limit())
    }

    pub(crate) fn points(points: Vec<Point>) -> Vec<SeriesPoint> {
        points
            .into_iter()
            .map(|point| SeriesPoint {
                ts_unix_ms: point.ts_unix_ms,
                value: point.value,
            })
            .collect()
    }
}

/// Store writes spawned together so they commit in one writer batch instead
/// of each waiting for its own flush interval.
pub(crate) struct ConcurrentWrites<T> {
    set: JoinSet<Result<T, StoreError>>,
}

impl<T> Default for ConcurrentWrites<T> {
    fn default() -> Self {
        Self {
            set: JoinSet::new(),
        }
    }
}

impl<T: Send + 'static> ConcurrentWrites<T> {
    pub(crate) fn spawn(
        &mut self,
        write: impl Future<Output = Result<T, StoreError>> + Send + 'static,
    ) {
        self.set.spawn(write);
    }

    /// Waits for every write and returns the first failure, if any.
    pub(crate) async fn finish(mut self) -> Result<Vec<T>, PersistError> {
        let mut values = Vec::with_capacity(self.set.len());
        let mut first_error = None;
        while let Some(joined) = self.set.join_next().await {
            match joined {
                Ok(Ok(value)) => values.push(value),
                Ok(Err(err)) => {
                    first_error.get_or_insert_with(|| StoreBridge::error(err));
                }
                Err(err) => {
                    first_error.get_or_insert_with(|| {
                        PersistError(format!("store write task failed: {err}"))
                    });
                }
            }
        }
        first_error.map_or(Ok(values), Err)
    }
}
