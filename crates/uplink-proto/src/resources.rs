//! `resources` pillar: CPU, memory, disk, network interface, GPU, process and
//! system snapshots, metric history and sampler settings (item 2-1).
//!
//! Capability flags ([`ResourceCapabilities`]) tell the UI which metric
//! groups are unavailable in the current privilege mode/hardware so it can
//! show a degraded banner instead of empty charts.

use serde::{Deserialize, Serialize};
#[cfg(feature = "ts-export")]
use ts_rs::TS;
use uplink_core::tier::PermissionTier;

use crate::pillar::{PillarCommand, PillarTopic};
use crate::query::{HistoryQuery, SeriesPoint, UnixMs};

pub const PILLAR: &str = "resources";

/// Smallest accepted snapshot push / sampling interval; lower values are
/// clamped.
pub const MIN_SAMPLE_INTERVAL_MS: u32 = 250;

/// Upper bound on processes returned by [`ReadCommand::Processes`].
pub const MAX_PROCESS_LIMIT: u32 = 1_000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "resources/"))]
pub enum Command {
    Read(ReadCommand),
    Configure(ConfigureCommand),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "resources/"))]
pub enum ReadCommand {
    /// Latest [`ResourceSnapshot`].
    Snapshot,
    /// Every series the agent has recorded, for chart pickers.
    ListSeries,
    /// Downsampled history of one series.
    History {
        series: SeriesKey,
        query: HistoryQuery,
    },
    /// On-demand process table (full refresh of only the requested rows).
    Processes {
        sort: ProcessSort,
        limit: u32,
    },
    Settings,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "resources/"))]
pub enum ConfigureCommand {
    SetSettings(ResourceSettings),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "resources/"))]
pub enum Response {
    Snapshot(Box<ResourceSnapshot>),
    Series(Vec<SeriesDescriptor>),
    History(SeriesHistory),
    Processes(Vec<ProcessStats>),
    Settings(ResourceSettings),
    Ack,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "resources/"))]
pub enum Topic {
    /// Periodic snapshot pushes (first push is immediate).
    Snapshot {
        interval_ms: u32,
        /// Whether pushed snapshots should include `top_processes`. Enumerating
        /// processes is the most expensive part of a sample, so a subscriber
        /// that only reads other fields (e.g. the widget feed, item 7-3) can
        /// opt out; the runtime skips the process table while every active
        /// subscription has this `false`. `#[serde(default)]` keeps legacy
        /// subscribers (no field on the wire) getting the process table they
        /// always got.
        #[serde(default = "default_include_processes")]
        include_processes: bool,
    },
}

const fn default_include_processes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "resources/"))]
pub enum Event {
    Snapshot(Box<ResourceSnapshot>),
}

/// Stable metric identifiers. [`SeriesKey::series_name`] maps these to the
/// `series_metadata.series_name` strings used by `uplink-store`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "resources/"))]
pub enum ResourceMetric {
    CpuTotalPct,
    CpuCorePct,
    CpuFrequencyMhz,
    MemoryUsedBytes,
    SwapUsedBytes,
    DiskUsedBytes,
    DiskReadBps,
    DiskWriteBps,
    NetRxBps,
    NetTxBps,
    GpuUtilPct,
    GpuMemoryUsedBytes,
    LoadAverage1m,
    PressureCpuSomeAvg10,
    PressureMemorySomeAvg10,
    PressureIoSomeAvg10,
    TemperatureCelsius,
    /// Per-disk I/O utilisation percent (`DiskStats::busy_pct`). Appended
    /// last: this enum is append-only, and
    /// `uplink-agent`'s `runtime::persistence::labels::StoreLabel for
    /// ResourceMetric` keeps a hand-maintained `ALL` array that must list
    /// every variant or history reads of this series fail at query time.
    DiskBusyPct,
}

