//! [`WindowsResourceSampler`]: sysinfo covers CPU/memory/disk/network/
//! process/uptime; PDH plus DXGI (via [`super::gpu::GpuSource`]) cover the
//! GPU, which sysinfo cannot see at all.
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

use super::gpu::{GpuSource, PdhGpuSource};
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
    gpu: Option<Box<dyn GpuSource>>,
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
        let gpu = PdhGpuSource::open()
            .ok()
            .map(|source| Box::new(source) as Box<dyn GpuSource>);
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

        // A failed GPU read is unknown, not "no GPU". `unwrap_or_default()`
        // here used to substitute an empty `Vec<GpuStats>` for the tick while
        // `capabilities.gpu_available` still said `true`, so the widget -
        // which reads `gpus[0]` - lost its tile for that tick and the metric
        // looked like it reset. Every known adapter stays listed with `None`
        // metrics instead, which the UI already renders as "-".
        let (gpus, per_process_gpu) = match &mut self.gpu {
            Some(gpu) => match gpu.sample() {
                Ok(sampled) => sampled,
                Err(err) => {
                    tracing::debug!(error = %err, "GPU sample failed; reporting unknown");
                    (gpu.unknown_snapshot(), HashMap::new())
                }
            },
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
    use uplink_proto::resources::GpuStats;

    use super::super::gpu::ProcessGpuUsage;
    use super::super::pawnio::{PawnIoStatus, PAWNIO_INSTALLER_URL};
    use super::*;

    /// Regression seam for the sampler <-> PawnIO wiring: if `capabilities`
    /// stops deriving `temperatures_available`/`cpu_temps_requires`/
    /// `cpu_temps_action_url` from `PawnIoTemperatureSource::status`, this
    /// fails instead of a real machine silently losing the "requires
    /// PawnIO" CTA.
    fn sampler() -> WindowsResourceSampler {
        sampler_with_gpu(None)
    }

    fn sampler_with_gpu(gpu: Option<Box<dyn GpuSource>>) -> WindowsResourceSampler {
        WindowsResourceSampler {
            system: System::new(),
            disks: Disks::new(),
            networks: Networks::new(),
            disk_rates: CounterRates::new(),
            net_rates: CounterRates::new(),
            gpu,
            temps: PawnIoTemperatureSource::from_status(PawnIoStatus::NotInstalled),
        }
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
