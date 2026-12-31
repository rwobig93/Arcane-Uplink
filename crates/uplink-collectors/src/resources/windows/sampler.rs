//! [`WindowsResourceSampler`]: sysinfo covers CPU/memory/disk/network/
//! process/uptime; PDH plus DXGI (via [`super::gpu::GpuSource`]) cover the
//! GPU, which sysinfo cannot see at all.
//! CPU temperatures come from [`super::thermal_zone::ThermalZoneSource`]
//! (ACPI thermal zones via PDH, no driver) and drive temperatures from
//! [`super::drive_temp::DriveTemperatureSource`]; the privileged agent adds the CPU package
//! temperature through [`super::cpu_die_temp::CpuDieTemperature`] (PawnIO, when installed).
//! `System::load_average` is a Unix concept and
//! is always `None` on Windows (see [`ResourceCapabilities::load_average_available`]).

use std::collections::HashMap;
use std::time::Instant;

use sysinfo::{
    CpuRefreshKind, DiskRefreshKind, Disks, MemoryRefreshKind, Networks, ProcessRefreshKind,
    ProcessesToUpdate, RefreshKind, System,
};
use uplink_core::collector::PrivilegeMode;
use uplink_core::time::now_unix_ms;
use uplink_proto::resources::{
    CpuSensorStatus, CpuStats, CpuTempCause, DiskStats, GpuStats, InterfaceStats, MemoryStats,
    ProcessIoScope, ProcessSort, ProcessStats, ResourceCapabilities, ResourceSettings,
    ResourceSnapshot, SystemStats, TemperatureKind, TemperatureReading,
};

use super::battery_temp::BatteryTemperatureSource;
use super::cpu_die_temp::{unbuilt_status, CpuDieTemperature, OpenError};
use super::drive_temp::DriveTemperatureSource;
use super::gpu::{GpuSource, PdhGpuSource};
use super::net_link::IpHelperLinkSource;
use super::pdh::{
    logical_disk_instance, CpuFrequencySource, DiskBusySource, PdhCpuFrequencySource,
    PdhDiskBusySource,
};
use super::pressure::{WindowsPressure, UNAVAILABLE_REASON as PRESSURE_UNAVAILABLE_REASON};
use super::process_table::{LiveProcessContext, ProcessUsageSource};
use super::smbios::SmbiosTable;
use super::thermal_zone::{unavailable_reason, ThermalZoneSource};
use crate::error::SourceError;
use crate::resources::common::virt::VirtualMachine;
use crate::resources::common::{
    CounterRates, GpuTotals, GpuWindow, LinkRefresher, ProcessGpu, ProcessUsageTick,
    ResourceSampler,
};
use crate::service::{BuildError, PillarBuildContext};

