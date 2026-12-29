//! `resources` pillar: CPU, memory, disk, network interface, GPU, process and
//! system snapshots, metric history and sampler settings.
//!
//! Capability flags ([`ResourceCapabilities`]) tell the UI which metric
//! groups are unavailable in the current privilege mode/hardware so it can
//! show a degraded banner instead of empty charts.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use uplink_core::tier::PermissionTier;

use crate::pillar::{PillarCommand, PillarTopic, ReplyLimit};
use crate::query::{HistoryQuery, SeriesPoint, TimeRange, UnixMs};

pub const PILLAR: &str = "resources";

/// Smallest accepted snapshot push / sampling interval; lower values are
/// clamped.
pub const MIN_SAMPLE_INTERVAL_MS: u32 = 250;

/// Largest accepted sampling interval, for
/// [`ResourceSettings::sample_interval_ms`] and
/// [`ResourceSettings::process_interval_ms`]. A longer one would leave alerts
/// and history without readings.
pub const MAX_SAMPLE_INTERVAL_MS: u32 = 60_000;

/// Upper bound on processes returned by [`ReadCommand::Processes`].
pub const MAX_PROCESS_LIMIT: u32 = 1_000;

/// Largest `max_buckets` of a [`ProcessHistoryQuery`].
pub const MAX_PROCESS_HISTORY_BUCKETS: u32 = 1_000;

/// Largest `top` of a [`ProcessHistoryQuery`].
pub const MAX_PROCESS_HISTORY_TOP: u32 = 20;

/// Longest range of a [`ProcessHistoryQuery`]: the largest hourly retention
/// the storage settings accept.
pub const MAX_PROCESS_HISTORY_RANGE_MS: i64 =
    *crate::agent::HOURLY_HISTORY_DAYS.end() as i64 * 86_400_000;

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
    /// Re-probe the CPU package sensor now and answer with its status
    /// ([`Response::CpuSensor`]). Appended; Windows only.
    ProbeCpuSensor,
    /// Per-app usage history ([`Response::ProcessHistory`]). Appended.
    ProcessHistory(ProcessHistoryQuery),
    /// System memory split by what holds it ([`Response::MemoryBreakdown`]),
    /// read when asked. Appended; an older service answers `BadRequest`.
    MemoryBreakdown,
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
    CpuSensor(CpuSensorStatus),
    /// Appended.
    ProcessHistory(ProcessHistory),
    /// Appended.
    MemoryBreakdown(MemoryBreakdown),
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
    /// Memory pressure `full avg10` percent: the share of time every non-idle task waited on
    /// memory. Appended last for the same reason as `DiskBusyPct`.
    PressureMemoryFullAvg10,
    /// I/O pressure `full avg10` percent. Appended last for the same reason as `DiskBusyPct`.
    PressureIoFullAvg10,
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
            ResourceMetric::PressureMemoryFullAvg10 => "pressure.memory_full_avg10",
            ResourceMetric::PressureIoFullAvg10 => "pressure.io_full_avg10",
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
            | ResourceMetric::PressureMemoryFullAvg10
            | ResourceMetric::PressureIoFullAvg10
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
    /// Disk health (SMART) can be read. Linux only.
    pub smart_available: bool,
    /// Why `temperatures_available` is `false` on Windows (e.g. "No usable
    /// thermal zone reported by this PC's firmware"); `None` when temperatures
    /// are available or on platforms where this cannot occur.
    pub cpu_temps_requires: Option<String>,
    /// Kept for wire compatibility; the sampler always sets it to `None` and
    /// nothing reads it.
    pub cpu_temps_action_url: Option<String>,
    /// What per-process I/O counters cover on this host.
    pub process_io: ProcessIoScope,
    /// Structured status of the CPU package sensor; `None` where the sampler has no such
    /// sensor concept. `cpu_temps_requires` keeps carrying the same cause as text.
    pub cpu_sensor: Option<CpuSensorStatus>,
    /// Why `pressure_available` is `false`; `None` when pressure is available.
    pub pressure_requires: Option<String>,
    /// Why `smart_available` is `false`; `None` when it is available and on
    /// systems without disk health.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub smart_problem: Option<SmartProblem>,
    /// What stands behind [`DiskStats::smart`], by [`DiskStats::name`]. Empty
    /// while disk health is off or unavailable.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub smart_details: BTreeMap<String, SmartDetail>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum UsageMetric {
    /// Percent of the whole machine.
    Cpu,
    /// Bytes resident.
    Memory,
    /// Bytes per second read plus written.
    Io,
    /// Bytes per second sent plus received. Answered from the network flow
    /// history, so it is not a stored per-app usage metric.
    Network,
    /// Percent of adapter time, summed over an app's processes and capped at the busiest
    /// adapter's utilisation.
    Gpu,
    /// Dedicated GPU memory in bytes, summed over an app's processes and capped at the
    /// adapter-wide dedicated usage.
    GpuMemory,
}

