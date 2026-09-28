//! Cross-platform resources contracts for item 2-1 (`resources::windows`,
//! `resources::linux`, `resources::service`).
//!
//! - [`sampler::ResourceSampler`] - per-OS snapshot producer.
//! - [`sampler::MetricSample`] / [`sampler::metric_samples`] - snapshot
//!   flattening into store series.
//! - [`rate::CounterRates`] - cumulative counter -> per-second rate.
//! - [`persist::MetricSink`] - series storage and history queries.
//! - [`net_link::LinkRefresher`] - slow-cadence link speed / primary
//!   interface cache over a per-OS [`net_link::LinkTableSource`] (20-1).
//!
//! Wire types are defined once in `uplink_proto::resources` and re-exported.

pub mod net_link;
pub mod persist;
pub mod rate;
pub mod sampler;

pub use net_link::{DefaultRoute, LinkRefresher, LinkTable, LinkTableSource};
pub use persist::MetricSink;
pub use rate::CounterRates;
pub use sampler::{metric_samples, MetricSample, ResourceSampler};
pub use uplink_proto::resources::{
    CpuStats, DiskStats, EffectiveLinkSpeed, GpuStats, InterfaceStats, LinkSpeedSource,
    LoadAverage, MemoryStats, PressureStats, ProcessSort, ProcessStats, ResourceCapabilities,
    ResourceMetric, ResourceSettings, ResourceSnapshot, SeriesDescriptor, SeriesKey, SmartHealth,
    SystemStats, TemperatureReading,
};