/// Disk/network cumulative-counter keys: `(instance name, "r"|"w"/"rx"|"tx")`.
type CounterKey = (String, &'static str);

pub struct WindowsResourceSampler {
    system: System,
    disks: Disks,
    networks: Networks,
    disk_rates: CounterRates<CounterKey>,
    net_rates: CounterRates<CounterKey>,
    gpu: Option<Box<dyn GpuSource>>,
    cpu_freq: Option<Box<dyn CpuFrequencySource>>,
    disk_busy: Option<Box<dyn DiskBusySource>>,
    /// Waiting estimates; `None` when the queue-length counter cannot be opened.
    pressure: Option<WindowsPressure>,
    temps: Option<ThermalZoneSource>,
    drive_temps: Option<DriveTemperatureSource>,
    battery_temps: Option<BatteryTemperatureSource>,
    /// CPU package sensor through PawnIO; only the privileged agent on
    /// physical hardware builds it.
    cpu_die: Option<CpuDieTemperature>,
    /// Why `cpu_die` was not built, when the user could change that.
    die_skipped: Option<CpuTempCause>,
    /// Link speed + primary interface, re-read on a slow cadence.
    links: LinkRefresher,
    /// `%SystemDrive%` as a [`logical_disk_instance`] key, resolved once.
    system_drive: Option<String>,
    /// Static hardware facts, resolved once at construction.
    physical_cores: Option<u32>,
    memory_speed_mts: Option<u32>,
    /// Per-process usage ticks and the live table's service/I/O context.
    process_usage: ProcessUsageSource,
    /// GPU readings of the snapshot samples since the last usage tick, so the usage tick never
    /// opens a PDH query of its own.
    gpu_window: GpuWindow,
}

impl WindowsResourceSampler {
    pub fn new(ctx: &PillarBuildContext) -> Result<Self, BuildError> {
        let refresh = RefreshKind::nothing()
            .with_cpu(CpuRefreshKind::everything())
            .with_memory(MemoryRefreshKind::everything());
        // PDH is optional: no GPU counters registered (older Windows,
        // policy-restricted) just means `gpu_available: false`, never a
        // hard build failure.
        let gpu = PdhGpuSource::open()
            .map_err(|err| tracing::warn!(error = %err, "GPU counters unavailable"))
            .ok()
            .map(|source| Box::new(source) as Box<dyn GpuSource>);
        // Same reasoning as GPU: a locked-down registry or an unreadable PDH
        // counter set is a capability the sampler degrades from, never a
        // hard build failure - `sample()` falls back to sysinfo's
        // `Cpu::frequency()` for every tick when this is `None`.
        let cpu_freq = PdhCpuFrequencySource::open()
            .map_err(|err| tracing::warn!(error = %err, "CPU frequency counter unavailable"))
            .ok()
            .map(|source| Box::new(source) as Box<dyn CpuFrequencySource>);
        // Same reasoning again: the `\LogicalDisk(*)\% Idle Time` counter set
        // can be absent or disabled, which costs disk busy-percent for the
        // life of the process and nothing else.
        let disk_busy = PdhDiskBusySource::open()
            .map_err(|err| tracing::warn!(error = %err, "disk busy counter unavailable"))
            .ok()
            .map(|source| Box::new(source) as Box<dyn DiskBusySource>);
        let pressure = WindowsPressure::open()
            .map_err(|err| tracing::warn!(error = %err, "pressure counters unavailable"))
            .ok();
        // Same reasoning: a missing thermal-zone counter set only costs the
        // CPU temperature series.
        let temps = ThermalZoneSource::open().ok();
        let drive_temps = DriveTemperatureSource::open().ok();
        let battery_temps = BatteryTemperatureSource::open().ok();
        let smbios = SmbiosTable::read().ok();
        let virtual_machine = smbios
            .as_ref()
            .and_then(SmbiosTable::system_identity)
            .and_then(|identity| {
                VirtualMachine::detect(
                    identity.manufacturer.as_deref().unwrap_or_default(),
                    identity.product.as_deref().unwrap_or_default(),
                )
            });
        // PawnIO's device admits only SYSTEM and Administrators, and a VM
        // never exposes the thermal MSRs, so nothing else ever probes it.
        let privileged = ctx.privilege_mode == PrivilegeMode::Privileged;
        let cpu_die = (privileged && virtual_machine.is_none())
            .then(|| CpuDieTemperature::new(virtual_machine));
        let die_skipped =
            (!privileged && virtual_machine.is_none()).then_some(CpuTempCause::AgentNotPrivileged);
        match (&die_skipped, virtual_machine) {
            (Some(_), _) => {
                tracing::info!("CPU package sensor skipped: the agent is not running privileged")
            }
            (None, Some(vm)) => {
                tracing::info!(%vm, "CPU package sensor skipped: this PC is a virtual machine")
            }
            (None, None) => {}
        }
        Ok(Self {
            system: System::new_with_specifics(refresh),
            disks: Disks::new(),
            networks: Networks::new(),
            disk_rates: CounterRates::new(),
            net_rates: CounterRates::new(),
            gpu,
            cpu_freq,
            disk_busy,
            pressure,
            temps,
            drive_temps,
            battery_temps,
            cpu_die,
            die_skipped,
            links: LinkRefresher::new(Box::new(IpHelperLinkSource::new())),
            system_drive: system_drive(),
            physical_cores: System::physical_core_count().and_then(|n| u32::try_from(n).ok()),
            memory_speed_mts: smbios.and_then(|table| table.memory_speed_mts()),
            process_usage: ProcessUsageSource::new(),
            gpu_window: GpuWindow::default(),
        })
    }

    /// This tick's disk busy percent per [`logical_disk_instance`] key. An
    /// absent source or a failed read means unknown for every disk (an empty
    /// map, which leaves each `busy_pct` as `None`), never `0` - a zero here
    /// would render as a genuinely idle disk.
    fn disk_busy_pct(&mut self) -> HashMap<String, f64> {
        let Some(source) = &mut self.disk_busy else {
            return HashMap::new();
        };
        match source.sample() {
            Ok(busy) => busy,
            Err(err) => {
                tracing::debug!(
                    error = %err,
                    "disk busy PDH sample failed; reporting unknown"
                );
                HashMap::new()
            }
        }
    }

    /// `frequency_mhz` for this tick: the PDH-derived, Turbo-Boost-tracking
    /// reading when available, falling back to sysinfo's static
    /// `Cpu::frequency()` (first core) whenever the PDH source is absent, its
    /// counter has nothing yet, or the read fails outright. Never `0` or a
    /// fabricated number - unavailable is `None`.
    fn frequency_mhz(&mut self) -> Option<u64> {
        let sysinfo_fallback = self.system.cpus().first().map(|c| c.frequency());
        let Some(source) = &mut self.cpu_freq else {
            return sysinfo_fallback;
        };
        match source.sample() {
            Ok(Some(mhz)) => Some(mhz),
            Ok(None) => sysinfo_fallback,
            Err(err) => {
                tracing::debug!(
                    error = %err,
                    "CPU frequency PDH sample failed; falling back to sysinfo"
                );
                sysinfo_fallback
            }
        }
    }

    /// The CPU package sensor's status; a sensor that was never built (not privileged, virtual
    /// machine) reports why.
    fn cpu_sensor_status(&self) -> Option<CpuSensorStatus> {
        Some(match &self.cpu_die {
            Some(die) => die.status(Instant::now()),
            None => unbuilt_status(self.die_skipped.as_ref()),
        })
    }

    fn capabilities(&self) -> ResourceCapabilities {
        let temps_available = self
            .temps
            .as_ref()
            .is_some_and(|temps| temps.temperatures_available());
        // `gpu_available` answers "does this machine have an adapter?", not
        // "did this tick read cleanly?". It is keyed on the remembered
        // adapter list, which survives a failed tick, so it stays truthful
        // alongside the unknown-valued `gpus` entries that failed tick emits.
        // A PDH session with no adapter behind it reports `false` and an
        // empty list - the two agree in both directions.
        let gpu_adapters = self
            .gpu
            .as_ref()
            .is_some_and(|gpu| gpu.has_known_adapters());
        ResourceCapabilities {
            cpu_frequency_available: true,
            disk_io_available: true,
            gpu_available: gpu_adapters,
            per_process_gpu_available: gpu_adapters,
            pressure_available: self.pressure.is_some(),
            load_average_available: false,
            temperatures_available: temps_available,
            smart_available: false,
            cpu_temps_requires: unavailable_reason(temps_available),
            cpu_temps_action_url: None,
            process_io: ProcessIoScope::AllIo,
            cpu_sensor: None,
            pressure_requires: self
                .pressure
                .is_none()
                .then(|| PRESSURE_UNAVAILABLE_REASON.to_owned()),
            ..ResourceCapabilities::default()
        }
    }
}

/// Availability follows what this tick actually read from any source; the
/// "no CPU temperature" reason stays until a CPU or board reading exists, so
/// drive or battery readings alone never silence it. A `cause` replaces the
/// generic reason with a tagged one the app turns into a specific line and action.
fn apply_temperature_readings(
    capabilities: &mut ResourceCapabilities,
    readings: &[TemperatureReading],
    cause: Option<&CpuTempCause>,
) {
    capabilities.temperatures_available |= !readings.is_empty();
    let has_cpu_or_board = readings
        .iter()
        .any(|r| matches!(r.kind, TemperatureKind::Cpu | TemperatureKind::Board));
    capabilities.cpu_temps_requires = unavailable_reason(has_cpu_or_board)
        .map(|reason| cause.map_or(reason, CpuTempCause::reason));
}

impl ResourceSampler for WindowsResourceSampler {
    fn capabilities(&self) -> ResourceCapabilities {
        WindowsResourceSampler::capabilities(self)
    }

    fn sample(
        &mut self,
        settings: &ResourceSettings,
        gather_processes: bool,
    ) -> Result<ResourceSnapshot, SourceError> {
        self.system.refresh_cpu_all();
        self.system.refresh_memory();
        refresh_disks(&mut self.disks, DiskRefreshKind::everything());
        self.networks.refresh(true);
        if gather_processes {
            self.system.refresh_processes_specifics(
                ProcessesToUpdate::All,
                true,
                ProcessRefreshKind::everything(),
            );
        }

        let ts = now_unix_ms();
        let frequency_mhz = self.frequency_mhz();

        let cpu = CpuStats {
            total_pct: self.system.global_cpu_usage() as f64,
            per_core_pct: self
                .system
                .cpus()
                .iter()
                .map(|c| c.cpu_usage() as f64)
                .collect(),
            frequency_mhz,
            physical_cores: self.physical_cores,
        };

        let memory = MemoryStats {
            total_bytes: self.system.total_memory(),
            used_bytes: self.system.used_memory(),
            available_bytes: self.system.available_memory(),
            swap_total_bytes: self.system.total_swap(),
            swap_used_bytes: self.system.used_swap(),
            speed_mts: self.memory_speed_mts,
        };

        // One PDH read for the whole tick, keyed by drive letter; correlated
        // onto each sysinfo volume below.
        let logical_cpus = u32::try_from(self.system.cpus().len()).unwrap_or(u32::MAX);
        let pressure = self
            .pressure
            .as_mut()
            .and_then(|pressure| pressure.sample(ts, logical_cpus));
        let disk_busy = self.disk_busy_pct();
        let mut disks = Vec::new();
        for disk in self.disks.list() {
            let usage = disk.usage();
            // Rates and stored series are keyed by mount point: the volume
            // label can be empty or shared, the drive letter cannot.
            let mount_point = disk.mount_point().to_string_lossy().to_string();
            let read_bps =
                self.disk_rates
                    .update((mount_point.clone(), "r"), usage.total_read_bytes, ts);
            let write_bps =
                self.disk_rates
                    .update((mount_point.clone(), "w"), usage.total_written_bytes, ts);
            let label = disk.name().to_string_lossy().to_string();
            let name = if label.is_empty() {
                mount_point.clone()
            } else {
                label
            };
            // PDH correlates on the mount point too: sysinfo's Windows disk
            // name is the volume label, which PDH knows nothing about.
            let busy_pct = logical_disk_instance(&mount_point)
                .and_then(|instance| disk_busy.get(&instance).copied());
            disks.push(DiskStats {
                mount_point: Some(mount_point),
                total_bytes: disk.total_space(),
                used_bytes: disk.total_space().saturating_sub(disk.available_space()),
                read_bps,
                write_bps,
                smart: None,
                busy_pct,
                is_system: false,
                name,
            });
        }
        mark_system_disk(&mut disks, self.system_drive.as_deref());
        {
            let live: std::collections::HashSet<_> =
                disks.iter().filter_map(|d| d.mount_point.clone()).collect();
            self.disk_rates.retain(|(mount, _)| live.contains(mount));
        }

        let mut interfaces = Vec::new();
        for (name, data) in &self.networks {
            let rx_bps = self
                .net_rates
                .update((name.clone(), "rx"), data.total_received(), ts);
            let tx_bps = self
                .net_rates
                .update((name.clone(), "tx"), data.total_transmitted(), ts);
            interfaces.push(InterfaceStats {
                name: name.clone(),
                rx_bps,
                tx_bps,
                rx_total_bytes: data.total_received(),
                tx_total_bytes: data.total_transmitted(),
                link_speed_bps: None,
                is_primary: false,
                effective_link_speed: None,
            });
        }
        self.links.apply(&mut interfaces, settings, Instant::now());
        {
            let live: std::collections::HashSet<_> =
                interfaces.iter().map(|i| i.name.clone()).collect();
            self.net_rates.retain(|(name, _)| live.contains(name));
        }

        // A failed GPU read is unknown, not "no GPU". `unwrap_or_default()`
        // here used to substitute an empty `Vec<GpuStats>` for the tick while
        // `capabilities.gpu_available` still said `true`, so the widget -
        // which reads `gpus[0]` - lost its tile for that tick and the metric
        // looked like it reset. Every known adapter stays listed with `None`
        // metrics instead, which the UI already renders as "-".
        let (gpus, per_process_gpu) = match &mut self.gpu {
            Some(gpu) => match gpu.sample() {
                Ok(sampled) => {
                    self.gpu_window.record(
                        gpu_totals(&sampled.0),
                        sampled.1.iter().map(|(pid, gpu)| {
                            (
                                *pid,
                                ProcessGpu {
                                    gpu_pct: gpu.gpu_pct,
                                    memory_bytes: gpu.memory_bytes,
                                },
                            )
                        }),
                    );
                    sampled
                }
                Err(err) => {
                    tracing::debug!(error = %err, "GPU sample failed; reporting unknown");
                    (gpu.unknown_snapshot(), HashMap::new())
                }
            },
            None => (Vec::new(), HashMap::new()),
        };

        // The CPU package reading leads so it is the first CPU-kind reading;
        // every source yields nothing rather than an error when unavailable.
        let mut temperatures: Vec<TemperatureReading> = self
            .cpu_die
            .as_mut()
            .and_then(|die| die.sample(Instant::now()))
            .into_iter()
            .collect();
        if let Some(zones) = self.temps.as_mut() {
            temperatures.extend(zones.sample());
        }
        if let Some(drives) = self.drive_temps.as_mut() {
            temperatures.extend(drives.sample());
        }
        if let Some(batteries) = self.battery_temps.as_mut() {
            temperatures.extend(batteries.sample());
        }
        let mut capabilities = self.capabilities();
        let cause = self
            .cpu_die
            .as_ref()
            .and_then(CpuDieTemperature::cause)
            .and_then(OpenError::cause)
            .or_else(|| self.die_skipped.clone());
        apply_temperature_readings(&mut capabilities, &temperatures, cause.as_ref());
        capabilities.cpu_sensor = self.cpu_sensor_status();

        let processes = if gather_processes {
            let top_n = settings.top_n_processes.max(1) as usize;
            let live = self.process_usage.live_context(self.system.cpus().len());
            let mut processes: Vec<ProcessStats> = self
                .system
                .processes()
                .values()
                .map(|p| to_process_stats(p, &per_process_gpu, &live))
                .collect();
            sort_processes(&mut processes, ProcessSort::Cpu);
            processes.truncate(top_n);
            processes
        } else {
            Vec::new()
        };

        Ok(ResourceSnapshot {
            ts_unix_ms: ts,
            cpu,
            memory,
            disks,
            interfaces,
            gpus,
            top_processes: processes,
            system: SystemStats {
                uptime_secs: System::uptime(),
                load_average: None,
            },
            pressure,
            temperatures,
            capabilities,
        })
    }

    fn probe_cpu_sensor(&mut self) -> Option<CpuSensorStatus> {
        if let Some(die) = self.cpu_die.as_mut() {
            die.force_probe(Instant::now());
        }
        self.cpu_sensor_status()
    }

    fn processes(
        &mut self,
        sort: ProcessSort,
        limit: u32,
    ) -> Result<Vec<ProcessStats>, SourceError> {
        self.system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::everything(),
        );
        let empty = HashMap::new();
        let live = self.process_usage.live_context(self.system.cpus().len());
        let mut processes: Vec<ProcessStats> = self
            .system
            .processes()
            .values()
            .map(|p| to_process_stats(p, &empty, &live))
            .collect();
        sort_processes(&mut processes, sort);
        processes.truncate(limit as usize);
        Ok(processes)
    }

    fn process_usage(&mut self) -> Result<Option<ProcessUsageTick>, SourceError> {
        self.system.refresh_memory();
        let logical_cpus = u32::try_from(self.system.cpus().len()).unwrap_or(u32::MAX);
        let mut tick = self
            .process_usage
            .tick(logical_cpus, self.system.used_memory())?;
        if let Some(average) = self.gpu_window.take() {
            average.apply(&mut tick.rows);
            tick.gpu = Some(average.totals);
        }
        Ok(Some(tick))
    }
}