/// Request for the top apps of one metric over a range. Limits are refused,
/// never clamped, so a caller is told when it asked for too much.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessHistoryQuery {
    pub metric: UsageMetric,
    pub range: TimeRange,
    pub max_buckets: u32,
    pub top: u32,
}

impl ProcessHistoryQuery {
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=MAX_PROCESS_HISTORY_BUCKETS).contains(&self.max_buckets) {
            return Err(format!(
                "max_buckets must be 1-{MAX_PROCESS_HISTORY_BUCKETS}, got {}",
                self.max_buckets
            ));
        }
        if !(1..=MAX_PROCESS_HISTORY_TOP).contains(&self.top) {
            return Err(format!(
                "top must be 1-{MAX_PROCESS_HISTORY_TOP}, got {}",
                self.top
            ));
        }
        if !self.range.is_valid() {
            return Err("range must end after it starts".to_owned());
        }
        if self.range.duration_ms() > MAX_PROCESS_HISTORY_RANGE_MS {
            return Err("range is longer than the longest history kept".to_owned());
        }
        Ok(())
    }
}

/// One app's series in a [`ProcessHistory`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProcessHistoryApp {
    pub key: String,
    pub label: String,
    /// `app`, `service` or `system`; a tag so a future kind still decodes.
    pub kind: String,
    pub exe_path: Option<String>,
    pub service: Option<String>,
    /// Mean over the buckets that have data.
    pub average: f64,
    pub peak: f64,
    pub values: Vec<Option<f64>>,
}

/// Bucketed top apps; every value vector has one entry per `buckets` item
/// and `None` marks a bucket with no data.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProcessHistory {
    pub metric: UsageMetric,
    pub bucket_ms: i64,
    pub buckets: Vec<UnixMs>,
    pub apps: Vec<ProcessHistoryApp>,
    pub other: Vec<Option<f64>>,
    pub total: Vec<Option<f64>>,
    pub io_scope: ProcessIoScope,
    /// Whether per-app recording is on, so an empty chart can say why.
    pub recording: bool,
}

/// Coverage of the per-process I/O counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ProcessIoScope {
    /// No per-process I/O counters.
    #[default]
    Unavailable,
    /// Storage bytes only (Linux taskstats).
    Disk,
    /// File, network and device bytes (Windows process I/O counters).
    AllIo,
    /// Linux fallback that can read only the agent user's processes.
    OwnProcessesOnly,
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
        /// The Win32 error or NTSTATUS the step failed with, when known.
        code: Option<u32>,
    },
    /// PawnIO's driver package is installed but its device node is missing, so Windows never
    /// loads it.
    DeviceMissing,
    /// PawnIO's device node exists but is disabled.
    DeviceDisabled,
    /// PawnIO's device node has a Configuration Manager problem `code`.
    DeviceProblem {
        code: u32,
    },
    /// Windows refused to load PawnIO's driver (Configuration Manager problem `code`), for
    /// example because of a blocklist or a signing policy.
    DriverBlocked {
        code: u32,
    },
    /// A restart of Windows is needed before the driver can load.
    RestartPending,
    /// The agent is denied access to PawnIO's device.
    AccessDenied,
    /// The installed PawnIO driver is older than this build supports.
    DriverOutdated {
        version: String,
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
            Self::DeviceError { step, code: None } => format!("device_error={step}"),
            Self::DeviceError {
                step,
                code: Some(code),
            } => format!("device_error={step}:{code}"),
            Self::DeviceMissing => "device_missing".into(),
            Self::DeviceDisabled => "device_disabled".into(),
            Self::DeviceProblem { code } => format!("device_problem={code}"),
            Self::DriverBlocked { code } => format!("driver_blocked={code}"),
            Self::RestartPending => "restart_pending".into(),
            Self::AccessDenied => "access_denied".into(),
            Self::DriverOutdated { version } => format!("driver_outdated={version}"),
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
            Self::DeviceError { step, code } => {
                let code = code.map_or_else(String::new, |code| format!(" (Windows error {code})"));
                format!("PawnIO is installed and running, but it failed at: {step}{code}.")
            }
            Self::DeviceMissing => "PawnIO's driver is installed, but its device is missing, so \
                Windows never loads it."
                .into(),
            Self::DeviceDisabled => "PawnIO's device is installed but disabled in Windows.".into(),
            Self::DeviceProblem { code } => format!(
                "Windows reports a problem with PawnIO's device (Configuration Manager code \
                 {code})."
            ),
            Self::DriverBlocked { code } => format!(
                "Windows refused to load PawnIO's driver (Configuration Manager code {code})."
            ),
            Self::RestartPending => "PawnIO was installed or changed and Windows needs a \
                restart before it can load it. Restart Windows."
                .into(),
            Self::AccessDenied => "Windows denied this app access to PawnIO's device.".into(),
            Self::DriverOutdated { version } => format!(
                "The installed PawnIO driver (version {version}) is older than this version of \
                 Arcane Uplink supports. Update PawnIO."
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
            ("device_error", Some(value)) => {
                // A step is plain words and never contains `:`, so a trailing `:<number>` is the
                // code and anything else is part of a legacy bare step.
                let (step, code) = match value.rsplit_once(':') {
                    Some((step, code)) => match code.parse() {
                        Ok(code) => (step, Some(code)),
                        Err(_) => (value, None),
                    },
                    None => (value, None),
                };
                Self::DeviceError {
                    step: step.to_string(),
                    code,
                }
            }
            ("device_missing", None) => Self::DeviceMissing,
            ("device_disabled", None) => Self::DeviceDisabled,
            ("device_problem", Some(code)) => Self::DeviceProblem {
                code: code.parse().ok()?,
            },
            ("driver_blocked", Some(code)) => Self::DriverBlocked {
                code: code.parse().ok()?,
            },
            ("restart_pending", None) => Self::RestartPending,
            ("access_denied", None) => Self::AccessDenied,
            ("driver_outdated", Some(version)) => Self::DriverOutdated {
                version: version.to_string(),
            },
            _ => return None,
        };
        Some((cause, rest.trim()))
    }
}

