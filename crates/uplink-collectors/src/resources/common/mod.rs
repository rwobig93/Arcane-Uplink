//! Cross-platform resources contracts (`resources::windows`,
//! `resources::linux`, `resources::service`).
//!
//! - [`sampler::ResourceSampler`] - per-OS snapshot producer.
//! - [`sampler::MetricSample`] / [`sampler::metric_samples`] - snapshot
//!   flattening into store series.
//! - [`rate::CounterRates`] - cumulative counter -> per-second rate.
//! - [`persist::MetricSink`] - series storage and history queries.
//! - [`net_link::LinkRefresher`] - slow-cadence link speed / primary
//!   interface cache over a per-OS [`net_link::LinkTableSource`].
//! - [`process_usage::ProcessUsageAggregator`] - per-process cumulative
//!   counters -> top-N per-app usage rows.
//! - [`virt::VirtualMachine`] - hypervisor detection from the SMBIOS system
//!   identity.
//!
//! Wire types are defined once in `uplink_proto::resources` and re-exported.

pub mod net_link;
pub mod persist;
pub mod process_usage;
pub mod rate;
pub mod sampler;
pub mod virt;

pub use net_link::{DefaultRoute, LinkRefresher, LinkTable, LinkTableSource};
pub use persist::MetricSink;
pub use process_usage::{
    AppKey, AppKind, GpuAverage, GpuTotals, GpuWindow, ProcessGpu, ProcessUsageAggregator,
    ProcessUsageRow, ProcessUsageTick, UsageMetric, UsageTickRows,
};
pub use rate::CounterRates;
pub use sampler::{metric_samples, MetricSample, ResourceSampler};
pub use uplink_proto::resources::{
    CpuStats, DiskStats, EffectiveLinkSpeed, GpuStats, InterfaceStats, LinkSpeedSource,
    LoadAverage, MemoryStats, PressureStats, ProcessIoScope, ProcessSort, ProcessStats,
    ResourceCapabilities, ResourceMetric, ResourceSettings, ResourceSnapshot, SeriesDescriptor,
    SeriesKey, SmartHealth, SystemStats, TemperatureReading,
};
