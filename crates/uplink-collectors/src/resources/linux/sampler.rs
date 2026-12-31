//! [`LinuxResourceSampler`]: sysinfo covers CPU/memory/disk/network/process/
//! uptime/load average; [`DiskBusyTicks`] adds per-disk I/O busy-percent from
//! `/proc/diskstats` (sysinfo only exposes that file's byte counters);
//! `psi` adds PSI pressure; `hwmon` adds temperatures;
//! `amdgpu`+`nvml` add GPU stats; `fdinfo` adds per-process GPU engine time
//! for the top-N processes only (never the whole process table, per the
//! plan's per-process-read budget); `smart` asks a root helper for the disk
//! health, gated by [`ResourceSettings::smart_enabled`] +
//! [`PrivilegeMode::Privileged`].

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Instant;

use sysinfo::{
    CpuRefreshKind, DiskRefreshKind, Disks, MemoryRefreshKind, Networks, ProcessRefreshKind,
    ProcessesToUpdate, RefreshKind, System,
};
use uplink_core::collector::PrivilegeMode;
use uplink_core::time::now_unix_ms;
use uplink_proto::query::UnixMs;
use uplink_proto::resources::{
    CpuStats, DiskStats, InterfaceStats, LoadAverage, MemoryStats, ProcessSort, ProcessStats,
    ResourceCapabilities, ResourceSettings, ResourceSnapshot, SystemStats,
};

use super::amdgpu::read_amdgpu_cards;
use super::dmi_memory::read_memory_speed_mts;
use super::fdinfo::{engine_pct, read_process_fdinfo, total_engine_ns, DrmUsage};
use super::hwmon::read_hwmon_dir;
use super::net_link::SysfsLinkSource;
use super::nvml::NvmlSource;
use super::process_table::{LiveProcessContext, ProcessUsageSource};
use super::psi::PsiReader;
use super::smart::SmartMonitor;
use crate::error::SourceError;
use crate::network::linux::procfs::ProcFs;
use crate::resources::common::virt::VirtualMachine;
use crate::resources::common::{
    CounterRates, GpuTotals, GpuWindow, LinkRefresher, ProcessUsageRow, ProcessUsageTick,
    ResourceSampler,
};
use crate::service::{BuildError, PillarBuildContext};