/// What the CPU package sensor is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CpuSensorState {
    /// Temperatures are being read.
    Reading,
    /// Not reading yet, but a later probe may succeed (a restart is pending, the driver is
    /// still starting).
    Waiting,
    /// Not reading and nothing the agent can do about it on its own.
    #[default]
    Off,
}

/// Facts the agent observed while probing the sensor, for the app's detail view.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CpuSensorFacts {
    pub driver_version: Option<String>,
    pub service_state: Option<String>,
    pub service_exit_code: Option<u32>,
    pub service_specific_exit_code: Option<u32>,
    pub device_instance_id: Option<String>,
    pub device_present: Option<bool>,
    pub device_problem_code: Option<u32>,
    pub last_error_code: Option<u32>,
    pub last_error_step: Option<String>,
    pub memory_integrity: Option<bool>,
}

/// Structured status of the CPU package sensor. `cause` and `remedy` travel as the tag strings
/// of [`CpuTempCause`] and [`CpuSensorRemedy`], not as enums: an app that meets a tag it does
/// not know still decodes the snapshot and falls back to showing `detail`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CpuSensorStatus {
    pub state: CpuSensorState,
    /// [`CpuTempCause::tag`]; `None` while reading.
    pub cause: Option<String>,
    /// [`CpuSensorRemedy::tag`]; `None` when nothing the user can do helps.
    pub remedy: Option<String>,
    /// One sentence for the user.
    pub detail: String,
    pub facts: CpuSensorFacts,
    pub checked_unix_ms: UnixMs,
    /// When the agent probes again by itself; `None` when it does not.
    pub next_check_unix_ms: Option<UnixMs>,
}

impl CpuSensorStatus {
    /// The parsed `cause`; `None` when absent or not known to this build.
    pub fn cause(&self) -> Option<CpuTempCause> {
        let tag = self.cause.as_deref()?;
        CpuTempCause::parse(&format!("[{tag}]")).map(|(cause, _)| cause)
    }

    /// The parsed `remedy`; `None` when absent or not known to this build.
    pub fn remedy(&self) -> Option<CpuSensorRemedy> {
        CpuSensorRemedy::parse(self.remedy.as_deref()?)
    }
}

/// What the user can do about a [`CpuSensorStatus`]. Travels as [`Self::tag`] text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CpuSensorRemedy {
    InstallPawnIo,
    RepairPawnIo,
    EnableDevice { instance_id: String },
    RestartDevice { instance_id: String },
    StartDriver,
    RestartWindows,
    ReinstallArcaneUplink,
}

impl CpuSensorRemedy {
    pub fn tag(&self) -> String {
        match self {
            Self::InstallPawnIo => "install".into(),
            Self::RepairPawnIo => "repair".into(),
            Self::EnableDevice { instance_id } => format!("enable_device={instance_id}"),
            Self::RestartDevice { instance_id } => format!("restart_device={instance_id}"),
            Self::StartDriver => "start_driver".into(),
            Self::RestartWindows => "restart_windows".into(),
            Self::ReinstallArcaneUplink => "reinstall_app".into(),
        }
    }