/// Machine-wide GPU figures of one sample: the busiest adapter's utilisation and the dedicated
/// memory summed over every adapter. Adapters that did not report are left out, and a figure
/// no adapter reported stays unknown.
fn gpu_totals(gpus: &[GpuStats]) -> GpuTotals {
    GpuTotals {
        util_pct: gpus.iter().filter_map(|gpu| gpu.util_pct).reduce(f64::max),
        memory_bytes: gpus
            .iter()
            .filter_map(|gpu| gpu.memory_used_bytes)
            .reduce(u64::saturating_add),
    }
}

fn to_process_stats(
    process: &sysinfo::Process,
    gpu: &HashMap<u32, super::gpu::ProcessGpuUsage>,
    live: &LiveProcessContext,
) -> ProcessStats {
    let pid = process.pid().as_u32();
    let gpu_usage = gpu.get(&pid).copied().unwrap_or_default();
    let mut stats = ProcessStats {
        pid,
        start_time_ticks: process.start_time(),
        name: process.name().to_string_lossy().to_string(),
        exe_path: process.exe().map(|path| path.to_string_lossy().to_string()),
        app_identity_id: None,
        cpu_pct: process.cpu_usage() as f64,
        memory_bytes: process.memory(),
        disk_read_bps: None,
        disk_write_bps: None,
        gpu_pct: gpu_usage.gpu_pct,
        ppid: process.parent().map(|parent| parent.as_u32()),
        cpu_total_pct: None,
        service: None,
    };
    live.apply(process, &mut stats);
    stats
}

