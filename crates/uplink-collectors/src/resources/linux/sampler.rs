//! [`LinuxResourceSampler`]: sysinfo covers CPU/memory/disk/network/process/
//! uptime/load average; `psi` adds PSI pressure; `hwmon` adds temperatures;
//! `amdgpu`+`nvml` add GPU stats; `fdinfo` adds per-process GPU engine time
//! for the top-N processes only (never the whole process table, per the
//! plan's per-process-read budget); `smart` is privileged-only and gated by
//! [`ResourceSettings::smart_enabled`] + [`PrivilegeMode::Privileged`].

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use sysinfo::{
    CpuRefreshKind, DiskRefreshKind, Disks, MemoryRefreshKind, Networks, ProcessRefreshKind,
    ProcessesToUpdate, RefreshKind, System,
};
use uplink_core::collector::PrivilegeMode;
use uplink_proto::query::UnixMs;
use uplink_proto::resources::{
    CpuStats, DiskStats, InterfaceStats, LoadAverage, MemoryStats, PressureStats, ProcessSort,
    ProcessStats, ResourceCapabilities, ResourceSettings, ResourceSnapshot, SmartHealth,
    SystemStats,
};

use super::amdgpu::read_amdgpu_cards;
use super::fdinfo::{read_process_fdinfo, total_engine_ns};
use super::hwmon::read_hwmon_dir;
use super::nvml::NvmlSource;
use super::psi::read_pressure_file;
use super::smart::query_smart_health;
use crate::error::SourceError;
use crate::resources::common::{CounterRates, ResourceSampler};
use crate::service::{BuildError, PillarBuildContext};

type CounterKey = (String, &'static str);

pub struct LinuxResourceSampler {
    system: System,
    disks: Disks,
    networks: Networks,
    disk_rates: CounterRates<CounterKey>,
    net_rates: CounterRates<CounterKey>,
    gpu_engine_rates: CounterRates<u32>,
    nvml: Option<NvmlSource>,
    smart_enabled_capable: bool,
    proc_root: PathBuf,
    sys_root: PathBuf,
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
            net_rates: CounterRates::new(),
            gpu_engine_rates: CounterRates::new(),
            nvml: NvmlSource::probe(),
            smart_enabled_capable: ctx.privilege_mode == PrivilegeMode::Privileged,
            proc_root: PathBuf::from("/proc"),
            sys_root: PathBuf::from("/sys"),
        })
    }

    fn capabilities(&self) -> ResourceCapabilities {
        ResourceCapabilities {
            cpu_frequency_available: true,
            disk_io_available: true,
            gpu_available: self.nvml.is_some() || has_amdgpu(&self.sys_root),
            per_process_gpu_available: true,
            pressure_available: Path::new("/proc/pressure/cpu").exists(),
            load_average_available: true,
            temperatures_available: true,
            smart_available: self.smart_enabled_capable,
            // No PawnIO-style dependency on Linux; temperatures come
            // straight from `hwmon`.
            cpu_temps_requires: None,
            cpu_temps_action_url: None,
        }
    }

    fn read_pressure(&self) -> Option<PressureStats> {
        let cpu = read_pressure_file(&self.proc_root.join("pressure/cpu"))?;
        let memory = read_pressure_file(&self.proc_root.join("pressure/memory"))?;
        let io = read_pressure_file(&self.proc_root.join("pressure/io"))?;
        Some(PressureStats {
            cpu_some_avg10: cpu.some.map(|l| l.avg10).unwrap_or(0.0),
            memory_some_avg10: memory.some.map(|l| l.avg10).unwrap_or(0.0),
            io_some_avg10: io.some.map(|l| l.avg10).unwrap_or(0.0),
        })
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
        Some((ns_per_sec / 1_000_000_000.0 * 100.0).clamp(0.0, 100.0))
    }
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
        self.disks
            .refresh_specifics(true, DiskRefreshKind::everything());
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
        };

        let memory = MemoryStats {
            total_bytes: self.system.total_memory(),
            used_bytes: self.system.used_memory(),
            available_bytes: self.system.available_memory(),
            swap_total_bytes: self.system.total_swap(),
            swap_used_bytes: self.system.used_swap(),
        };

        let smart_enabled = self.smart_enabled_capable && settings.smart_enabled;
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
            let smart = smart_enabled.then(|| {
                query_smart_health(Path::new(disk.name())).unwrap_or(SmartHealth::Unknown)
            });
            disks.push(DiskStats {
                mount_point: Some(disk.mount_point().to_string_lossy().to_string()),
                total_bytes: disk.total_space(),
                used_bytes: disk.total_space().saturating_sub(disk.available_space()),
                read_bps,
                write_bps,
                smart,
                name,
            });
        }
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
            });
        }
        {
            let live: std::collections::HashSet<_> =
                interfaces.iter().map(|i| i.name.clone()).collect();
            self.net_rates.retain(|(name, _)| live.contains(name));
        }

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

        let processes = if gather_processes {
            let top_n = settings.top_n_processes.max(1) as usize;
            let mut processes: Vec<ProcessStats> = self
                .system
                .processes()
                .values()
                .map(to_process_stats)
                .collect();
            sort_processes(&mut processes, ProcessSort::Cpu);
            processes.truncate(top_n);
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
            pressure: self.read_pressure(),
            temperatures: read_hwmon_dir(&self.sys_root.join("class/hwmon")),
            capabilities: self.capabilities(),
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
        let mut processes: Vec<ProcessStats> = self
            .system
            .processes()
            .values()
            .map(to_process_stats)
            .collect();
        sort_processes(&mut processes, sort);
        processes.truncate(limit as usize);
        let ts = now_unix_ms();
        for process in &mut processes {
            process.gpu_pct = self.process_gpu_pct(process.pid, ts);
        }
        Ok(processes)
    }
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

fn now_unix_ms() -> UnixMs {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as UnixMs)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