impl ResourceMetric {
    pub const fn name(self) -> &'static str {
        match self {
            ResourceMetric::CpuTotalPct => "cpu.total_pct",
            ResourceMetric::CpuCorePct => "cpu.core_pct",
            ResourceMetric::CpuFrequencyMhz => "cpu.frequency_mhz",
            ResourceMetric::MemoryUsedBytes => "memory.used_bytes",
            ResourceMetric::SwapUsedBytes => "swap.used_bytes",
            ResourceMetric::DiskUsedBytes => "disk.used_bytes",
            ResourceMetric::DiskReadBps => "disk.read_bps",
            ResourceMetric::DiskWriteBps => "disk.write_bps",
            ResourceMetric::NetRxBps => "net.rx_bps",
            ResourceMetric::NetTxBps => "net.tx_bps",
            ResourceMetric::GpuUtilPct => "gpu.util_pct",
            ResourceMetric::GpuMemoryUsedBytes => "gpu.memory_used_bytes",
            ResourceMetric::LoadAverage1m => "system.load_1m",
            ResourceMetric::PressureCpuSomeAvg10 => "pressure.cpu_some_avg10",
            ResourceMetric::PressureMemorySomeAvg10 => "pressure.memory_some_avg10",
            ResourceMetric::PressureIoSomeAvg10 => "pressure.io_some_avg10",
            ResourceMetric::TemperatureCelsius => "sensor.temperature_c",
            ResourceMetric::DiskBusyPct => "disk.busy_pct",
        }
    }

    pub const fn unit(self) -> &'static str {
        match self {
            ResourceMetric::CpuTotalPct
            | ResourceMetric::CpuCorePct
            | ResourceMetric::GpuUtilPct
            | ResourceMetric::PressureCpuSomeAvg10
            | ResourceMetric::PressureMemorySomeAvg10
            | ResourceMetric::PressureIoSomeAvg10
            | ResourceMetric::DiskBusyPct => "percent",
            ResourceMetric::CpuFrequencyMhz => "MHz",
            ResourceMetric::MemoryUsedBytes
            | ResourceMetric::SwapUsedBytes
            | ResourceMetric::DiskUsedBytes
            | ResourceMetric::GpuMemoryUsedBytes => "bytes",
            ResourceMetric::DiskReadBps
            | ResourceMetric::DiskWriteBps
            | ResourceMetric::NetRxBps
            | ResourceMetric::NetTxBps => "bytes/s",
            ResourceMetric::LoadAverage1m => "load",
            ResourceMetric::TemperatureCelsius => "celsius",
        }
    }
}

/// One series: a metric plus an optional instance (core index, disk name,
/// interface name, GPU index, sensor label).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "resources/"))]
pub struct SeriesKey {
    pub metric: ResourceMetric,
    pub instance: Option<String>,
}

impl SeriesKey {
    pub fn new(metric: ResourceMetric, instance: Option<String>) -> Self {
        Self { metric, instance }
    }

    /// Store series name: `resources.<metric>` or
    /// `resources.<metric>[<instance>]`.
    pub fn series_name(&self) -> String {
        match &self.instance {
            Some(instance) => format!("{PILLAR}.{}[{instance}]", self.metric.name()),
            None => format!("{PILLAR}.{}", self.metric.name()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "resources/"))]
pub struct SeriesDescriptor {
    pub key: SeriesKey,
    pub unit: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "resources/"))]
pub struct SeriesHistory {
    pub key: SeriesKey,
    pub points: Vec<SeriesPoint>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "resources/"))]
pub enum ProcessSort {
    Cpu,
    Memory,
    DiskIo,
    Gpu,
}

/// Which metric groups the active sampler can produce. `false` means the
/// group is absent (hardware, OS or privilege) - never an error.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "resources/"))]
#[serde(default)]
pub struct ResourceCapabilities {
    pub cpu_frequency_available: bool,
    pub disk_io_available: bool,
    pub gpu_available: bool,
    pub per_process_gpu_available: bool,
    /// Linux PSI (`/proc/pressure/*`).
    pub pressure_available: bool,
    pub load_average_available: bool,
    pub temperatures_available: bool,
    /// Privileged-only SMART health.
    pub smart_available: bool,
    /// Why `temperatures_available` is `false` on Windows (e.g. "PawnIO is
    /// not installed"); `None` when temperatures are available or on
    /// platforms without a PawnIO-style dependency.
    pub cpu_temps_requires: Option<String>,
    /// Opt-in link for the user to act on `cpu_temps_requires`; never
    /// followed automatically by the agent.
    pub cpu_temps_action_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "resources/"))]
pub struct ResourceSnapshot {
    pub ts_unix_ms: UnixMs,
    pub cpu: CpuStats,
    pub memory: MemoryStats,
    pub disks: Vec<DiskStats>,
    pub interfaces: Vec<InterfaceStats>,
    pub gpus: Vec<GpuStats>,
    pub top_processes: Vec<ProcessStats>,
    pub system: SystemStats,
    pub pressure: Option<PressureStats>,
    pub temperatures: Vec<TemperatureReading>,
    pub capabilities: ResourceCapabilities,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "resources/"))]
pub struct CpuStats {
    pub total_pct: f64,
    pub per_core_pct: Vec<f64>,
    pub frequency_mhz: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "resources/"))]
