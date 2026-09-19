//! [`WindowsResourceSampler`]: sysinfo covers CPU/memory/disk/network/
//! process/uptime; PDH (via [`super::gpu::PdhGpuSource`]) covers
//! `\GPU Engine(*)` / `\GPU Process Memory(*)`, which sysinfo cannot see.
//! CPU temperatures come from [`super::pawnio::PawnIoTemperatureSource`],
//! probed once at construction; `System::load_average` is a Unix concept and
//! is always `None` on Windows (see [`ResourceCapabilities::load_average_available`]).

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use sysinfo::{
    CpuRefreshKind, DiskRefreshKind, Disks, MemoryRefreshKind, Networks, ProcessRefreshKind,
    ProcessesToUpdate, RefreshKind, System,
};
use uplink_proto::query::UnixMs;
use uplink_proto::resources::{
    CpuStats, DiskStats, InterfaceStats, MemoryStats, ProcessSort, ProcessStats,
    ResourceCapabilities, ResourceSettings, ResourceSnapshot, SystemStats,
};

use super::gpu::PdhGpuSource;
use super::pawnio::{PawnIoConfig, PawnIoTemperatureSource};
use crate::error::SourceError;
use crate::resources::common::{CounterRates, ResourceSampler};
use crate::service::{BuildError, PillarBuildContext};

/// Disk/network cumulative-counter keys: `(instance name, "r"|"w"/"rx"|"tx")`.
type CounterKey = (String, &'static str);

pub struct WindowsResourceSampler {
    system: System,
    disks: Disks,
    networks: Networks,
    disk_rates: CounterRates<CounterKey>,
    net_rates: CounterRates<CounterKey>,
    gpu: Option<PdhGpuSource>,
    temps: PawnIoTemperatureSource,
}

impl WindowsResourceSampler {
    pub fn new(_ctx: &PillarBuildContext) -> Result<Self, BuildError> {
        let refresh = RefreshKind::nothing()
            .with_cpu(CpuRefreshKind::everything())
            .with_memory(MemoryRefreshKind::everything());
        // PDH is optional: no GPU counters registered (older Windows,
        // policy-restricted) just means `gpu_available: false`, never a
        // hard build failure.
        let gpu = PdhGpuSource::open().ok();
        // Probed once: PawnIO absence/unsupported-CPU is a capability flag,
        // never a build failure, and re-probing every sample would be
        // wasted device/registry IO on every tick.
        let temps = PawnIoTemperatureSource::probe(&PawnIoConfig::default());
        Ok(Self {
            system: System::new_with_specifics(refresh),
            disks: Disks::new(),
            networks: Networks::new(),
            disk_rates: CounterRates::new(),
            net_rates: CounterRates::new(),
            gpu,
            temps,
        })
    }

    fn capabilities(&self) -> ResourceCapabilities {
        let status = self.temps.status();
        ResourceCapabilities {
            cpu_frequency_available: true,
            disk_io_available: true,
            gpu_available: self.gpu.is_some(),
            per_process_gpu_available: self.gpu.is_some(),
            pressure_available: false,
            load_average_available: false,
            temperatures_available: self.temps.temperatures_available(),
            smart_available: false,
            cpu_temps_requires: (!self.temps.temperatures_available()).then(|| status.reason()),
            cpu_temps_action_url: status.action_url().map(str::to_string),
        }
    }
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
            disks.push(DiskStats {
                mount_point: Some(disk.mount_point().to_string_lossy().to_string()),
                total_bytes: disk.total_space(),
                used_bytes: disk.total_space().saturating_sub(disk.available_space()),
                read_bps,
                write_bps,
                smart: None,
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

        let (gpus, per_process_gpu) = match &mut self.gpu {
            Some(gpu) => gpu.sample().unwrap_or_default(),
            None => (Vec::new(), HashMap::new()),
        };

        // Empty when PawnIO/the CPU is unsupported; never an error.
        let temperatures = self.temps.sample();
        let capabilities = self.capabilities();

        let processes = if gather_processes {
            let top_n = settings.top_n_processes.max(1) as usize;
            let mut processes: Vec<ProcessStats> = self
                .system
                .processes()
                .values()
                .map(|p| to_process_stats(p, &per_process_gpu))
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
            pressure: None,
            temperatures,
            capabilities,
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
        let empty = HashMap::new();
        let mut processes: Vec<ProcessStats> = self
            .system
            .processes()
            .values()
            .map(|p| to_process_stats(p, &empty))
            .collect();
        sort_processes(&mut processes, sort);
        processes.truncate(limit as usize);
        Ok(processes)
    }
}

fn to_process_stats(
    process: &sysinfo::Process,
    gpu: &HashMap<u32, super::gpu::ProcessGpuUsage>,
) -> ProcessStats {
    let pid = process.pid().as_u32();
    let gpu_usage = gpu.get(&pid).copied().unwrap_or_default();
    ProcessStats {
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

fn now_unix_ms() -> UnixMs {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as UnixMs)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::super::pawnio::{PawnIoStatus, PAWNIO_INSTALLER_URL};
    use super::*;

    /// Regression seam for the sampler <-> PawnIO wiring: if `capabilities`
    /// stops deriving `temperatures_available`/`cpu_temps_requires`/
    /// `cpu_temps_action_url` from `PawnIoTemperatureSource::status`, this
    /// fails instead of a real machine silently losing the "requires
    /// PawnIO" CTA.
    fn sampler() -> WindowsResourceSampler {
        WindowsResourceSampler {
            system: System::new(),
            disks: Disks::new(),
            networks: Networks::new(),
            disk_rates: CounterRates::new(),
            net_rates: CounterRates::new(),
            gpu: None,
            temps: PawnIoTemperatureSource::from_status(PawnIoStatus::NotInstalled),
        }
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
    fn capabilities_report_pawnio_absent_reason_and_action_url() {
        let sampler = sampler();

        let caps = sampler.capabilities();

        assert!(!caps.temperatures_available);
        assert_eq!(
            caps.cpu_temps_requires,
            Some(PawnIoStatus::NotInstalled.reason())
        );
        assert_eq!(
            caps.cpu_temps_action_url,
            Some(PAWNIO_INSTALLER_URL.to_string())
        );
    }
}
