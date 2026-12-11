//! `resources` pillar: CPU, memory, disk, network interface, GPU, process and
//! system snapshots, metric history and sampler settings.
//!
//! Capability flags ([`ResourceCapabilities`]) tell the UI which metric
//! groups are unavailable in the current privilege mode/hardware so it can
//! show a degraded banner instead of empty charts.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use uplink_core::tier::PermissionTier;

use crate::pillar::{PillarCommand, PillarTopic};
use crate::query::{HistoryQuery, SeriesPoint, UnixMs};

pub const PILLAR: &str = "resources";

/// Smallest accepted snapshot push / sampling interval; lower values are
/// clamped.
pub const MIN_SAMPLE_INTERVAL_MS: u32 = 250;

/// Upper bound on processes returned by [`ReadCommand::Processes`].
pub const MAX_PROCESS_LIMIT: u32 = 1_000;

/// Link speed assumed for an interface that neither reports one nor has a
/// [`ResourceSettings::link_speed_overrides`] entry: 1 Gbps, in bits/s.
pub const DEFAULT_LINK_SPEED_BPS: u64 = 1_000_000_000;

/// Largest accepted link speed override, in bits/s (1 Pbps). Well above any
/// real link, and below 2^53 so the value survives the UI's JS `number`.
pub const MAX_LINK_SPEED_OVERRIDE_BPS: u64 = 1_000_000_000_000_000;

/// Upper bound on [`ResourceSettings::link_speed_overrides`] entries, so a
/// Configure-tier caller cannot grow the stored settings without limit.
pub const MAX_LINK_SPEED_OVERRIDES: usize = 256;