    pub fn parse(tag: &str) -> Option<Self> {
        let (name, value) = match tag.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (tag, None),
        };
        Some(match (name, value) {
            ("install", None) => Self::InstallPawnIo,
            ("repair", None) => Self::RepairPawnIo,
            ("enable_device", Some(id)) if !id.is_empty() => Self::EnableDevice {
                instance_id: id.to_string(),
            },
            ("restart_device", Some(id)) if !id.is_empty() => Self::RestartDevice {
                instance_id: id.to_string(),
            },
            ("start_driver", None) => Self::StartDriver,
            ("restart_windows", None) => Self::RestartWindows,
            ("reinstall_app", None) => Self::ReinstallArcaneUplink,
            _ => return None,
        })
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

/// Why no disk health can be read at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SmartProblem {
    /// The disk health helper's socket is missing or closed to this agent: an
    /// older package, no systemd, the socket turned off, or an agent that is
    /// not the installed service.
    HelperMissing,
    /// `smartctl` (package `smartmontools`) is not installed.
    ToolMissing,
    /// The helper repeatedly ended without an answer. Also stands for causes
    /// this build does not know.
    #[serde(other)]
    HelperFailed,
}

/// The disk that decided a volume's [`SmartHealth`]: a volume on several
/// disks shows the worst one.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SmartDetail {
    /// Kernel name, e.g. `sda`; `None` when no disk was found.
    pub disk: Option<String>,
    /// Set exactly when the health is [`SmartHealth::Unknown`].
    pub unknown: Option<SmartUnknownReason>,
}

/// Why a disk's health is [`SmartHealth::Unknown`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SmartUnknownReason {
    /// The first check has not finished.
    NotChecked,
    /// In standby at every check so far; a check never wakes a disk.
    Asleep,
    /// The disk could not be opened or did not identify itself.
    OpenFailed,
    /// The check timed out or failed.
    NoAnswer,
    /// The disk behind the volume was not found.
    NoDisk,
    VirtualDisk,
    UsbBridge,
    RaidController,
    /// The disk reports no health. Also stands for reasons this build does
    /// not know.
    #[serde(other)]
    Unsupported,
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
    /// Share of the whole machine in percent (0-100), the figure Task Manager
    /// shows; `cpu_pct` is per logical CPU and reaches 100 x logical CPUs.
    #[serde(default)]
    pub cpu_total_pct: Option<f64>,
    /// Windows service or systemd unit the process belongs to.
    #[serde(default)]
    pub service: Option<String>,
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

/// Resource pressure as `some avg10` percent values (the stored history series on every OS),
/// plus the full reading in `detail`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PressureStats {
    pub cpu_some_avg10: f64,
    pub memory_some_avg10: f64,
    pub io_some_avg10: f64,
    #[serde(default)]
    pub detail: Option<PressureDetail>,
}

/// Where a [`PressureDetail`] was measured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PressureSource {
    /// Linux system-wide PSI (`/proc/pressure/*`).
    LinuxSystem,
    /// Linux cgroup v2 PSI of the agent's own cgroup, where system-wide PSI is not exposed.
    LinuxCgroup,
    /// Windows counters combined into a PSI-like estimate.
    WindowsEstimate,
}

/// Full pressure reading for CPU, memory and I/O.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PressureDetail {
    pub source: PressureSource,
    pub cpu: PressureResource,
    pub memory: PressureResource,
    pub io: PressureResource,
    /// The raw Windows counters behind the estimate; `None` elsewhere.
    #[serde(default)]
    pub windows: Option<WindowsPressureFacts>,
}

/// Pressure of one resource: share of time tasks were stalled (`some`: at least one task,
/// `full`: all non-idle tasks) as percent averages, and the stall time in microseconds.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PressureResource {
    pub some: Option<PressureWindows>,
    /// `None` where the kernel does not define it (system-wide CPU) or the source has none.
    pub full: Option<PressureWindows>,
    pub some_total_us: Option<u64>,
    pub full_total_us: Option<u64>,
}

/// Percent of time stalled, averaged over the last 10, 60 and 300 seconds.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PressureWindows {
    pub avg10: f64,
    pub avg60: f64,
    pub avg300: f64,
}