fn sort_processes(processes: &mut [ProcessStats], sort: ProcessSort) {
    let key = |p: &ProcessStats| -> f64 {
        match sort {
            ProcessSort::Cpu => p.cpu_pct,
            ProcessSort::Memory => p.memory_bytes as f64,
            ProcessSort::DiskIo => p.disk_read_bps.unwrap_or(0.0) + p.disk_write_bps.unwrap_or(0.0),
            ProcessSort::Gpu => p.gpu_pct.unwrap_or(0.0),
        }
    };
    processes.sort_by(|a, b| {
        key(b)
            .partial_cmp(&key(a))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
}

/// `%SystemDrive%` (e.g. `C:`) as a [`logical_disk_instance`] key, falling
/// back to the drive of `%SystemRoot%`/`%windir%`. Both are set for services
/// running as LocalSystem too. `None` leaves every disk non-system.
fn system_drive() -> Option<String> {
    ["SystemDrive", "SystemRoot", "windir"]
        .iter()
        .find_map(|var| system_drive_from(&std::env::var(var).ok()?))
}

/// The drive-letter prefix of `path` (`C:\Windows` -> `C:`).
fn system_drive_from(path: &str) -> Option<String> {
    logical_disk_instance(path.get(..2)?)
}

/// Marks the disk mounted at `system_drive` as the system disk. Only the
/// first match, so a volume sysinfo lists twice cannot yield two.
fn mark_system_disk(disks: &mut [DiskStats], system_drive: Option<&str>) {
    let Some(drive) = system_drive else {
        return;
    };
    if let Some(disk) = disks.iter_mut().find(|disk| {
        disk.mount_point
            .as_deref()
            .and_then(logical_disk_instance)
            .as_deref()
            == Some(drive)
    }) {
        disk.is_system = true;
    }
}

/// The sampler's disk refresh, also timed by the CPU-cost benchmark.
fn refresh_disks(disks: &mut Disks, kind: DiskRefreshKind) {
    disks.refresh_specifics(true, kind);
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use uplink_proto::resources::{EffectiveLinkSpeed, GpuStats, LinkSpeedSource};

    use super::super::gpu::ProcessGpuUsage;
    use super::*;
    use crate::resources::common::{LinkTable, LinkTableSource};

    fn sampler() -> WindowsResourceSampler {
        sampler_with_gpu(None)
    }

    fn sampler_with_gpu(gpu: Option<Box<dyn GpuSource>>) -> WindowsResourceSampler {
        sampler_with(gpu, None, None)
    }

    fn sampler_with_disk_busy(disk_busy: Box<dyn DiskBusySource>) -> WindowsResourceSampler {
        sampler_with(None, None, Some(disk_busy))
    }

    fn sampler_with(
        gpu: Option<Box<dyn GpuSource>>,
        cpu_freq: Option<Box<dyn CpuFrequencySource>>,
        disk_busy: Option<Box<dyn DiskBusySource>>,
    ) -> WindowsResourceSampler {
        WindowsResourceSampler {
            system: System::new(),
            disks: Disks::new(),
            networks: Networks::new(),
            disk_rates: CounterRates::new(),
            net_rates: CounterRates::new(),
            gpu,
            cpu_freq,
            disk_busy,
            pressure: None,
            temps: None,
            drive_temps: None,
            battery_temps: None,
            die_skipped: None,
            cpu_die: None,
            links: LinkRefresher::new(Box::new(FakeLinkSource(LinkTable::default()))),
            system_drive: system_drive(),
            physical_cores: None,
            memory_speed_mts: None,
            process_usage: ProcessUsageSource::new(),
            gpu_window: GpuWindow::default(),
        }
    }

    /// A scripted link table - drives the sampler's link stamping without
    /// touching the host's interface and route tables.
    struct FakeLinkSource(LinkTable);

    impl LinkTableSource for FakeLinkSource {
        fn read(&mut self) -> Result<LinkTable, SourceError> {
            Ok(self.0.clone())
        }
    }

    fn disk(mount_point: &str) -> DiskStats {
        DiskStats {
            name: String::new(),
            mount_point: Some(mount_point.into()),
            total_bytes: 1,
            used_bytes: 0,
            read_bps: None,
            write_bps: None,
            smart: None,
            busy_pct: None,
            is_system: false,
        }
    }

    #[test]
    fn system_drive_is_the_drive_prefix_of_the_variable() {
        assert_eq!(system_drive_from("C:").as_deref(), Some("C:"));
        assert_eq!(system_drive_from("d:\\Windows").as_deref(), Some("D:"));
        assert_eq!(system_drive_from("\\\\?\\Volume"), None);
        assert_eq!(system_drive_from(""), None);
    }

    #[test]
    fn exactly_one_disk_is_marked_system_even_if_listed_twice() {
        let mut disks = vec![disk("D:\\"), disk("C:\\"), disk("C:\\"), disk("E:\\mnt")];
        mark_system_disk(&mut disks, Some("C:"));
        let marked: Vec<_> = disks.iter().map(|d| d.is_system).collect();
        assert_eq!(marked, vec![false, true, false, false]);

        let mut none = vec![disk("D:\\")];
        mark_system_disk(&mut none, None);
        assert!(!none[0].is_system);
    }

    /// On the running machine: the real volume list has exactly one system
    /// disk, and it is the `%SystemDrive%` volume.
    #[test]
    fn the_running_machine_reports_exactly_one_system_disk() {
        let snapshot = sampler()
            .sample(&ResourceSettings::default(), false)
            .expect("snapshot");
        let system: Vec<_> = snapshot.disks.iter().filter(|d| d.is_system).collect();
        assert_eq!(system.len(), 1, "{:?}", snapshot.disks);
        assert_eq!(
            system[0]
                .mount_point
                .as_deref()
                .and_then(logical_disk_instance),
            system_drive()
        );
    }

    /// Live check, end to end through the real sampler: the
    /// default-route interface is listed by sysinfo, marked primary, carries
    /// a reported link speed, and its utilisation becomes the
    /// `network.util_pct` overview series once rates exist.
    ///
    /// `#[ignore]`d - it depends on the host having a default route. Run with
    /// `cargo test -p uplink-collectors --lib -- --ignored live_primary`.
    #[test]
    #[ignore = "depends on the host's live network state; run with --ignored"]
    fn live_primary_interface_feeds_the_network_utilisation_series() {
        let ctx = PillarBuildContext::in_memory(uplink_core::collector::PrivilegeMode::Degraded);
        let mut sampler = WindowsResourceSampler::new(&ctx).expect("sampler");
        let settings = ResourceSettings::default();
        sampler.sample(&settings, false).expect("snapshot");
        std::thread::sleep(std::time::Duration::from_millis(500));
        let snapshot = sampler.sample(&settings, false).expect("snapshot");

        let primary: Vec<_> = snapshot
            .interfaces
            .iter()
            .filter(|i| i.is_primary)
            .collect();
        assert_eq!(primary.len(), 1, "{:?}", snapshot.interfaces);
        let samples = crate::resources::common::metric_samples(&snapshot);
        let util: Vec<_> = samples
            .iter()
            .filter(|s| s.key.series_name() == "resources.network.util_pct")
            .collect();
        eprintln!(
            "live primary: {:?} reported {:?} effective {:?} util {:?}",
            primary[0].name,
            primary[0].link_speed_bps,
            primary[0].effective_link_speed,
            util.first().map(|s| s.value)
        );
        assert!(primary[0].link_speed_bps.is_some());
        assert_eq!(util.len(), 1);
        assert!((0.0..=100.0).contains(&util[0].value));
    }

    /// The link table reaches the snapshot: the primary interface is marked
    /// and a saved override wins over the reported speed.
    #[test]
    fn link_table_and_overrides_reach_the_snapshot_interfaces() {
        let mut probe = sampler();
        let names: Vec<String> = probe
            .sample(&ResourceSettings::default(), false)
            .expect("snapshot")
            .interfaces
            .into_iter()
            .map(|i| i.name)
            .collect();
        let Some(first) = names.first().cloned() else {
            eprintln!("no interfaces listed by sysinfo; nothing to stamp");
            return;
        };
        let mut sampler = sampler();
        sampler.links = LinkRefresher::new(Box::new(FakeLinkSource(LinkTable {
            speeds: HashMap::from([(first.clone(), Some(1_000_000_000))]),
            primary: Some(first.clone()),
        })));
        let settings = ResourceSettings {
            link_speed_overrides: std::collections::BTreeMap::from([(
                first.clone(),
                2_500_000_000,
            )]),
            ..ResourceSettings::default()
        };

        let snapshot = sampler.sample(&settings, false).expect("snapshot");

        let primary: Vec<_> = snapshot
            .interfaces
            .iter()
            .filter(|i| i.is_primary)
            .collect();
        assert_eq!(primary.len(), 1);
        assert_eq!(primary[0].name, first);
        assert_eq!(primary[0].link_speed_bps, Some(1_000_000_000));
        assert_eq!(
            primary[0].effective_link_speed,
            Some(EffectiveLinkSpeed {
                bps: 2_500_000_000,
                source: LinkSpeedSource::Override
            })
        );
        assert!(snapshot
            .interfaces
            .iter()
            .all(|i| i.effective_link_speed.is_some()));
    }

    /// A scripted GPU source. `result` is what [`GpuSource::sample`] returns,
    /// so a test can drive the failure path - the transient PDH errors (a
    /// counter with no data yet, an instance vanishing between the wildcard
    /// resync and the read) that used to blank the widget tile - without a
    /// live PDH session or a GPU.
    struct FakeGpuSource {
        adapters: Vec<GpuStats>,
        result: Result<(Vec<GpuStats>, HashMap<u32, ProcessGpuUsage>), SourceError>,
    }

    fn adapter(name: &str) -> GpuStats {
        GpuStats {
            index: 0,
            name: name.to_string(),
            util_pct: None,
            memory_used_bytes: None,
            memory_total_bytes: None,
            temperature_c: None,
        }
    }

    impl FakeGpuSource {
        fn failing_with_one_adapter() -> Self {
            Self {
                adapters: vec![adapter("NVIDIA GeForce RTX 5090")],
                result: Err(pdh_error()),
            }
        }

        fn failing_with_no_adapters() -> Self {
            Self {
                adapters: Vec::new(),
                result: Err(pdh_error()),
            }
        }

        fn reporting(gpus: Vec<GpuStats>, per_process: HashMap<u32, ProcessGpuUsage>) -> Self {
            Self {
                adapters: gpus.clone(),
                result: Ok((gpus, per_process)),
            }
        }
    }

    fn pdh_error() -> SourceError {
        SourceError::Unavailable("PDH call failed: 0xC0000BC6".into())
    }

    impl GpuSource for FakeGpuSource {
        fn sample(
            &mut self,
        ) -> Result<(Vec<GpuStats>, HashMap<u32, ProcessGpuUsage>), SourceError> {
            match &self.result {
                Ok(sampled) => Ok(sampled.clone()),
                Err(_) => Err(pdh_error()),
            }
        }

        fn unknown_snapshot(&self) -> Vec<GpuStats> {
            self.adapters.clone()
        }

        fn has_known_adapters(&self) -> bool {
            !self.adapters.is_empty()
        }
    }

    /// A scripted CPU-frequency source - same purpose as [`FakeGpuSource`]:
    /// drives `sample()`'s fallback-to-sysinfo path without a
    /// live PDH session or a real registry read.
    struct FakeCpuFrequencySource {
        result: Result<Option<u64>, SourceError>,
    }

    impl FakeCpuFrequencySource {
        fn reporting(mhz: u64) -> Self {
            Self {
                result: Ok(Some(mhz)),
            }
        }

        fn failing() -> Self {
            Self {
                result: Err(pdh_error()),
            }
        }

        fn no_data_yet() -> Self {
            Self { result: Ok(None) }
        }
    }

    impl CpuFrequencySource for FakeCpuFrequencySource {
        fn sample(&mut self) -> Result<Option<u64>, SourceError> {
            match &self.result {
                Ok(value) => Ok(*value),
                Err(_) => Err(pdh_error()),
            }
        }
    }

    /// A scripted disk-busy source - same purpose as [`FakeGpuSource`]:
    /// drives the sampler's instance-to-volume correlation and its
    /// unknown-on-failure path without a live PDH session.
    struct FakeDiskBusySource {
        result: Result<HashMap<String, f64>, SourceError>,
    }

    impl FakeDiskBusySource {
        fn reporting(busy: HashMap<String, f64>) -> Self {
            Self { result: Ok(busy) }
        }

        fn failing() -> Self {
            Self {
                result: Err(pdh_error()),
            }
        }
    }

    impl DiskBusySource for FakeDiskBusySource {
        fn sample(&mut self) -> Result<HashMap<String, f64>, SourceError> {
            match &self.result {
                Ok(busy) => Ok(busy.clone()),
                Err(_) => Err(pdh_error()),
            }
        }
    }

    /// The system drive, as sysinfo reports it on the running machine -
    /// the real identity the correlation has to land on.
    fn system_drive_mount_point() -> String {
        let mut disks = Disks::new();
        disks.refresh_specifics(true, DiskRefreshKind::everything());
        disks
            .list()
            .iter()
            .map(|disk| disk.mount_point().to_string_lossy().to_string())
            .find(|mount_point| logical_disk_instance(mount_point).as_deref() == Some("C:"))
            .expect("a C: volume on the running machine")
    }

    /// The disk correlation, exercised
    /// against the running machine's real disk list: a `LogicalDisk`
    /// instance lands on the volume it names, and only that one. sysinfo's
    /// Windows `Disk::name()` is the volume LABEL, so keying on it would put
    /// the number on the wrong disk (or on none at all, on an unlabelled
    /// volume) - the mount point is what ties the two together.
    #[test]
    fn disk_busy_lands_on_the_volume_its_logical_disk_instance_names() {
        let mount_point = system_drive_mount_point();
        let mut sampler = sampler_with_disk_busy(Box::new(FakeDiskBusySource::reporting(
            HashMap::from([("C:".to_string(), 42.0)]),
        )));

        let snapshot = sampler
            .sample(&ResourceSettings::default(), false)
            .expect("snapshot");

        let system_drive = snapshot
            .disks
            .iter()
            .find(|disk| disk.mount_point.as_deref() == Some(mount_point.as_str()))
            .expect("system drive listed");
        assert_eq!(system_drive.busy_pct, Some(42.0));
        // Every other volume was not named by the source, so it is unknown -
        // it must not inherit C:'s number.
        for disk in &snapshot.disks {
            if disk.mount_point.as_deref() != Some(mount_point.as_str()) {
                assert_eq!(disk.busy_pct, None, "{:?}", disk.mount_point);
            }
        }
    }

    /// A failed PDH read (or a machine whose `% Idle Time` counter set never
    /// populates - thin-provisioned or network-backed virtual disks) is
    /// unknown for every disk, never `0`. A zero would render as a genuinely
    /// idle disk and would be persisted as a real sample.
    #[test]
    fn a_failed_disk_busy_tick_leaves_every_disk_unknown_not_zero() {
        let mut failing = sampler_with_disk_busy(Box::new(FakeDiskBusySource::failing()));
        let mut absent = sampler_with(None, None, None);

        let with_failure = failing
            .sample(&ResourceSettings::default(), false)
            .expect("snapshot");
        let without_source = absent
            .sample(&ResourceSettings::default(), false)
            .expect("snapshot");

        assert!(!with_failure.disks.is_empty(), "no disks to assert against");
        assert!(with_failure.disks.iter().all(|d| d.busy_pct.is_none()));
        assert!(without_source.disks.iter().all(|d| d.busy_pct.is_none()));
    }

    /// The end-to-end half of the correlation, on the running machine: a real
    /// PDH session's `LogicalDisk` instances landing on the real sysinfo
    /// volume list. The fixture-driven tests above can only prove the
    /// arithmetic and the key normalisation; this proves PDH's instance
    /// naming and sysinfo's mount points actually meet.
    ///
    /// `#[ignore]`d by default - it opens a live PDH session and sleeps a
    /// tick. Run with
    /// `cargo test -p uplink-collectors --lib -- --ignored disk_busy`.
    #[test]
    #[ignore = "opens a live PDH session and sleeps a tick; run with --ignored"]
    fn live_disk_busy_reaches_the_snapshot_for_a_real_volume() {
        let ctx = PillarBuildContext::in_memory(uplink_core::collector::PrivilegeMode::Degraded);
        let mut sampler = WindowsResourceSampler::new(&ctx).expect("sampler");

        // First tick only baselines the timer counters.
        sampler
            .sample(&ResourceSettings::default(), false)
            .expect("snapshot");
        std::thread::sleep(std::time::Duration::from_millis(500));
        let snapshot = sampler
            .sample(&ResourceSettings::default(), false)
            .expect("snapshot");

        let drive_letter_volumes: Vec<_> = snapshot
            .disks
            .iter()
            .filter(|disk| {
                disk.mount_point
                    .as_deref()
                    .and_then(logical_disk_instance)
                    .is_some()
            })
            .collect();
        assert!(
            !drive_letter_volumes.is_empty(),
            "no drive-letter volumes to correlate against"
        );
        for disk in &drive_letter_volumes {
            let pct = disk
                .busy_pct
                .unwrap_or_else(|| panic!("{:?} got no busy percent", disk.mount_point));
            assert!(
                (0.0..=100.0).contains(&pct),
                "{:?} -> {pct}",
                disk.mount_point
            );
        }
        eprintln!(
            "live disk busy: {:?}",
            drive_letter_volumes
                .iter()
                .map(|d| (d.mount_point.clone(), d.busy_pct))
                .collect::<Vec<_>>()
        );
    }

    /// The PDH-derived reading, once available, is what reaches
    /// `CpuStats::frequency_mhz` - not sysinfo's static value.
    #[test]
    fn cpu_frequency_uses_the_pdh_derived_reading_when_available() {
        let mut sampler = sampler_with(
            None,
            Some(Box::new(FakeCpuFrequencySource::reporting(5_368))),
            None,
        );

        let snapshot = sampler
            .sample(&ResourceSettings::default(), false)
            .expect("snapshot");

        assert_eq!(snapshot.cpu.frequency_mhz, Some(5_368));
    }

    /// A failed PDH/registry read must yield the existing
    /// sysinfo value, never `0`/`None` - proven by comparing against a
    /// sampler with no CPU-frequency source at all, which takes the same
    /// fallback path.
    #[test]
    fn cpu_frequency_falls_back_to_sysinfo_when_the_pdh_source_fails() {
        let mut without_source = sampler_with(None, None, None);
        let mut with_failing_source = sampler_with(
            None,
            Some(Box::new(FakeCpuFrequencySource::failing())),
            None,
        );
        let mut with_no_data_yet = sampler_with(
            None,
            Some(Box::new(FakeCpuFrequencySource::no_data_yet())),
            None,
        );

        let expected = without_source
            .sample(&ResourceSettings::default(), false)
            .expect("snapshot")
            .cpu
            .frequency_mhz;
        let failing = with_failing_source
            .sample(&ResourceSettings::default(), false)
            .expect("snapshot")
            .cpu
            .frequency_mhz;
        let no_data_yet = with_no_data_yet
            .sample(&ResourceSettings::default(), false)
            .expect("snapshot")
            .cpu
            .frequency_mhz;

        assert_eq!(failing, expected);
        assert_eq!(no_data_yet, expected);
    }

    /// Test 7. Per-process GPU usage still reaches the process table, so the
    /// system-total change did not regress the column it feeds.
    #[test]
    fn per_process_gpu_usage_reaches_the_process_table() {
        let me = std::process::id();
        let mut sampler = sampler_with_gpu(Some(Box::new(FakeGpuSource::reporting(
            vec![adapter("NVIDIA GeForce RTX 5090")],
            HashMap::from([(
                me,
                ProcessGpuUsage {
                    gpu_pct: Some(37.5),
                    memory_bytes: Some(1_339_195_392),
                },
            )]),
        ))));

        // The default top-10-by-CPU cut would drop an idle test process.
        let settings = ResourceSettings {
            top_n_processes: u32::MAX,
            ..ResourceSettings::default()
        };

        let snapshot = sampler.sample(&settings, true).expect("snapshot");

        let mine = snapshot
            .top_processes
            .iter()
            .find(|process| process.pid == me)
            .expect("this process listed");
        assert_eq!(mine.gpu_pct, Some(37.5));
    }

    /// Wraps a scripted GPU source and counts how often it is read, which stands for opening a
    /// PDH query.
    struct CountingGpuSource {
        inner: FakeGpuSource,
        reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl GpuSource for CountingGpuSource {
        fn sample(
            &mut self,
        ) -> Result<(Vec<GpuStats>, HashMap<u32, ProcessGpuUsage>), SourceError> {
            self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.sample()
        }

        fn unknown_snapshot(&self) -> Vec<GpuStats> {
            self.inner.unknown_snapshot()
        }

        fn has_known_adapters(&self) -> bool {
            self.inner.has_known_adapters()
        }
    }

    #[test]
    fn the_usage_tick_averages_cached_gpu_samples_without_reading_the_source() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let me = std::process::id();
        let reads = Arc::new(AtomicUsize::new(0));
        let mut gpu = adapter("NVIDIA GeForce RTX 5090");
        gpu.util_pct = Some(80.0);
        gpu.memory_used_bytes = Some(4_000);
        let mut sampler = sampler_with_gpu(Some(Box::new(CountingGpuSource {
            inner: FakeGpuSource::reporting(
                vec![gpu],
                HashMap::from([(
                    me,
                    ProcessGpuUsage {
                        gpu_pct: Some(30.0),
                        memory_bytes: Some(1_000),
                    },
                )]),
            ),
            reads: Arc::clone(&reads),
        })));
        let settings = ResourceSettings::default();
        for _ in 0..3 {
            sampler.sample(&settings, false).expect("snapshot");
        }
        assert_eq!(reads.load(Ordering::SeqCst), 3);

        let tick = sampler
            .process_usage()
            .expect("usage tick")
            .expect("tick present");
        assert_eq!(reads.load(Ordering::SeqCst), 3);
        assert_eq!(tick.gpu.and_then(|gpu| gpu.util_pct), Some(80.0));
        assert_eq!(tick.gpu.and_then(|gpu| gpu.memory_bytes), Some(4_000));
        let mine = tick
            .rows
            .iter()
            .find(|row| row.pid == me)
            .expect("this process listed");
        assert_eq!(mine.gpu_pct, Some(30.0));
        assert_eq!(mine.gpu_memory_bytes, Some(1_000));

        let next = sampler
            .process_usage()
            .expect("usage tick")
            .expect("tick present");
        assert_eq!(next.gpu, None, "the window starts empty after a tick");
        assert_eq!(reads.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn gpu_totals_take_the_busiest_adapter_and_sum_memory() {
        let mut a = adapter("a");
        a.util_pct = Some(20.0);
        a.memory_used_bytes = Some(100);
        let mut b = adapter("b");
        b.util_pct = Some(70.0);
        b.memory_used_bytes = Some(250);
        let unknown = adapter("c");
        let totals = gpu_totals(&[a, b, unknown]);
        assert_eq!(totals.util_pct, Some(70.0));
        assert_eq!(totals.memory_bytes, Some(350));
        assert_eq!(gpu_totals(&[adapter("x")]), GpuTotals::default());
    }

    /// Test 3. A failed GPU read for one tick must stay distinguishable from
    /// "this machine has no GPU". The widget reads `gpus[0]`, so an empty
    /// list makes its tile disappear - the reported "reset".
    #[test]
    fn a_failed_gpu_tick_reports_an_unknown_adapter_not_an_empty_list() {
        let mut sampler =
            sampler_with_gpu(Some(Box::new(FakeGpuSource::failing_with_one_adapter())));

        let snapshot = sampler
            .sample(&ResourceSettings::default(), false)
            .expect("snapshot");

        assert_eq!(snapshot.gpus.len(), 1);
        assert_eq!(snapshot.gpus[0].name, "NVIDIA GeForce RTX 5090");
        assert_eq!(snapshot.gpus[0].util_pct, None);
        assert_eq!(snapshot.gpus[0].memory_used_bytes, None);
        assert_eq!(snapshot.gpus[0].memory_total_bytes, None);
    }

    /// Test 4. `gpu_available` must not claim `true` next to silently empty
    /// data, nor flip to `false` just because one tick failed to read.
    #[test]
    fn gpu_available_stays_truthful_across_a_failed_tick() {
        let mut present =
            sampler_with_gpu(Some(Box::new(FakeGpuSource::failing_with_one_adapter())));
        let mut absent =
            sampler_with_gpu(Some(Box::new(FakeGpuSource::failing_with_no_adapters())));

        let with_adapter = present
            .sample(&ResourceSettings::default(), false)
            .expect("snapshot");
        let without_adapter = absent
            .sample(&ResourceSettings::default(), false)
            .expect("snapshot");

        // An adapter exists and the tick could not be read: still available,
        // values explicitly unknown.
        assert!(with_adapter.capabilities.gpu_available);
        assert!(!with_adapter.gpus.is_empty());
        // No adapter at all: unavailable, and the empty list now means what
        // it says.
        assert!(!without_adapter.capabilities.gpu_available);
        assert!(without_adapter.gpus.is_empty());
    }

    #[test]
    fn processes_report_the_parent_pid_of_a_spawned_child() {
        let mut child = std::process::Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("spawn ping");
        let processes = sampler().processes(ProcessSort::Memory, u32::MAX);
        let _ = child.kill();
        let _ = child.wait();
        let stats = processes
            .expect("processes")
            .into_iter()
            .find(|process| process.pid == child.id())
            .expect("child listed");
        assert_eq!(stats.ppid, Some(std::process::id()));
    }

    #[test]
    fn capabilities_report_no_usable_thermal_zone_without_an_action_url() {
        let caps = sampler().capabilities();

        assert!(!caps.temperatures_available);
        assert_eq!(
            caps.cpu_temps_requires.as_deref(),
            unavailable_reason(false).as_deref()
        );
        assert_eq!(caps.cpu_temps_action_url, None);
    }

    fn reading(kind: TemperatureKind) -> TemperatureReading {
        TemperatureReading {
            label: "x".into(),
            celsius: 40.0,
            kind,
        }
    }

    #[test]
    fn storage_readings_alone_keep_the_cpu_reason_but_mark_temperatures_available() {
        let mut caps = sampler().capabilities();
        apply_temperature_readings(&mut caps, &[reading(TemperatureKind::Storage)], None);

        assert!(caps.temperatures_available);
        assert!(caps.cpu_temps_requires.is_some());
    }

    #[test]
    fn a_board_reading_clears_the_cpu_reason() {
        let mut caps = sampler().capabilities();
        apply_temperature_readings(
            &mut caps,
            &[reading(TemperatureKind::Board)],
            Some(&CpuTempCause::PawnioMissing),
        );

        assert!(caps.temperatures_available);
        assert_eq!(caps.cpu_temps_requires, None);
    }

    #[test]
    fn each_cause_becomes_a_tagged_reason_the_app_can_parse_back() {
        let causes = [
            CpuTempCause::PawnioMissing,
            CpuTempCause::AgentNotPrivileged,
            CpuTempCause::ModuleMissing,
            CpuTempCause::ModuleMismatch,
            CpuTempCause::UnsupportedCpu,
            CpuTempCause::KernelSigningUntrusted,
            CpuTempCause::DriverNotRunning {
                exit_code: Some(1077),
            },
            CpuTempCause::DeviceError {
                step: "open".into(),
                code: None,
            },
        ];
        for cause in causes {
            let mut caps = sampler().capabilities();
            apply_temperature_readings(&mut caps, &[], Some(&cause));
            let reason = caps.cpu_temps_requires.expect("a reason");
            assert_eq!(
                CpuTempCause::parse(&reason).map(|(parsed, _)| parsed),
                Some(cause)
            );
        }
    }

    #[test]
    fn the_driver_not_running_reason_carries_the_service_exit_code() {
        let mut caps = sampler().capabilities();
        let cause = Some(CpuTempCause::DriverNotRunning {
            exit_code: Some(1077),
        });
        apply_temperature_readings(&mut caps, &[], cause.as_ref());
        let reason = caps.cpu_temps_requires.expect("a reason");
        assert!(reason.starts_with("[driver_not_running=1077]"), "{reason}");
    }

    #[test]
    fn no_cause_keeps_the_generic_reason() {
        let mut caps = sampler().capabilities();
        apply_temperature_readings(&mut caps, &[], None);
        assert_eq!(caps.cpu_temps_requires, unavailable_reason(false));
    }

    #[test]
    fn live_rows_carry_machine_share_cpu_and_io_rates_after_the_second_refresh() {
        let mut sampler = sampler();
        let first = sampler.processes(ProcessSort::Cpu, u32::MAX).unwrap();
        assert!(first.iter().all(|p| p.disk_read_bps.is_none()));
        std::thread::sleep(std::time::Duration::from_millis(400));
        let second = sampler.processes(ProcessSort::Cpu, u32::MAX).unwrap();
        assert!(!second.is_empty());
        for process in &second {
            let share = process.cpu_total_pct.expect("machine share");
            assert!((0.0..=100.0).contains(&share), "{share}");
        }
        assert!(second.iter().any(|p| p.disk_write_bps.is_some()));
    }

    #[test]
    fn the_unprivileged_fallback_never_builds_the_pawnio_source() {
        let ctx = PillarBuildContext::in_memory(PrivilegeMode::Degraded);
        let sampler = WindowsResourceSampler::new(&ctx).expect("sampler");
        assert!(sampler.cpu_die.is_none());
        // A virtual machine has its own reason instead of a privilege cause.
        assert!(matches!(
            sampler.die_skipped,
            None | Some(CpuTempCause::AgentNotPrivileged)
        ));
    }

    /// CPU time of the calling thread, kernel and user together. Windows
    /// advances it in 15.6 ms steps.
    fn thread_cpu_time() -> Duration {
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};

        let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
        unsafe {
            GetThreadTimes(
                GetCurrentThread(),
                &mut created,
                &mut exited,
                &mut kernel,
                &mut user,
            )
        }
        .expect("thread times");
        let units = |t: FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
        Duration::from_nanos((units(kernel) + units(user)) * 100)
    }

    /// Repeats `call` until it has used enough CPU time for the clock steps
    /// not to matter, then prints the mean cost of one call.
    fn report_cpu_per_call(label: &str, mut call: impl FnMut()) {
        const CPU_TARGET: Duration = Duration::from_secs(3);
        const WALL_LIMIT: Duration = Duration::from_secs(60);

        call();
        let wall = Instant::now();
        let start = thread_cpu_time();
        let mut calls = 0u32;
        let cpu = loop {
            call();
            calls += 1;
            let cpu = thread_cpu_time() - start;
            if cpu >= CPU_TARGET || wall.elapsed() >= WALL_LIMIT {
                break cpu;
            }
        };
        println!(
            "{label}: {:.3} ms CPU per call ({calls} calls, {:.2} s CPU)",
            cpu.as_secs_f64() * 1000.0 / f64::from(calls),
            cpu.as_secs_f64()
        );
    }

    /// Calls run back to back, so caches are warmer than at one call per
    /// tick.
    #[test]
    #[ignore = "manual CPU-cost measurement of the disk refresh; run on an idle machine"]
    fn disk_refresh_cpu_time() {
        let io_only = DiskRefreshKind::nothing().with_io_usage();
        let mut disks = Disks::new();
        refresh_disks(&mut disks, DiskRefreshKind::everything());
        println!("disks: {}", disks.list().len());
        for (index, disk) in disks.list().iter().enumerate() {
            println!(
                "disk {index}: {:?}, removable: {}",
                disk.kind(),
                disk.is_removable()
            );
        }

        report_cpu_per_call("full refresh", || {
            refresh_disks(&mut disks, DiskRefreshKind::everything());
        });
        report_cpu_per_call("I/O only, disk list re-read", || {
            refresh_disks(&mut disks, io_only);
        });
        report_cpu_per_call("I/O only, known disks", || {
            for disk in disks.list_mut() {
                disk.refresh_specifics(io_only);
            }
        });
    }
}