/// Upper bound on an interface id's length in a link speed override. Windows
/// interface aliases are at most 256 UTF-16 units; Linux names are 15 bytes.
pub const MAX_INTERFACE_ID_LEN: usize = 256;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Command {
    Read(ReadCommand),
    Configure(ConfigureCommand),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
pub enum ConfigureCommand {
    SetSettings(ResourceSettings),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Response {
    Snapshot(Box<ResourceSnapshot>),
    Series(Vec<SeriesDescriptor>),
    History(SeriesHistory),
    Processes(Vec<ProcessStats>),
    Settings(ResourceSettings),
    Ack,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Topic {
    /// Periodic snapshot pushes (first push is immediate).
    Snapshot {
        interval_ms: u32,
        /// Whether pushed snapshots should include `top_processes`. Enumerating
        /// processes is the most expensive part of a sample, so a subscriber
        /// that only reads other fields (e.g. the widget feed) can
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
pub enum Event {
    Snapshot(Box<ResourceSnapshot>),
}

/// Stable metric identifiers. [`SeriesKey::series_name`] maps these to the
/// `series_metadata.series_name` strings used by `uplink-store`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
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
    /// Primary interface link utilisation percent, 0-100:
    /// `(rx_bps + tx_bps) * 8 / effective link speed * 100`, clamped. One
    /// series with no instance (see [`InterfaceStats::link_util_pct`]).
    /// Appended last for the same reason as `DiskBusyPct`.
    NetworkUtilPct,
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
            ResourceMetric::NetworkUtilPct => "network.util_pct",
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
            | ResourceMetric::DiskBusyPct
            | ResourceMetric::NetworkUtilPct => "percent",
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
pub struct SeriesDescriptor {
    pub key: SeriesKey,
    pub unit: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeriesHistory {
    pub key: SeriesKey,
    pub points: Vec<SeriesPoint>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProcessSort {
    Cpu,
    Memory,
    DiskIo,
    Gpu,
}

/// Which metric groups the active sampler can produce. `false` means the
/// group is absent (hardware, OS or privilege) - never an error.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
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
    /// Why `temperatures_available` is `false` on Windows (e.g. "No usable
    /// thermal zone reported by this PC's firmware"); `None` when temperatures
    /// are available or on platforms where this cannot occur.
    pub cpu_temps_requires: Option<String>,
    /// Kept for wire compatibility; the sampler always sets it to `None` and
    /// nothing reads it.
    pub cpu_temps_action_url: Option<String>,
}

/// Why the CPU package sensor is off on a Windows PC that could have one. The agent writes the
/// cause as a `[tag]` prefix of `ResourceCapabilities::cpu_temps_requires`; the app parses it
/// back to pick its wording and actions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CpuTempCause {
    PawnioMissing,
    AgentNotPrivileged,
    ModuleMissing,
    ModuleMismatch,
    UnsupportedCpu,
    KernelSigningUntrusted,
    /// PawnIO is installed but its driver service is stopped; `exit_code` is the service's
    /// Win32 exit code (1077 means it never started).
    DriverNotRunning {
        exit_code: Option<u32>,
    },
    /// PawnIO is running but a step failed: `open`, `module load`, `tjmax read` or `reads`.
    DeviceError {
        step: String,
    },
}

impl CpuTempCause {
    /// The text inside the brackets, e.g. `driver_not_running=1077`.
    pub fn tag(&self) -> String {
        match self {
            Self::PawnioMissing => "pawnio_missing".into(),
            Self::AgentNotPrivileged => "agent_not_privileged".into(),
            Self::ModuleMissing => "module_missing".into(),
            Self::ModuleMismatch => "module_mismatch".into(),
            Self::UnsupportedCpu => "unsupported_cpu".into(),
            Self::KernelSigningUntrusted => "kernel_signing_untrusted".into(),
            Self::DriverNotRunning { exit_code: None } => "driver_not_running".into(),
            Self::DriverNotRunning {
                exit_code: Some(code),
            } => format!("driver_not_running={code}"),
            Self::DeviceError { step } => format!("device_error={step}"),
        }
    }

    /// One sentence telling the user what is wrong and, where only a restart helps, that.
    pub fn describe(&self) -> String {
        match self {
            Self::PawnioMissing => {
                "The CPU package sensor needs PawnIO, which is not installed.".into()
            }
            Self::AgentNotPrivileged => "The CPU package sensor needs the Arcane Uplink \
                service, which runs with full access. This app is not connected to it, so install \
                and start the service."
                .into(),
            Self::ModuleMissing => "The PawnIO sensor module is missing from this Arcane Uplink \
                installation. Reinstall Arcane Uplink."
                .into(),
            Self::ModuleMismatch => "The PawnIO sensor module in this installation does not \
                match its expected checksum, so it is not used. Reinstall Arcane Uplink."
                .into(),
            Self::UnsupportedCpu => "This CPU has no supported package temperature sensor.".into(),
            Self::KernelSigningUntrusted => "PawnIO is installed but not used: Windows is in \
                test-signing or kernel-debugging mode. Turn that off and restart Windows."
                .into(),
            Self::DriverNotRunning { exit_code } => {
                let state = match exit_code {
                    Some(1077) => " (it has never started since it was installed)".to_string(),
                    Some(code) => format!(" (Windows service exit code {code})"),
                    None => String::new(),
                };
                format!("PawnIO is installed, but its driver is not running{state}.")
            }
            Self::DeviceError { step } => format!(
                "PawnIO is installed and running, but it failed at: {step}. Restart Windows if \
                 this persists."
            ),
        }
    }

    /// The `cpu_temps_requires` text for this cause.
    pub fn reason(&self) -> String {
        format!("[{}] {}", self.tag(), self.describe())
    }

    /// The cause a `cpu_temps_requires` text starts with, and the rest of the text; `None` for
    /// text without a known tag.
    pub fn parse(reason: &str) -> Option<(Self, &str)> {
        let reason = reason.trim();
        let (tag, rest) = reason.strip_prefix('[')?.split_once(']')?;
        let (name, value) = match tag.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (tag, None),
        };
        let cause = match (name, value) {
            ("pawnio_missing", None) => Self::PawnioMissing,
            ("agent_not_privileged", None) => Self::AgentNotPrivileged,
            ("module_missing", None) => Self::ModuleMissing,
            ("module_mismatch", None) => Self::ModuleMismatch,
            ("unsupported_cpu", None) => Self::UnsupportedCpu,
            ("kernel_signing_untrusted", None) => Self::KernelSigningUntrusted,
            ("driver_not_running", value) => Self::DriverNotRunning {
                exit_code: value.and_then(|code| code.parse().ok()),
            },
            ("device_error", Some(step)) => Self::DeviceError {
                step: step.to_string(),
            },
            _ => return None,
        };
        Some((cause, rest.trim()))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
pub struct CpuStats {
    pub total_pct: f64,
    pub per_core_pct: Vec<f64>,
    pub frequency_mhz: Option<u64>,
    #[serde(default)]
    pub physical_cores: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MemoryStats {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub available_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_used_bytes: u64,
    #[serde(default)]
    pub speed_mts: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    pub busy_pct: Option<f64>,
    /// Whether this is the system disk: the `%SystemDrive%` volume on
    /// Windows, the disk mounted at `/` on Linux. At most one disk per
    /// snapshot carries `true`. Appended with `#[serde(default)]` like
    /// `busy_pct`, so an older payload decodes as `false`.
    #[serde(default)]
    pub is_system: bool,
}

impl DiskStats {
    /// Instance part of this disk's stored series keys. Windows volumes are
    /// keyed by drive mount point (`C:\`) because their `name` is the volume
    /// label, which can be empty or shared by several volumes; every other
    /// platform keys by `name` (the device).
    pub fn series_instance(&self) -> &str {
        match self.mount_point.as_deref() {
            Some(mount) if is_drive_mount(mount) => mount,
            _ => &self.name,
        }
    }
}

fn is_drive_mount(mount: &str) -> bool {
    let bytes = mount.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SmartHealth {
    Passed,
    Failing,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InterfaceStats {
    /// Interface id: the Windows interface alias (e.g. `Ethernet`) or the
    /// Linux kernel name (e.g. `eth0`). Both are stable across reboots, so
    /// this is also the key of [`ResourceSettings::link_speed_overrides`].
    pub name: String,
    pub rx_bps: Option<f64>,
    pub tx_bps: Option<f64>,
    pub rx_total_bytes: u64,
    pub tx_total_bytes: u64,
    /// Link speed the OS reports, in bits/s. `None` when the adapter reports
    /// none (virtual adapters, a down link, or a failed read) - never `0`.
    ///
    /// This and the fields below are appended with `#[serde(default)]` so a
    /// payload from an agent that predates them still decodes.
    #[serde(default)]
    pub link_speed_bps: Option<u64>,
    /// Whether this interface carries the default route (IPv4, lowest metric
    /// wins; IPv6 default route as the fallback). At most one per snapshot.
    #[serde(default)]
    pub is_primary: bool,
    /// The speed utilisation is measured against, and where it came from.
    /// `None` only from an agent that predates this field.
    #[serde(default)]
    pub effective_link_speed: Option<EffectiveLinkSpeed>,
}

impl InterfaceStats {
    /// Link utilisation percent: `(rx_bps + tx_bps) * 8 / effective speed *
    /// 100`, clamped to 0-100. `None` until both rates exist (first sample),
    /// never a fabricated `0`. A missing `effective_link_speed` (an older
    /// agent's payload) is measured against [`DEFAULT_LINK_SPEED_BPS`].
    pub fn link_util_pct(&self) -> Option<f64> {
        let bytes_per_sec = self.rx_bps? + self.tx_bps?;
        let speed_bps = self
            .effective_link_speed
            .map_or(DEFAULT_LINK_SPEED_BPS, |speed| speed.bps)
            .max(1);
        let pct = bytes_per_sec * 8.0 / speed_bps as f64 * 100.0;
        pct.is_finite().then(|| pct.clamp(0.0, 100.0))
    }
}

/// Where [`EffectiveLinkSpeed::bps`] came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LinkSpeedSource {
    /// A [`ResourceSettings::link_speed_overrides`] entry.
    Override,
    /// The speed the OS reports for the adapter.
    Reported,
    /// Neither: [`DEFAULT_LINK_SPEED_BPS`].
    Default,
}

/// The link speed an interface's utilisation is measured against.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveLinkSpeed {
    /// Bits per second, never `0`.
    pub bps: u64,
    pub source: LinkSpeedSource,
}

impl EffectiveLinkSpeed {
    /// Precedence: a positive override, then a positive reported speed, then
    /// [`DEFAULT_LINK_SPEED_BPS`]. A `0` from either is treated as absent, so
    /// the result is always a usable divisor.
    pub fn resolve(override_bps: Option<u64>, reported_bps: Option<u64>) -> Self {
        if let Some(bps) = override_bps.filter(|bps| *bps > 0) {
            return Self {
                bps,
                source: LinkSpeedSource::Override,
            };
        }
        if let Some(bps) = reported_bps.filter(|bps| *bps > 0) {
            return Self {
                bps,
                source: LinkSpeedSource::Reported,
            };
        }
        Self {
            bps: DEFAULT_LINK_SPEED_BPS,
            source: LinkSpeedSource::Default,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GpuStats {
    pub index: u32,
    pub name: String,
    pub util_pct: Option<f64>,
    pub memory_used_bytes: Option<u64>,
    pub memory_total_bytes: Option<u64>,
    pub temperature_c: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
pub struct SystemStats {
    pub uptime_secs: u64,
    pub load_average: Option<LoadAverage>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LoadAverage {
    pub one: f64,
    pub five: f64,
    pub fifteen: f64,
}

/// Linux PSI `some avg10` values (percent).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PressureStats {
    pub cpu_some_avg10: f64,
    pub memory_some_avg10: f64,
    pub io_some_avg10: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TemperatureReading {
    pub label: String,
    pub celsius: f64,
    /// What the sensor measures; absent in payloads from older agents.
    #[serde(default)]
    pub kind: TemperatureKind,
}

/// What a [`TemperatureReading`] measures. Every variant exists from the
/// start so an older app can decode readings from a newer agent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TemperatureKind {
    Cpu,
    Board,
    Gpu,
    Storage,
    Battery,
    #[default]
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResourceSettings {
    pub sample_interval_ms: u32,
    pub process_interval_ms: u32,
    pub top_n_processes: u32,
    pub gpu_enabled: bool,
    /// Privileged-only; ignored in degraded mode.
    pub smart_enabled: bool,
    /// Per-interface link speed in bits/s, keyed by interface id
    /// ([`InterfaceStats::name`]). Wins over the reported speed; see
    /// [`EffectiveLinkSpeed::resolve`]. An entry for an interface that is not
    /// currently present is kept, not pruned - it applies again when the
    /// interface returns. Checked by [`ResourceSettings::validate`].
    /// Appended; the struct-level `#[serde(default)]` decodes settings saved
    /// before it existed as "no overrides".
    pub link_speed_overrides: BTreeMap<String, u64>,
}

impl Default for ResourceSettings {
    fn default() -> Self {
        Self {
            sample_interval_ms: 1_000,
            process_interval_ms: 2_000,
            top_n_processes: 10,
            gpu_enabled: true,
            smart_enabled: false,
            link_speed_overrides: BTreeMap::new(),
        }
    }
}

impl ResourceSettings {
    /// The override for interface `id`, if any.
    pub fn link_speed_override(&self, id: &str) -> Option<u64> {
        self.link_speed_overrides.get(id).copied()
    }

    /// Rejects settings a Configure caller must not be able to store: more
    /// than [`MAX_LINK_SPEED_OVERRIDES`] overrides, an empty or over-long
    /// interface id, or a speed of `0` or above
    /// [`MAX_LINK_SPEED_OVERRIDE_BPS`]. Refused, never clamped - a silently
    /// altered speed would mislabel the utilisation it feeds.
    pub fn validate(&self) -> Result<(), String> {
        if self.link_speed_overrides.len() > MAX_LINK_SPEED_OVERRIDES {
            return Err(format!(
                "at most {MAX_LINK_SPEED_OVERRIDES} link speed overrides are allowed"
            ));
        }
        for (id, bps) in &self.link_speed_overrides {
            if id.trim().is_empty() || id.len() > MAX_INTERFACE_ID_LEN {
                return Err(format!(
                    "link speed override interface id must be 1-{MAX_INTERFACE_ID_LEN} bytes"
                ));
            }
            if *bps == 0 || *bps > MAX_LINK_SPEED_OVERRIDE_BPS {
                return Err(format!(
                    "link speed override for '{id}' must be 1-{MAX_LINK_SPEED_OVERRIDE_BPS} bits/s"
                ));
            }
        }
        Ok(())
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
                physical_cores: None,
            },
            memory: MemoryStats {
                total_bytes: 16,
                used_bytes: 8,
                available_bytes: 8,
                swap_total_bytes: 4,
                swap_used_bytes: 0,
                speed_mts: None,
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
                is_system: true,
            }],
            interfaces: vec![InterfaceStats {
                name: "eth0".into(),
                rx_bps: Some(2.0),
                tx_bps: Some(3.0),
                rx_total_bytes: 10,
                tx_total_bytes: 20,
                link_speed_bps: Some(2_500_000_000),
                is_primary: true,
                effective_link_speed: Some(EffectiveLinkSpeed::resolve(None, Some(2_500_000_000))),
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
    fn hardware_facts_added_later_decode_as_none_from_older_payloads() {
        #[derive(Serialize)]
        struct OldMemory {
            total_bytes: u64,
            used_bytes: u64,
            available_bytes: u64,
            swap_total_bytes: u64,
            swap_used_bytes: u64,
        }
        #[derive(Serialize)]
        struct OldCpu {
            total_pct: f64,
            per_core_pct: Vec<f64>,
            frequency_mhz: Option<u64>,
        }
        let memory = rmp_serde::to_vec_named(&OldMemory {
            total_bytes: 16,
            used_bytes: 8,
            available_bytes: 8,
            swap_total_bytes: 0,
            swap_used_bytes: 0,
        })
        .unwrap();
        let memory: MemoryStats = rmp_serde::from_slice(&memory).unwrap();
        assert_eq!(memory.speed_mts, None);
        assert_eq!(memory.total_bytes, 16);
        let cpu = rmp_serde::to_vec_named(&OldCpu {
            total_pct: 1.0,
            per_core_pct: vec![1.0],
            frequency_mhz: None,
        })
        .unwrap();
        let cpu: CpuStats = rmp_serde::from_slice(&cpu).unwrap();
        assert_eq!(cpu.physical_cores, None);

        let current = MemoryStats {
            speed_mts: Some(3200),
            ..MemoryStats::default()
        };
        assert_round_trip(&current);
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
            Command::Configure(ConfigureCommand::SetSettings(settings_with_overrides())),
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

    fn disk_with(name: &str, mount: Option<&str>) -> DiskStats {
        DiskStats {
            name: name.into(),
            mount_point: mount.map(Into::into),
            total_bytes: 0,
            used_bytes: 0,
            read_bps: None,
            write_bps: None,
            smart: None,
            busy_pct: None,
            is_system: false,
        }
    }

    #[test]
    fn disk_series_instance_is_the_mount_point_on_windows_and_the_name_elsewhere() {
        assert_eq!(disk_with("", Some("C:\\")).series_instance(), "C:\\");
        assert_eq!(disk_with("Data", Some("D:\\")).series_instance(), "D:\\");
        assert_eq!(disk_with("Data", Some("E:\\")).series_instance(), "E:\\");
        assert_eq!(disk_with("sda", Some("/")).series_instance(), "sda");
        assert_eq!(disk_with("sdb", None).series_instance(), "sdb");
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

    fn settings_with_overrides() -> ResourceSettings {
        ResourceSettings {
            link_speed_overrides: BTreeMap::from([
                ("Ethernet".to_string(), 2_500_000_000),
                ("wlan0".to_string(), 866_000_000),
            ]),
            ..ResourceSettings::default()
        }
    }

    #[test]
    fn effective_link_speed_prefers_override_then_reported_then_default() {
        assert_eq!(
            EffectiveLinkSpeed::resolve(Some(10_000_000_000), Some(1_000_000_000)),
            EffectiveLinkSpeed {
                bps: 10_000_000_000,
                source: LinkSpeedSource::Override
            }
        );
        assert_eq!(
            EffectiveLinkSpeed::resolve(None, Some(2_500_000_000)),
            EffectiveLinkSpeed {
                bps: 2_500_000_000,
                source: LinkSpeedSource::Reported
            }
        );
        assert_eq!(
            EffectiveLinkSpeed::resolve(None, None),
            EffectiveLinkSpeed {
                bps: DEFAULT_LINK_SPEED_BPS,
                source: LinkSpeedSource::Default
            }
        );
        // A zero from either side is absent, never a divisor.
        assert_eq!(
            EffectiveLinkSpeed::resolve(Some(0), Some(0)).source,
            LinkSpeedSource::Default
        );
        assert_eq!(
            EffectiveLinkSpeed::resolve(Some(0), Some(100_000_000)).source,
            LinkSpeedSource::Reported
        );
    }

    fn iface(rx: Option<f64>, tx: Option<f64>, speed: Option<u64>) -> InterfaceStats {
        InterfaceStats {
            name: "eth0".into(),
            rx_bps: rx,
            tx_bps: tx,
            rx_total_bytes: 0,
            tx_total_bytes: 0,
            link_speed_bps: speed,
            is_primary: true,
            effective_link_speed: Some(EffectiveLinkSpeed::resolve(None, speed)),
        }
    }

    #[test]
    fn link_utilisation_is_bits_over_effective_speed_clamped_at_100() {
        // 12.5 MB/s rx + 12.5 MB/s tx = 200 Mbit/s of 1 Gbit/s.
        let pct = iface(Some(12_500_000.0), Some(12_500_000.0), Some(1_000_000_000))
            .link_util_pct()
            .unwrap();
        assert!((pct - 20.0).abs() < 1e-9, "{pct}");
        // Full duplex saturation sums past the link speed: clamped.
        let saturated = iface(
            Some(125_000_000.0),
            Some(125_000_000.0),
            Some(1_000_000_000),
        );
        assert_eq!(saturated.link_util_pct(), Some(100.0));
        // No speed reported: measured against the 1 Gbps default.
        let defaulted = iface(Some(62_500_000.0), Some(0.0), None);
        assert_eq!(defaulted.link_util_pct(), Some(50.0));
        // First sample (no rates yet) is unknown, never 0.
        assert_eq!(iface(None, None, Some(1_000_000_000)).link_util_pct(), None);
    }

    /// Payloads from an agent that predates link speed decode with unknown
    /// speed, no primary and no system disk - never a fabricated value.
    #[test]
    fn legacy_interface_and_disk_stats_decode_without_the_new_fields() {
        let interface: InterfaceStats = serde_json::from_value(serde_json::json!({
            "name": "eth0",
            "rx_bps": 1.0,
            "tx_bps": 2.0,
            "rx_total_bytes": 3,
            "tx_total_bytes": 4,
        }))
        .unwrap();
        assert_eq!(interface.link_speed_bps, None);
        assert!(!interface.is_primary);
        assert_eq!(interface.effective_link_speed, None);

        let disk: DiskStats = serde_json::from_value(serde_json::json!({
            "name": "nvme0n1",
            "mount_point": "/",
            "total_bytes": 100,
            "used_bytes": 50,
            "read_bps": null,
            "write_bps": null,
            "smart": null,
        }))
        .unwrap();
        assert!(!disk.is_system);
    }

    #[test]
    fn temperature_reading_without_kind_decodes_as_other() {
        let old: TemperatureReading = serde_json::from_value(serde_json::json!({
            "label": "coretemp/Package id 0",
            "celsius": 41.5,
        }))
        .unwrap();
        assert_eq!(old.kind, TemperatureKind::Other);

        let bytes = rmp_serde::to_vec_named(&serde_json::json!({
            "label": "x",
            "celsius": 1.0,
        }))
        .unwrap();
        let old: TemperatureReading = rmp_serde::from_slice(&bytes).unwrap();
        assert_eq!(old.kind, TemperatureKind::Other);

        let new: TemperatureReading = serde_json::from_value(serde_json::json!({
            "label": "nvme/Composite",
            "celsius": 30.0,
            "kind": "Storage",
        }))
        .unwrap();
        assert_eq!(new.kind, TemperatureKind::Storage);
    }

    /// Settings saved before `link_speed_overrides` existed (MessagePack,
    /// field-name-keyed like the settings store writes them) still load.
    #[test]
    fn settings_saved_before_link_speed_overrides_decode_with_none() {
        #[derive(Serialize)]
        struct LegacySettings {
            sample_interval_ms: u32,
            process_interval_ms: u32,
            top_n_processes: u32,
            gpu_enabled: bool,
            smart_enabled: bool,
        }
        let bytes = rmp_serde::to_vec_named(&LegacySettings {
            sample_interval_ms: 2_000,
            process_interval_ms: 2_000,
            top_n_processes: 5,
            gpu_enabled: true,
            smart_enabled: false,
        })
        .unwrap();
        let settings: ResourceSettings = rmp_serde::from_slice(&bytes).unwrap();
        assert_eq!(settings.sample_interval_ms, 2_000);
        assert!(settings.link_speed_overrides.is_empty());
    }

    #[test]
    fn link_speed_override_validation_refuses_rather_than_clamps() {
        assert!(ResourceSettings::default().validate().is_ok());
        assert!(settings_with_overrides().validate().is_ok());
        let with = |id: &str, bps: u64| ResourceSettings {
            link_speed_overrides: BTreeMap::from([(id.to_string(), bps)]),
            ..ResourceSettings::default()
        };
        assert!(with("eth0", 0).validate().is_err());
        assert!(with("eth0", MAX_LINK_SPEED_OVERRIDE_BPS + 1)
            .validate()
            .is_err());
        assert!(with("eth0", MAX_LINK_SPEED_OVERRIDE_BPS).validate().is_ok());
        assert!(with(" ", 1_000).validate().is_err());
        assert!(with(&"x".repeat(MAX_INTERFACE_ID_LEN + 1), 1_000)
            .validate()
            .is_err());
        let too_many = ResourceSettings {
            link_speed_overrides: (0..=MAX_LINK_SPEED_OVERRIDES)
                .map(|i| (format!("if{i}"), 1_000))
                .collect(),
            ..ResourceSettings::default()
        };
        assert!(too_many.validate().is_err());
    }

    #[test]
    fn network_utilisation_has_a_stable_series_name_and_unit() {
        assert_eq!(ResourceMetric::NetworkUtilPct.name(), "network.util_pct");
        assert_eq!(ResourceMetric::NetworkUtilPct.unit(), "percent");
        assert_eq!(
            SeriesKey::new(ResourceMetric::NetworkUtilPct, None).series_name(),
            "resources.network.util_pct"
        );
        assert_eq!(
            SeriesKey::new(ResourceMetric::GpuUtilPct, None).series_name(),
            "resources.gpu.util_pct"
        );
    }

    #[test]
    fn cpu_temp_causes_round_trip_through_their_reason_text() {
        let causes = [
            CpuTempCause::PawnioMissing,
            CpuTempCause::AgentNotPrivileged,
            CpuTempCause::ModuleMissing,
            CpuTempCause::ModuleMismatch,
            CpuTempCause::UnsupportedCpu,
            CpuTempCause::KernelSigningUntrusted,
            CpuTempCause::DriverNotRunning { exit_code: None },
            CpuTempCause::DriverNotRunning {
                exit_code: Some(1077),
            },
            CpuTempCause::DeviceError {
                step: "module load".into(),
            },
        ];
        for cause in causes {
            let reason = cause.reason();
            let (parsed, rest) = CpuTempCause::parse(&reason).expect("tagged reason");
            assert_eq!(parsed, cause);
            assert_eq!(rest, cause.describe());
        }
    }

    #[test]
    fn cpu_temp_cause_parsing_ignores_surrounding_whitespace_and_unknown_tags() {
        let padded = format!("  {}  \n", CpuTempCause::PawnioMissing.reason());
        assert_eq!(
            CpuTempCause::parse(&padded).map(|(cause, _)| cause),
            Some(CpuTempCause::PawnioMissing)
        );
        assert_eq!(CpuTempCause::parse("[future_cause] text"), None);
        assert_eq!(CpuTempCause::parse("No usable thermal zone"), None);
        assert_eq!(CpuTempCause::parse("[device_error] no step"), None);
    }

    #[test]
    fn the_driver_not_running_text_carries_the_exit_code() {
        let never = CpuTempCause::DriverNotRunning {
            exit_code: Some(1077),
        };
        assert!(never.describe().contains("never started"));
        let other = CpuTempCause::DriverNotRunning {
            exit_code: Some(1066),
        };
        assert!(other.describe().contains("1066"));
    }
}