pub struct MemoryStats {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub available_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_used_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "resources/"))]
pub struct DiskStats {
    pub name: String,
    pub mount_point: Option<String>,
    pub total_bytes: u64,
    pub used_bytes: u64,
    /// `None` until two samples exist or when IO counters are unavailable.
    pub read_bps: Option<f64>,
    pub write_bps: Option<f64>,
    pub smart: Option<SmartHealth>,
    /// Disk I/O utilisation over the last tick, 0-100 - the share of the
    /// interval the device spent servicing I/O, NOT how full it is.
    ///
    /// `None` until two samples exist, when the OS exposes no busy-time
    /// counter for this disk, or when that counter could not be correlated
    /// back to this entry. Never `0` standing in for unknown.
    ///
    /// Appended after `smart`; `#[serde(default)]` keeps payloads written by
    /// an agent that predates this field decodable (the wire format is
    /// `rmp_serde::to_vec_named`, so structs are field-name-keyed maps and a
    /// missing key is simply absent).
    #[serde(default)]
    #[cfg_attr(feature = "ts-export", ts(optional = nullable))]
    pub busy_pct: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "resources/"))]
pub enum SmartHealth {
    Passed,
    Failing,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "resources/"))]
pub struct InterfaceStats {
    pub name: String,
    pub rx_bps: Option<f64>,
    pub tx_bps: Option<f64>,
    pub rx_total_bytes: u64,
    pub tx_total_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "resources/"))]
pub struct GpuStats {
    pub index: u32,
    pub name: String,
    pub util_pct: Option<f64>,
    pub memory_used_bytes: Option<u64>,
    pub memory_total_bytes: Option<u64>,
    pub temperature_c: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "resources/"))]
pub struct ProcessStats {
    pub pid: u32,
    pub start_time_ticks: u64,
    pub name: String,
    pub exe_path: Option<String>,
    pub app_identity_id: Option<String>,
    pub cpu_pct: f64,
    pub memory_bytes: u64,
    pub disk_read_bps: Option<f64>,
    pub disk_write_bps: Option<f64>,
    pub gpu_pct: Option<f64>,
    /// `None` when the parent is unknown or has exited.
    #[serde(default)]
    pub ppid: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "resources/"))]
pub struct SystemStats {
    pub uptime_secs: u64,
    pub load_average: Option<LoadAverage>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "resources/"))]
pub struct LoadAverage {
    pub one: f64,
    pub five: f64,
    pub fifteen: f64,
}

/// Linux PSI `some avg10` values (percent).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "resources/"))]
pub struct PressureStats {
    pub cpu_some_avg10: f64,
    pub memory_some_avg10: f64,
    pub io_some_avg10: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "resources/"))]
pub struct TemperatureReading {
    pub label: String,
    pub celsius: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "resources/"))]
#[serde(default)]
pub struct ResourceSettings {
    pub sample_interval_ms: u32,
    pub process_interval_ms: u32,
    pub top_n_processes: u32,
    pub gpu_enabled: bool,
    /// Privileged-only; ignored in degraded mode.
    pub smart_enabled: bool,
}

impl Default for ResourceSettings {
    fn default() -> Self {
        Self {
            sample_interval_ms: 1_000,
            process_interval_ms: 2_000,
            top_n_processes: 10,
            gpu_enabled: true,
            smart_enabled: false,
        }
    }
}

impl PillarCommand for Command {
    const PILLAR: &'static str = PILLAR;
    type Response = Response;

    fn tier(&self) -> PermissionTier {
        match self {
            Command::Read(_) => PermissionTier::Read,
            Command::Configure(_) => PermissionTier::Configure,
        }
    }
}

impl PillarTopic for Topic {
    const PILLAR: &'static str = PILLAR;
    type Event = Event;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::envelope::Request;
    use crate::query::test_support::assert_round_trip;
    use crate::query::TimeRange;

    fn snapshot() -> ResourceSnapshot {
        ResourceSnapshot {
            ts_unix_ms: 1_700_000_000_000,
            cpu: CpuStats {
                total_pct: 12.5,
                per_core_pct: vec![10.0, 15.0],
                frequency_mhz: Some(3_600),
            },
            memory: MemoryStats {
                total_bytes: 16,
                used_bytes: 8,
                available_bytes: 8,
                swap_total_bytes: 4,
                swap_used_bytes: 0,
            },
            disks: vec![DiskStats {
                name: "nvme0n1".into(),
                mount_point: Some("/".into()),
                total_bytes: 100,
                used_bytes: 50,
                read_bps: Some(1.0),
                write_bps: None,
                smart: Some(SmartHealth::Passed),
                busy_pct: Some(12.5),
            }],
            interfaces: vec![InterfaceStats {
                name: "eth0".into(),
                rx_bps: Some(2.0),
                tx_bps: Some(3.0),
                rx_total_bytes: 10,
                tx_total_bytes: 20,
            }],
            gpus: vec![],
            top_processes: vec![ProcessStats {
                pid: 42,
                start_time_ticks: 7,
                name: "app".into(),
                exe_path: None,
                app_identity_id: Some("app-1".into()),
                cpu_pct: 1.0,
                memory_bytes: 1,
                disk_read_bps: None,
                disk_write_bps: None,
                gpu_pct: None,
                ppid: Some(1),
            }],
            system: SystemStats {
                uptime_secs: 60,
                load_average: Some(LoadAverage {
                    one: 0.1,
                    five: 0.2,
                    fifteen: 0.3,
                }),
            },
            pressure: None,
            temperatures: vec![],
            capabilities: ResourceCapabilities {
                disk_io_available: true,
                ..ResourceCapabilities::default()
            },
        }
    }