/// Counters a Windows pressure estimate is built from.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowsPressureFacts {
    pub processor_queue_length: Option<f64>,
    pub logical_cpus: u32,
    pub page_reads_per_sec: Option<f64>,
    pub disk_read_latency_ms: Option<f64>,
    pub commit_used_bytes: Option<u64>,
    pub commit_limit_bytes: Option<u64>,
    pub available_bytes: Option<u64>,
    pub busiest_disk: Option<String>,
    pub busiest_disk_busy_pct: Option<f64>,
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
    /// Reads disk health (SMART) every 10 minutes. Linux only; ignored while
    /// [`ResourceCapabilities::smart_problem`] is set.
    pub smart_enabled: bool,
    /// Per-interface link speed in bits/s, keyed by interface id
    /// ([`InterfaceStats::name`]). Wins over the reported speed; see
    /// [`EffectiveLinkSpeed::resolve`]. An entry for an interface that is not
    /// currently present is kept, not pruned - it applies again when the
    /// interface returns. Checked by [`ResourceSettings::validate`].
    /// Appended; the struct-level `#[serde(default)]` decodes settings saved
    /// before it existed as "no overrides".
    pub link_speed_overrides: BTreeMap<String, u64>,
    /// Records which apps use CPU, memory and disk every 10 s for the History
    /// charts. Appended; settings saved before it existed decode as on.
    pub process_history_enabled: bool,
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
            process_history_enabled: true,
        }
    }
}

impl ResourceSettings {
    /// The override for interface `id`, if any.
    pub fn link_speed_override(&self, id: &str) -> Option<u64> {
        self.link_speed_overrides.get(id).copied()
    }

    /// These settings brought within the accepted bounds, for values stored
    /// before the bounds existed.
    pub fn clamped(mut self) -> Self {
        self.sample_interval_ms = self
            .sample_interval_ms
            .clamp(MIN_SAMPLE_INTERVAL_MS, MAX_SAMPLE_INTERVAL_MS);
        self.process_interval_ms = self.process_interval_ms.min(MAX_SAMPLE_INTERVAL_MS);
        self.top_n_processes = self.top_n_processes.min(MAX_PROCESS_LIMIT);
        self
    }

    /// Rejects settings a Configure caller must not be able to store: an
    /// interval above [`MAX_SAMPLE_INTERVAL_MS`], more than
    /// [`MAX_PROCESS_LIMIT`] top processes, more than
    /// [`MAX_LINK_SPEED_OVERRIDES`] overrides, an empty or over-long interface
    /// id, or a speed of `0` or above [`MAX_LINK_SPEED_OVERRIDE_BPS`]. Refused,
    /// never clamped - a silently altered speed would mislabel the utilisation
    /// it feeds.
    pub fn validate(&self) -> Result<(), String> {
        for (name, value, max) in [
            (
                "sample_interval_ms",
                self.sample_interval_ms,
                MAX_SAMPLE_INTERVAL_MS,
            ),
            (
                "process_interval_ms",
                self.process_interval_ms,
                MAX_SAMPLE_INTERVAL_MS,
            ),
            ("top_n_processes", self.top_n_processes, MAX_PROCESS_LIMIT),
        ] {
            if value > max {
                return Err(format!("{name} must be at most {max}"));
            }
        }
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

/// System memory split by what holds it, answered by
/// [`ReadCommand::MemoryBreakdown`]. Every figure is bytes; `None` means this
/// OS, or the service's privileges, do not expose it. The figures overlap
/// (the compressed store is kernel memory, for one), so they are not meant to
/// be summed: [`memory_allocation::allocate`] turns them into categories that
/// add up to `total`. Appended; the struct-level `#[serde(default)]` lets a
/// later field decode from an older service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MemoryBreakdown {
    /// Physical memory the OS manages, which is slightly less than installed.
    pub total: u64,
    /// Pages holding nothing: Windows free and zeroed lists, Linux `MemFree`.
    pub free: Option<u64>,
    /// Anonymous process memory where the OS reports it as one figure.
    pub apps_private: Option<u64>,
    /// Clean cached pages that can be reused without I/O: Windows standby
    /// lists, Linux page cache without shared memory.
    pub cache_standby: Option<u64>,
    /// Dirty pages waiting to be written out (Windows modified lists).
    pub modified: Option<u64>,
    /// The compressed store. On Windows this is the Memory Compression
    /// process's working set, which the allocation already counts as Kernel.
    pub compressed: Option<u64>,
    pub kernel_paged: Option<u64>,
    pub kernel_nonpaged: Option<u64>,
    /// Kernel memory outside the pools: slab, kernel stacks, page tables and
    /// vmalloc on Linux.
    pub kernel_other: Option<u64>,
    /// Shared memory (Linux `Shmem`). Informational.
    pub shared: Option<u64>,
    /// Memory reserved for huge pages. Informational.
    pub hugepages: Option<u64>,
    pub sampled_unix_ms: UnixMs,
}

pub mod memory_allocation;

pub use memory_allocation::{allocate, MemoryAllocation, MemoryCategory, ProcessMemory};

impl PillarCommand for Command {
    const PILLAR: &'static str = PILLAR;
    type Response = Response;