type CounterKey = (String, &'static str);

pub struct LinuxResourceSampler {
    system: System,
    disks: Disks,
    networks: Networks,
    disk_rates: CounterRates<CounterKey>,
    disk_busy: DiskBusyTicks,
    net_rates: CounterRates<CounterKey>,
    gpu_engine_rates: CounterRates<u32>,
    /// Per-process DRM usage for the 10 s usage tick.
    drm_usage: DrmUsage,
    /// Machine-wide GPU readings averaged between usage ticks.
    gpu_window: GpuWindow,
    nvml: Option<NvmlSource>,
    smart: SmartMonitor,
    proc_root: PathBuf,
    sys_root: PathBuf,
    psi: PsiReader,
    /// Per-process usage ticks and the live table's I/O and service context.
    process_usage: ProcessUsageSource,
    /// Static hardware facts, resolved once at construction.
    physical_cores: Option<u32>,
    memory_speed_mts: Option<u32>,
    virtual_machine: Option<VirtualMachine>,
    /// Link speed + primary interface, re-read on a slow cadence.
    links: LinkRefresher,
}

impl LinuxResourceSampler {
    pub fn new(ctx: &PillarBuildContext) -> Result<Self, BuildError> {
        let refresh = RefreshKind::nothing()
            .with_cpu(CpuRefreshKind::everything())
            .with_memory(MemoryRefreshKind::everything());
        Ok(Self {
            system: System::new_with_specifics(refresh),
            disks: Disks::new(),
            networks: Networks::new(),
            disk_rates: CounterRates::new(),
            disk_busy: DiskBusyTicks::new(),
            net_rates: CounterRates::new(),
            gpu_engine_rates: CounterRates::new(),
            drm_usage: DrmUsage::new(PathBuf::from("/proc")),
            gpu_window: GpuWindow::default(),
            nvml: NvmlSource::probe(),
            smart: SmartMonitor::new(
                ctx.privilege_mode == PrivilegeMode::Privileged,
                PathBuf::from("/sys"),
            ),
            proc_root: PathBuf::from("/proc"),
            sys_root: PathBuf::from("/sys"),
            psi: PsiReader::new(PathBuf::from("/proc"), PathBuf::from("/sys/fs/cgroup")),
            process_usage: ProcessUsageSource::new(ProcFs::default()),
            physical_cores: System::physical_core_count().and_then(|n| u32::try_from(n).ok()),
            memory_speed_mts: read_memory_speed_mts(Path::new("/run")),
            virtual_machine: read_virtual_machine(Path::new("/sys")),
            links: LinkRefresher::new(Box::new(SysfsLinkSource::new(
                PathBuf::from("/sys"),
                PathBuf::from("/proc"),
            ))),
        })
    }

    /// Reads I/O counters for the processes sysinfo just refreshed.
    fn live_context(&mut self) -> LiveProcessContext {
        self.process_usage.live_context(
            self.system
                .processes()
                .iter()
                .map(|(pid, process)| (pid.as_u32(), process)),
            self.system.cpus().len(),
        )
    }

    fn capabilities(&self) -> ResourceCapabilities {
        let smart_problem = self.smart.problem();
        ResourceCapabilities {
            cpu_frequency_available: true,
            disk_io_available: true,
            gpu_available: self.nvml.is_some() || has_amdgpu(&self.sys_root),
            per_process_gpu_available: true,
            pressure_available: self.psi.is_available(),
            pressure_requires: self.psi.unavailable_reason().map(str::to_owned),
            load_average_available: true,
            temperatures_available: true,
            smart_available: smart_problem.is_none(),
            // Temperatures come straight from `hwmon`; the reason is only
            // set where no sensor can exist (a virtual machine).
            cpu_temps_requires: self.virtual_machine.map(VirtualMachine::no_sensor_reason),
            cpu_temps_action_url: None,
            process_io: self.process_usage.io_scope(),
            cpu_sensor: None,
            smart_problem,
            smart_details: BTreeMap::new(),
        }
    }

    /// GPU engine busy-percent for `pid` over the elapsed time since its
    /// last sample, via DRM fdinfo. `None` until a second sample exists.
    fn process_gpu_pct(&mut self, pid: u32, ts: UnixMs) -> Option<f64> {
        let fd_infos = read_process_fdinfo(&self.proc_root, pid);
        if fd_infos.is_empty() {
            return None;
        }
        let ns = total_engine_ns(&fd_infos);
        let ns_per_sec = self.gpu_engine_rates.update(pid, ns, ts)?;
        Some(engine_pct(ns_per_sec))
    }

    fn read_gpus(&self) -> Vec<uplink_proto::resources::GpuStats> {
        let mut gpus = read_amdgpu_cards(&self.sys_root.join("class/drm"));
        if let Some(nvml) = &self.nvml {
            if let Ok(nvidia) = nvml.sample() {
                let offset = gpus.len() as u32;
                gpus.extend(nvidia.into_iter().map(|mut g| {
                    g.index += offset;
                    g
                }));
            }
        }
        gpus
    }

    /// Stamps per-process DRM usage onto the tick and sets its machine-wide
    /// totals. A host whose driver exposes no fdinfo (proprietary NVIDIA)
    /// leaves `tick.gpu` unset, which records no GPU history.
    fn apply_drm_usage(&mut self, tick: &mut ProcessUsageTick) {
        let usage = self.drm_usage.sample(
            tick.rows.iter().map(|r| (r.pid, r.start_time_ticks)),
            tick.ts_unix_ms,
        );
        let machine = gpu_totals(&self.read_gpus());
        self.gpu_window.record(machine, std::iter::empty());
        let averaged = self.gpu_window.take().map(|a| a.totals);
        if usage.is_empty() {
            return;
        }
        for row in &mut tick.rows {
            if let Some(gpu) = usage.get(&row.pid) {
                row.gpu_pct = gpu.gpu_pct;
                row.gpu_memory_bytes = gpu.memory_bytes;
            }
        }
        tick.gpu = Some(complete_totals(averaged.unwrap_or(machine), &tick.rows));
    }
}

/// Busiest adapter's utilisation and dedicated memory summed over adapters.
fn gpu_totals(gpus: &[uplink_proto::resources::GpuStats]) -> GpuTotals {
    GpuTotals {
        util_pct: gpus.iter().filter_map(|gpu| gpu.util_pct).reduce(f64::max),
        memory_bytes: gpus
            .iter()
            .filter_map(|gpu| gpu.memory_used_bytes)
            .reduce(u64::saturating_add),
    }
}

/// Adapters that report no utilisation or memory (Intel) fall back to what
/// the processes themselves add up to, so the per-app figures have a cap.
fn complete_totals(machine: GpuTotals, rows: &[ProcessUsageRow]) -> GpuTotals {
    let pct: Vec<f64> = rows.iter().filter_map(|r| r.gpu_pct).collect();
    let bytes: Vec<u64> = rows.iter().filter_map(|r| r.gpu_memory_bytes).collect();
    GpuTotals {
        util_pct: machine
            .util_pct
            .or_else(|| (!pct.is_empty()).then(|| pct.iter().sum::<f64>().min(100.0))),
        memory_bytes: machine
            .memory_bytes
            .or_else(|| bytes.into_iter().reduce(u64::saturating_add)),
    }
}

/// The hypervisor named by the world-readable DMI system identity.
fn read_virtual_machine(sys_root: &Path) -> Option<VirtualMachine> {
    let read = |name: &str| {
        std::fs::read_to_string(sys_root.join("class/dmi/id").join(name)).unwrap_or_default()
    };
    VirtualMachine::detect(&read("sys_vendor"), &read("product_name"))
}

fn has_amdgpu(sys_root: &Path) -> bool {
    !read_amdgpu_cards(&sys_root.join("class/drm")).is_empty()
}

impl ResourceSampler for LinuxResourceSampler {
    fn capabilities(&self) -> ResourceCapabilities {
        LinuxResourceSampler::capabilities(self)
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

        let cpu = CpuStats {
            total_pct: self.system.global_cpu_usage() as f64,
            per_core_pct: self
                .system
                .cpus()
                .iter()
                .map(|c| c.cpu_usage() as f64)
                .collect(),
            frequency_mhz: self.system.cpus().first().map(|c| c.frequency()),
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

        if settings.smart_enabled {
            self.smart.refresh(Instant::now());
        }
        let mut smart_details = BTreeMap::new();
        // One read of `/proc/diskstats` for the whole tick, keyed by kernel
        // device name; correlated onto each sysinfo disk below.
        let disk_busy = self.disk_busy.sample(&self.proc_root, ts);
        let mut disks = Vec::new();
        for disk in self.disks.list() {
            let name = disk.name().to_string_lossy().to_string();
            let usage = disk.usage();
            let read_bps = self
                .disk_rates
                .update((name.clone(), "r"), usage.total_read_bytes, ts);
            let write_bps =
                self.disk_rates
                    .update((name.clone(), "w"), usage.total_written_bytes, ts);
            // Only device nodes: `tmpfs`, `overlay` and the like have no SMART.
            let smart = (settings.smart_enabled && name.starts_with("/dev/"))
                .then(|| self.smart.health(&name))
                .flatten()
                .map(|(health, detail)| {
                    smart_details.insert(name.clone(), detail);
                    health
                });
            // Unknown (no second sample yet, or no `/proc/diskstats` row for
            // this device) stays `None` - never a fabricated `0`.
            let busy_pct =
                kernel_device_name(&name).and_then(|device| disk_busy.get(&device).copied());
            disks.push(DiskStats {
                mount_point: Some(disk.mount_point().to_string_lossy().to_string()),
                total_bytes: disk.total_space(),
                used_bytes: disk.total_space().saturating_sub(disk.available_space()),
                read_bps,
                write_bps,
                smart,
                busy_pct,
                is_system: false,
                name,
            });
        }
        mark_system_disk(&mut disks);
        {
            let live: std::collections::HashSet<_> = disks.iter().map(|d| d.name.clone()).collect();
            self.disk_rates.retain(|(name, _)| live.contains(name));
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

        let gpus = self.read_gpus();
        self.gpu_window
            .record(gpu_totals(&gpus), std::iter::empty());

        let processes = if gather_processes {
            let top_n = settings.top_n_processes.max(1) as usize;
            let live = self.live_context();
            let mut processes: Vec<ProcessStats> = self
                .system
                .processes()
                .values()
                .map(|p| live_process_stats(p, &live))
                .collect();
            sort_processes(&mut processes, ProcessSort::Cpu);
            processes.truncate(top_n);
            live.fill_services(&mut processes);
            // Per-process reads (fdinfo) only for the processes we're actually
            // returning, not the full table.
            for process in &mut processes {
                process.gpu_pct = self.process_gpu_pct(process.pid, ts);
            }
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
                load_average: Some(load_average()),
            },
            pressure: self.psi.read(),
            temperatures: read_hwmon_dir(&self.sys_root.join("class/hwmon")),
            capabilities: ResourceCapabilities {
                smart_details,
                ..self.capabilities()
            },
        })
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
        let live = self.live_context();
        let mut processes: Vec<ProcessStats> = self
            .system
            .processes()
            .values()
            .map(|p| live_process_stats(p, &live))
            .collect();
        sort_processes(&mut processes, sort);
        processes.truncate(limit as usize);
        live.fill_services(&mut processes);
        let ts = now_unix_ms();
        for process in &mut processes {
            process.gpu_pct = self.process_gpu_pct(process.pid, ts);
        }
        Ok(processes)
    }

    fn process_usage(&mut self) -> Result<Option<ProcessUsageTick>, SourceError> {
        self.system.refresh_memory();
        let logical_cpus = u32::try_from(self.system.cpus().len()).unwrap_or(u32::MAX);
        let mut tick = self
            .process_usage
            .tick(logical_cpus, self.system.used_memory())?;
        self.apply_drm_usage(&mut tick);
        Ok(Some(tick))
    }
}

fn live_process_stats(process: &sysinfo::Process, live: &LiveProcessContext) -> ProcessStats {
    let mut stats = to_process_stats(process);
    live.apply(&mut stats);
    stats
}

/// Per-disk I/O busy-percent derived from `/proc/diskstats`, which sysinfo
/// reads only for its byte counters.
///
/// Built on [`CounterRates`] - the same cumulative-counter mechanism
/// `read_bps`/`write_bps` already use - so the first sample for a device, a
/// counter reset and a zero-length interval all re-baseline to "unknown"
/// instead of reporting a fabricated spike.
#[derive(Debug, Default)]
struct DiskBusyTicks {
    io_ticks: CounterRates<String>,
}

impl DiskBusyTicks {
    fn new() -> Self {
        Self::default()
    }

    /// Reads `<proc_root>/diskstats` and returns this tick's busy percent per
    /// kernel device name. An unreadable file yields an empty map - every
    /// disk stays unknown, never `0`.
    fn sample(&mut self, proc_root: &Path, ts: UnixMs) -> HashMap<String, f64> {
        match std::fs::read_to_string(proc_root.join("diskstats")) {
            Ok(content) => self.update(&content, ts),
            Err(err) => {
                tracing::debug!(error = %err, "/proc/diskstats unreadable; disk busy unknown");
                HashMap::new()
            }
        }
    }

    /// The pure half of [`Self::sample`]: file contents in, busy percent per
    /// device out, so the delta arithmetic is testable without `/proc`.
    fn update(&mut self, content: &str, ts: UnixMs) -> HashMap<String, f64> {
        let ticks = parse_diskstats_io_ticks(content);
        let mut busy = HashMap::with_capacity(ticks.len());
        for (device, io_ticks) in &ticks {
            if let Some(pct) = self
                .io_ticks
                .update(device.clone(), *io_ticks, ts)
                .and_then(busy_pct_from_io_ms_per_sec)
            {
                busy.insert(device.clone(), pct);
            }
        }
        // Drops devices that no longer appear (disk unplugged, dm target
        // removed), mirroring the `disk_rates`/`net_rates` pruning above.
        self.io_ticks.retain(|device| ticks.contains_key(device));
        busy
    }
}

/// `/proc/diskstats` -> `io_ticks` (milliseconds the device spent with I/O in
/// flight) per device name.
///
/// Columns are `major minor name` followed by the stats fields the kernel's
/// iostats documentation numbers 1-11; field 10 is "time spent doing I/Os
/// (ms)", i.e. the 13th whitespace column. Kernels 4.18+ append four
/// discard/flush fields and 5.5+ two more, which is why this indexes from the
/// left and ignores everything past field 10 rather than expecting a fixed
/// column count. Lines that are too short (or non-numeric) are skipped, not
/// defaulted to `0`.
fn parse_diskstats_io_ticks(content: &str) -> HashMap<String, u64> {
    let mut out = HashMap::new();
    for line in content.lines() {
        let mut fields = line.split_whitespace();
        let Some(device) = fields.nth(2) else {
            continue;
        };
        // 9 further fields separate "reads completed" from `io_ticks`.
        let Some(io_ticks) = fields.nth(9).and_then(|value| value.parse::<u64>().ok()) else {
            continue;
        };
        out.insert(device.to_string(), io_ticks);
    }
    out
}

/// [`CounterRates`] hands back `io_ticks` milliseconds per second of wall
/// clock; 1000 ms of I/O time per second is a fully busy device, so busy
/// percent is `ms_per_sec / 10`.
///
/// Saturates at 100 rather than overflowing the scale: `io_ticks` is
/// jiffy-granular and a multi-queue device servicing overlapping requests can
/// report marginally more than a second of I/O time per second. A non-finite
/// or negative reading is unknown, never zero.
fn busy_pct_from_io_ms_per_sec(ms_per_sec: f64) -> Option<f64> {
    (ms_per_sec.is_finite() && ms_per_sec >= 0.0).then(|| (ms_per_sec / 10.0).min(100.0))
}

/// sysinfo reports a disk's `name` as the `/proc/mounts` device spec
/// (`/dev/nvme0n1p2`, `/dev/mapper/vg-root`), while `/proc/diskstats` is keyed
/// by the kernel device name (`nvme0n1p2`, `dm-0`).
///
/// Canonicalising first resolves `/dev/mapper` and `/dev/disk/by-*` symlinks
/// onto their real device node - the same correlation sysinfo itself performs
/// between these two files. A name that is not a device path at all (`tmpfs`,
/// an overlay) simply never matches a `/proc/diskstats` row, so that disk's
/// busy percent stays unknown.
pub(super) fn kernel_device_name(disk_name: &str) -> Option<String> {
    let path = Path::new(disk_name);
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let device = resolved.strip_prefix("/dev").unwrap_or(&resolved);
    let device = device.to_string_lossy().to_string();
    (!device.is_empty()).then_some(device)
}

fn to_process_stats(process: &sysinfo::Process) -> ProcessStats {
    ProcessStats {
        pid: process.pid().as_u32(),
        start_time_ticks: process.start_time(),
        name: process.name().to_string_lossy().to_string(),
        exe_path: process.exe().map(|path| path.to_string_lossy().to_string()),
        app_identity_id: None,
        cpu_pct: process.cpu_usage() as f64,
        memory_bytes: process.memory(),
        disk_read_bps: None,
        disk_write_bps: None,
        gpu_pct: None,
        ppid: process.parent().map(|parent| parent.as_u32()),
        cpu_total_pct: None,
        service: None,
    }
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

fn load_average() -> LoadAverage {
    let sysinfo::LoadAvg { one, five, fifteen } = System::load_average();
    LoadAverage { one, five, fifteen }
}

/// Marks the disk mounted at `/` as the system disk. Only the first match:
/// sysinfo can list `/` more than once (bind mounts, overlay in containers),
/// and at most one disk may claim it.
fn mark_system_disk(disks: &mut [DiskStats]) {
    if let Some(disk) = disks
        .iter_mut()
        .find(|disk| disk.mount_point.as_deref() == Some("/"))
    {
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

    use super::*;

    /// Two lines of a real `/proc/diskstats`: a kernel with the pre-4.18
    /// 14-column layout and one with the discard/flush fields appended. Both
    /// must yield the same field - `io_ticks` - which is only true if the
    /// parser indexes from the left.
    const DISKSTATS_T0: &str = concat!(
        " 259       0 nvme0n1 120 0 9000 40 300 12 24000 260 0 1200 300 0 0 0 0 0 0\n",
        "   8       0 sda 50 0 400 10 20 0 160 5 0 800 15\n",
    );
    const DISKSTATS_T1: &str = concat!(
        " 259       0 nvme0n1 140 0 9800 44 360 14 26000 280 0 1450 340 0 0 0 0 0 0\n",
        "   8       0 sda 55 0 440 11 22 0 170 6 0 800 16\n",
    );

    #[test]
    fn diskstats_io_ticks_parse_across_kernel_column_layouts() {
        let ticks = parse_diskstats_io_ticks(DISKSTATS_T0);

        assert_eq!(ticks.get("nvme0n1"), Some(&1_200));
        assert_eq!(ticks.get("sda"), Some(&800));
    }

    #[test]
    fn short_or_non_numeric_diskstats_lines_are_skipped_not_zeroed() {
        let ticks = parse_diskstats_io_ticks(" 8 0 sdb 1 2 3\n 8 16 sdc 1 2 3 4 5 6 7 8 9 x 11\n");

        assert_eq!(ticks.get("sdb"), None);
        assert_eq!(ticks.get("sdc"), None);
    }

    /// The delta arithmetic under test: `io_ticks` milliseconds
    /// over the tick interval become a 0-100 busy percent, per device.
    #[test]
    fn io_ticks_deltas_become_a_per_device_busy_percent() {
        let mut busy = DiskBusyTicks::new();

        // First sample re-baselines: no interval to divide by yet.
        assert!(busy.update(DISKSTATS_T0, 10_000).is_empty());

        // One second later: nvme0n1 spent 250 ms of it doing I/O (25%),
        // sda none at all (0%, which is a measured zero, not unknown).
        let tick = busy.update(DISKSTATS_T1, 11_000);

        assert_eq!(tick.get("nvme0n1"), Some(&25.0));
        assert_eq!(tick.get("sda"), Some(&0.0));
    }

    /// The documented saturation ceiling: `io_ticks` is jiffy-granular and a
    /// multi-queue device can report marginally more than a second of I/O
    /// time per second of wall clock. That saturates at 100, it does not run
    /// off the end of the scale.
    #[test]
    fn a_saturated_device_reports_100_percent_not_more() {
        let mut busy = DiskBusyTicks::new();
        let t0 = " 259 0 nvme0n1 0 0 0 0 0 0 0 0 0 0 0\n";
        let t1 = " 259 0 nvme0n1 0 0 0 0 0 0 0 0 0 1080 0\n";

        busy.update(t0, 0);
        let tick = busy.update(t1, 1_000);

        assert_eq!(tick.get("nvme0n1"), Some(&100.0));
    }

    /// A device that vanishes between ticks must not keep a stale baseline
    /// around, and must report nothing for the tick it is missing from.
    #[test]
    fn a_removed_device_is_pruned_and_reports_nothing() {
        let mut busy = DiskBusyTicks::new();
        busy.update(DISKSTATS_T0, 0);

        let tick = busy.update(
            " 259 0 nvme0n1 140 0 9800 44 360 14 26000 280 0 1450 340\n",
            1_000,
        );

        assert!(tick.contains_key("nvme0n1"));
        assert!(!tick.contains_key("sda"));
        assert_eq!(busy.io_ticks.len(), 1, "sda's baseline was not pruned");
    }

    /// sysinfo names a disk by its `/proc/mounts` device spec; the
    /// `/proc/diskstats` key is the bare kernel device name.
    #[test]
    fn sysinfo_disk_names_map_onto_kernel_device_names() {
        assert_eq!(
            kernel_device_name("/dev/nvme0n1p2"),
            Some("nvme0n1p2".into())
        );
        assert_eq!(kernel_device_name("/dev/sda1"), Some("sda1".into()));
        // Not a device path: never matches a diskstats row, so that disk's
        // busy percent stays unknown rather than being attributed wrongly.
        assert_eq!(kernel_device_name("tmpfs"), Some("tmpfs".into()));
        assert_eq!(kernel_device_name(""), None);
    }

    /// End to end on the running kernel: every disk either reports a busy
    /// percent inside 0-100 or reports unknown. Nothing else is acceptable -
    /// in particular a disk must never be handed a `0` that reads as idle
    /// when the real answer is "no counter for it".
    #[test]
    fn sampled_disk_busy_percent_is_either_unknown_or_within_range() {
        let ctx = PillarBuildContext::in_memory(PrivilegeMode::Degraded);
        let mut sampler = LinuxResourceSampler::new(&ctx).expect("sampler");

        // First tick re-baselines every counter, so nothing is known yet.
        let first = sampler
            .sample(&ResourceSettings::default(), false)
            .expect("snapshot");
        assert!(first.disks.iter().all(|disk| disk.busy_pct.is_none()));

        std::thread::sleep(std::time::Duration::from_millis(250));
        let second = sampler
            .sample(&ResourceSettings::default(), false)
            .expect("snapshot");
        for disk in &second.disks {
            if let Some(pct) = disk.busy_pct {
                assert!((0.0..=100.0).contains(&pct), "{} -> {pct}", disk.name);
            }
        }
    }

    fn gpu_row(pct: Option<f64>, bytes: Option<u64>) -> ProcessUsageRow {
        let app = std::sync::Arc::new(crate::resources::common::AppKey::derive(
            "app",
            crate::resources::common::AppKind::App,
            Some("/usr/bin/app".into()),
            None,
            None,
        ));
        ProcessUsageRow {
            pid: 1,
            start_time_ticks: 1,
            app,
            cpu_time_ns: 0,
            memory_bytes: 0,
            io_read_bytes: None,
            io_write_bytes: None,
            gpu_pct: pct,
            gpu_memory_bytes: bytes,
        }
    }

    #[test]
    fn adapter_totals_win_and_process_sums_fill_the_gaps() {
        let rows = [
            gpu_row(Some(30.0), Some(100)),
            gpu_row(Some(90.0), Some(50)),
            gpu_row(None, None),
        ];
        let reported = GpuTotals {
            util_pct: Some(70.0),
            memory_bytes: Some(1000),
        };
        assert_eq!(complete_totals(reported, &rows), reported);
        let filled = complete_totals(GpuTotals::default(), &rows);
        assert_eq!(filled.util_pct, Some(100.0));
        assert_eq!(filled.memory_bytes, Some(150));
        assert_eq!(
            complete_totals(GpuTotals::default(), &[gpu_row(None, None)]),
            GpuTotals::default()
        );
    }

    fn disk(name: &str, mount_point: &str) -> DiskStats {
        DiskStats {
            name: name.into(),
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
    fn the_root_mount_is_the_only_system_disk() {
        let mut disks = vec![
            disk("/dev/sdb1", "/home"),
            disk("/dev/sda2", "/"),
            disk("overlay", "/"),
            disk("/dev/sda1", "/boot/efi"),
        ];
        mark_system_disk(&mut disks);
        let marked: Vec<_> = disks.iter().map(|d| d.is_system).collect();
        assert_eq!(marked, vec![false, true, false, false]);
    }

    #[test]
    fn processes_report_the_parent_pid_of_a_spawned_child() {
        let ctx = PillarBuildContext::in_memory(PrivilegeMode::Degraded);
        let mut sampler = LinuxResourceSampler::new(&ctx).expect("sampler");
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn sleep");
        let processes = sampler.processes(ProcessSort::Memory, u32::MAX);
        let _ = child.kill();
        let _ = child.wait();
        let stats = processes
            .expect("processes")
            .into_iter()
            .find(|process| process.pid == child.id())
            .expect("child listed");
        assert_eq!(stats.ppid, Some(std::process::id()));
    }

    /// CPU time of the calling thread, kernel and user together.
    fn thread_cpu_time() -> Duration {
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let status = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) };
        assert_eq!(status, 0, "thread CPU clock");
        Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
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