    #[test]
    fn tier_is_derived_from_the_namespace() {
        let read = Request::from_command(&Command::Read(ReadCommand::Snapshot)).unwrap();
        assert_eq!(read.tier, PermissionTier::Read);
        assert_eq!(read.pillar, PILLAR);
        let configure = Request::from_command(&Command::Configure(ConfigureCommand::SetSettings(
            ResourceSettings::default(),
        )))
        .unwrap();
        assert_eq!(configure.tier, PermissionTier::Configure);
    }

    #[test]
    fn messages_round_trip() {
        let key = SeriesKey::new(ResourceMetric::CpuCorePct, Some("0".into()));
        for command in [
            Command::Read(ReadCommand::Snapshot),
            Command::Read(ReadCommand::ListSeries),
            Command::Read(ReadCommand::History {
                series: key.clone(),
                query: HistoryQuery::new(TimeRange::new(0, 10), 100),
            }),
            Command::Read(ReadCommand::Processes {
                sort: ProcessSort::Memory,
                limit: 25,
            }),
            Command::Read(ReadCommand::Settings),
            Command::Configure(ConfigureCommand::SetSettings(ResourceSettings::default())),
        ] {
            assert_round_trip(&command);
        }
        for response in [
            Response::Snapshot(Box::new(snapshot())),
            Response::Series(vec![SeriesDescriptor {
                key: key.clone(),
                unit: key.metric.unit().into(),
            }]),
            Response::History(SeriesHistory {
                key,
                points: vec![SeriesPoint {
                    ts_unix_ms: 1,
                    value: 2.0,
                }],
            }),
            Response::Processes(snapshot().top_processes),
            Response::Settings(ResourceSettings::default()),
            Response::Ack,
        ] {
            assert_round_trip(&response);
        }
        assert_round_trip(&Topic::Snapshot {
            interval_ms: 1_000,
            include_processes: true,
        });
        assert_round_trip(&Topic::Snapshot {
            interval_ms: 1_000,
            include_processes: false,
        });
        assert_round_trip(&Event::Snapshot(Box::new(snapshot())));
    }

    /// A subscriber that predates `include_processes` (or any caller that
    /// just omits it) must still get the process table it always got -
    /// `#[serde(default)]` keeps that JSON shape decodable.
    #[test]
    fn legacy_snapshot_topic_without_include_processes_defaults_to_true() {
        let legacy = serde_json::json!({ "Snapshot": { "interval_ms": 1_000 } });
        let topic: Topic = serde_json::from_value(legacy).unwrap();
        assert_eq!(
            topic,
            Topic::Snapshot {
                interval_ms: 1_000,
                include_processes: true,
            }
        );
    }

    #[test]
    fn series_names_are_pillar_prefixed() {
        assert_eq!(
            SeriesKey::new(ResourceMetric::CpuTotalPct, None).series_name(),
            "resources.cpu.total_pct"
        );
        assert_eq!(
            SeriesKey::new(ResourceMetric::DiskReadBps, Some("sda".into())).series_name(),
            "resources.disk.read_bps[sda]"
        );
    }

    /// `busy_pct` was appended to `DiskStats` after the field set shipped, so
    /// a payload from an agent that predates it must still decode - with the
    /// new field unknown (`None`), never `0`.
    #[test]
    fn legacy_disk_stats_without_busy_pct_decodes_as_unknown() {
        let legacy = serde_json::json!({
            "name": "nvme0n1",
            "mount_point": "/",
            "total_bytes": 100,
            "used_bytes": 50,
            "read_bps": 1.0,
            "write_bps": null,
            "smart": "Passed",
        });
        let disk: DiskStats = serde_json::from_value(legacy).unwrap();
        assert_eq!(disk.busy_pct, None);
    }

    /// The contract other items are written against: series name and unit of
    /// the disk busy-percent metric.
    #[test]
    fn disk_busy_percent_has_a_stable_series_name_and_unit() {
        assert_eq!(ResourceMetric::DiskBusyPct.name(), "disk.busy_pct");
        assert_eq!(ResourceMetric::DiskBusyPct.unit(), "percent");
        assert_eq!(
            SeriesKey::new(ResourceMetric::DiskBusyPct, Some("C:".into())).series_name(),
            "resources.disk.busy_pct[C:]"
        );
    }
}