    fn tier(&self) -> PermissionTier {
        match self {
            Command::Read(_) => PermissionTier::Read,
            Command::Configure(_) => PermissionTier::Configure,
        }
    }

    fn reply_limit(&self) -> ReplyLimit {
        match self {
            // Loads a driver or starts a helper before it can answer.
            Command::Read(ReadCommand::ProbeCpuSensor) => ReplyLimit::Long,
            _ => ReplyLimit::of_tier(self.tier()),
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
                cpu_total_pct: None,
                service: None,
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
            Command::Read(ReadCommand::ProbeCpuSensor),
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
            Response::CpuSensor(sensor_status()),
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
    fn disk_health_values_of_a_newer_agent_decode() {
        #[derive(Serialize)]
        enum Newer {
            SomethingNew,
        }
        let bytes = rmp_serde::to_vec_named(&Newer::SomethingNew).unwrap();
        assert_eq!(
            rmp_serde::from_slice::<SmartUnknownReason>(&bytes).unwrap(),
            SmartUnknownReason::Unsupported
        );
        assert_eq!(
            rmp_serde::from_slice::<SmartProblem>(&bytes).unwrap(),
            SmartProblem::HelperFailed
        );
        for reason in [SmartUnknownReason::Asleep, SmartUnknownReason::Unsupported] {
            let bytes = rmp_serde::to_vec_named(&reason).unwrap();
            assert_eq!(
                rmp_serde::from_slice::<SmartUnknownReason>(&bytes).unwrap(),
                reason
            );
        }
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
                code: None,
            },
            CpuTempCause::DeviceError {
                step: "open".into(),
                code: Some(2),
            },
            CpuTempCause::DeviceMissing,
            CpuTempCause::DeviceDisabled,
            CpuTempCause::DeviceProblem { code: 22 },
            CpuTempCause::DriverBlocked { code: 52 },
            CpuTempCause::RestartPending,
            CpuTempCause::AccessDenied,
            CpuTempCause::DriverOutdated {
                version: "2.0.1".into(),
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

    #[test]
    fn device_error_tags_keep_the_legacy_shape_and_carry_a_code() {
        let legacy = CpuTempCause::parse("[device_error=open] text").expect("legacy tag");
        assert_eq!(
            legacy.0,
            CpuTempCause::DeviceError {
                step: "open".into(),
                code: None
            }
        );
        let coded = CpuTempCause::parse("[device_error=open:2] text").expect("coded tag");
        assert_eq!(
            coded.0,
            CpuTempCause::DeviceError {
                step: "open".into(),
                code: Some(2)
            }
        );
        let spaced = CpuTempCause::parse("[device_error=module load:5] text").expect("tag");
        assert_eq!(
            spaced.0,
            CpuTempCause::DeviceError {
                step: "module load".into(),
                code: Some(5)
            }
        );
        assert_eq!(CpuTempCause::parse("[device_problem=x] text"), None);
    }

    #[test]
    fn only_a_pending_restart_tells_the_user_to_restart_windows() {
        let causes = [
            CpuTempCause::PawnioMissing,
            CpuTempCause::AgentNotPrivileged,
            CpuTempCause::ModuleMissing,
            CpuTempCause::ModuleMismatch,
            CpuTempCause::UnsupportedCpu,
            CpuTempCause::DriverNotRunning { exit_code: None },
            CpuTempCause::DeviceError {
                step: "open".into(),
                code: Some(5),
            },
            CpuTempCause::DeviceMissing,
            CpuTempCause::DeviceDisabled,
            CpuTempCause::DeviceProblem { code: 22 },
            CpuTempCause::DriverBlocked { code: 52 },
            CpuTempCause::AccessDenied,
            CpuTempCause::DriverOutdated {
                version: "1.0.0".into(),
            },
        ];
        for cause in causes {
            assert!(!cause.describe().contains("Restart Windows"), "{cause:?}");
        }
        assert!(CpuTempCause::RestartPending
            .describe()
            .contains("Restart Windows"));
        assert!(CpuTempCause::DeviceError {
            step: "open".into(),
            code: Some(5)
        }
        .describe()
        .contains("open"));
    }

    #[test]
    fn sensor_remedy_tags_round_trip_including_instance_ids() {
        let remedies = [
            CpuSensorRemedy::InstallPawnIo,
            CpuSensorRemedy::RepairPawnIo,
            CpuSensorRemedy::EnableDevice {
                instance_id: r"ROOT\SYSTEM\0002".into(),
            },
            CpuSensorRemedy::RestartDevice {
                instance_id: r"ROOT\SYSTEM\0002".into(),
            },
            CpuSensorRemedy::StartDriver,
            CpuSensorRemedy::RestartWindows,
            CpuSensorRemedy::ReinstallArcaneUplink,
        ];
        for remedy in remedies {
            assert_eq!(CpuSensorRemedy::parse(&remedy.tag()), Some(remedy));
        }
        assert_eq!(CpuSensorRemedy::parse("future_remedy"), None);
        assert_eq!(CpuSensorRemedy::parse("enable_device="), None);
    }

    fn sensor_status() -> CpuSensorStatus {
        CpuSensorStatus {
            state: CpuSensorState::Waiting,
            cause: Some(CpuTempCause::DeviceMissing.tag()),
            remedy: Some(
                CpuSensorRemedy::RestartDevice {
                    instance_id: r"ROOT\SYSTEM\0002".into(),
                }
                .tag(),
            ),
            detail: CpuTempCause::DeviceMissing.describe(),
            facts: CpuSensorFacts {
                driver_version: Some("2.0.1".into()),
                service_exit_code: Some(1077),
                device_present: Some(false),
                memory_integrity: Some(true),
                ..CpuSensorFacts::default()
            },
            checked_unix_ms: 1_700_000_000_000,
            next_check_unix_ms: Some(1_700_000_030_000),
        }
    }

    #[test]
    fn sensor_status_round_trips_and_exposes_typed_accessors() {
        let status = sensor_status();
        assert_round_trip(&status);
        assert_eq!(status.cause(), Some(CpuTempCause::DeviceMissing));
        assert_eq!(
            status.remedy(),
            Some(CpuSensorRemedy::RestartDevice {
                instance_id: r"ROOT\SYSTEM\0002".into()
            })
        );
        let unknown = CpuSensorStatus {
            cause: Some("future_cause".into()),
            remedy: Some("future_remedy".into()),
            ..status
        };
        assert_eq!(unknown.cause(), None);
        assert_eq!(unknown.remedy(), None);
        assert!(!unknown.detail.is_empty());
    }

    #[test]
    fn capabilities_without_newer_fields_decode_with_none() {
        #[derive(Serialize)]
        struct OldCapabilities {
            disk_io_available: bool,
            cpu_temps_requires: Option<String>,
        }
        let bytes = rmp_serde::to_vec_named(&OldCapabilities {
            disk_io_available: true,
            cpu_temps_requires: None,
        })
        .unwrap();
        let caps: ResourceCapabilities = rmp_serde::from_slice(&bytes).unwrap();
        assert!(caps.disk_io_available);
        assert_eq!(caps.cpu_sensor, None);
        assert_eq!(caps.pressure_requires, None);
    }

    #[test]
    fn pressure_without_detail_decodes_and_full_detail_round_trips() {
        #[derive(Serialize)]
        struct OldPressure {
            cpu_some_avg10: f64,
            memory_some_avg10: f64,
            io_some_avg10: f64,
        }
        let bytes = rmp_serde::to_vec_named(&OldPressure {
            cpu_some_avg10: 1.0,
            memory_some_avg10: 2.0,
            io_some_avg10: 3.0,
        })
        .unwrap();
        let old: PressureStats = rmp_serde::from_slice(&bytes).unwrap();
        assert_eq!(old.detail, None);
        assert_eq!(old.io_some_avg10, 3.0);

        let windows = PressureWindows {
            avg10: 1.0,
            avg60: 2.0,
            avg300: 3.0,
        };
        let resource = PressureResource {
            some: Some(windows),
            full: Some(windows),
            some_total_us: Some(10),
            full_total_us: Some(5),
        };
        assert_round_trip(&PressureStats {
            cpu_some_avg10: 1.0,
            memory_some_avg10: 2.0,
            io_some_avg10: 3.0,
            detail: Some(PressureDetail {
                source: PressureSource::WindowsEstimate,
                cpu: resource.clone(),
                memory: resource.clone(),
                io: PressureResource::default(),
                windows: Some(WindowsPressureFacts {
                    processor_queue_length: Some(1.5),
                    logical_cpus: 8,
                    page_reads_per_sec: Some(4.0),
                    disk_read_latency_ms: Some(2.0),
                    commit_used_bytes: Some(1),
                    commit_limit_bytes: Some(2),
                    available_bytes: Some(3),
                    busiest_disk: Some("C:".into()),
                    busiest_disk_busy_pct: Some(40.0),
                }),
            }),
        });
        assert_eq!(
            ResourceMetric::PressureMemoryFullAvg10.name(),
            "pressure.memory_full_avg10"
        );
        assert_eq!(ResourceMetric::PressureIoFullAvg10.unit(), "percent");
    }

    #[test]
    fn probing_the_cpu_sensor_is_a_read_command() {
        let request = Request::from_command(&Command::Read(ReadCommand::ProbeCpuSensor)).unwrap();
        assert_eq!(request.tier, PermissionTier::Read);
        assert_eq!(
            Command::Read(ReadCommand::ProbeCpuSensor).tier(),
            PermissionTier::Read
        );
    }

    #[test]
    fn process_fields_added_later_decode_from_older_payloads() {
        let process = serde_json::json!({
            "pid": 4,
            "start_time_ticks": 1,
            "name": "app",
            "exe_path": null,
            "app_identity_id": null,
            "cpu_pct": 1.0,
            "memory_bytes": 1,
            "disk_read_bps": null,
            "disk_write_bps": null,
            "gpu_pct": null,
        });
        let stats: ProcessStats = serde_json::from_value(process).unwrap();
        assert_eq!(stats.cpu_total_pct, None);
        assert_eq!(stats.service, None);

        let capabilities: ResourceCapabilities =
            serde_json::from_value(serde_json::json!({ "gpu_available": true })).unwrap();
        assert_eq!(capabilities.process_io, ProcessIoScope::Unavailable);
    }

    #[test]
    fn settings_saved_before_process_history_decode_as_recording() {
        let settings: ResourceSettings =
            serde_json::from_value(serde_json::json!({ "sample_interval_ms": 2_000 })).unwrap();
        assert!(settings.process_history_enabled);
        assert_eq!(settings.sample_interval_ms, 2_000);
    }

    #[test]
    fn process_history_commands_are_read_tier_and_round_trip() {
        let query = ProcessHistoryQuery {
            metric: UsageMetric::Io,
            range: TimeRange::new(0, 60_000),
            max_buckets: 100,
            top: 10,
        };
        let command = Command::Read(ReadCommand::ProcessHistory(query));
        assert_eq!(command.tier(), PermissionTier::Read);
        let request = Request::from_command(&command).unwrap();
        assert_eq!(request.tier, PermissionTier::Read);

        let history = ProcessHistory {
            metric: UsageMetric::Cpu,
            bucket_ms: 10_000,
            buckets: vec![0, 10_000],
            apps: vec![ProcessHistoryApp {
                key: "k".into(),
                label: "App".into(),
                kind: "future-kind".into(),
                exe_path: None,
                service: Some("svc".into()),
                average: 1.0,
                peak: 2.0,
                values: vec![Some(1.0), None],
            }],
            other: vec![Some(0.5), None],
            total: vec![Some(1.5), None],
            io_scope: ProcessIoScope::AllIo,
            recording: true,
        };
        let bytes = rmp_serde::to_vec_named(&Response::ProcessHistory(history.clone())).unwrap();
        let back: Response = rmp_serde::from_slice(&bytes).unwrap();
        assert_eq!(back, Response::ProcessHistory(history));
    }

    #[test]
    fn network_usage_metric_round_trips_and_old_variants_keep_their_names() {
        for (metric, name) in [
            (UsageMetric::Cpu, "Cpu"),
            (UsageMetric::Memory, "Memory"),
            (UsageMetric::Io, "Io"),
            (UsageMetric::Network, "Network"),
            (UsageMetric::Gpu, "Gpu"),
            (UsageMetric::GpuMemory, "GpuMemory"),
        ] {
            let bytes = rmp_serde::to_vec_named(&metric).unwrap();
            assert_eq!(
                rmp_serde::from_slice::<UsageMetric>(&bytes).unwrap(),
                metric
            );
            assert_eq!(serde_json::to_value(metric).unwrap(), name);
        }
    }

    #[test]
    fn process_history_limits_are_refused_not_clamped() {
        let ok = ProcessHistoryQuery {
            metric: UsageMetric::Cpu,
            range: TimeRange::new(0, 60_000),
            max_buckets: 1_000,
            top: 20,
        };
        assert!(ok.validate().is_ok());
        for bad in [
            ProcessHistoryQuery {
                max_buckets: 0,
                ..ok
            },
            ProcessHistoryQuery {
                max_buckets: 1_001,
                ..ok
            },
            ProcessHistoryQuery { top: 0, ..ok },
            ProcessHistoryQuery { top: 21, ..ok },
            ProcessHistoryQuery {
                range: TimeRange::new(10, 10),
                ..ok
            },
            ProcessHistoryQuery {
                range: TimeRange::new(10, 5),
                ..ok
            },
            ProcessHistoryQuery {
                range: TimeRange::new(0, MAX_PROCESS_HISTORY_RANGE_MS + 1),
                ..ok
            },
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
    }
}
