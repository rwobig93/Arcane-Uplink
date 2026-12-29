//! The demo `resources` pillar: a snapshot synthesised from the catalog at
//! any instant, so the live view, the history charts and the per-app usage
//! history all agree.

use async_trait::async_trait;
use parking_lot::Mutex;
use tokio::sync::mpsc;
use uplink_collectors::resources::common::metric_samples;
use uplink_collectors::service::{BackendContext, PillarBackend};
use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::query::SeriesPoint;
use uplink_proto::resources::{
    Command, ConfigureCommand, CpuSensorFacts, CpuSensorRemedy, CpuSensorState, CpuSensorStatus,
    CpuStats, CpuTempCause, DiskStats, EffectiveLinkSpeed, Event, GpuStats, InterfaceStats,
    LoadAverage, MemoryBreakdown, MemoryStats, PressureDetail, PressureResource, PressureSource,
    PressureStats, PressureWindows, ProcessHistory, ProcessHistoryApp, ProcessHistoryQuery,
    ProcessIoScope, ProcessSort, ProcessStats, ReadCommand, ResourceCapabilities, ResourceSettings,
    ResourceSnapshot, Response, SeriesDescriptor, SeriesHistory, SeriesKey, SmartHealth,
    SystemStats, TemperatureKind, TemperatureReading, Topic, UsageMetric, WindowsPressureFacts,
};

use super::catalog::{DemoApp, APPS};
use super::network::total_rates;
use super::signal::Signal;
use super::stream::periodic;
use super::{DemoClock, DemoVariant};

const GIB: u64 = 1_073_741_824;
const LOGICAL_CPUS: usize = 16;
const UPTIME_BASE_SECS: u64 = 3 * 86_400 + 5 * 3_600;
/// Points a history query is answered with at most; the charts need no more.
const MAX_HISTORY_POINTS: u32 = 400;

const CPU_BASELINE: Signal = Signal::new(1, 3.0, 1.5, 131.0);
const MEMORY_USED: Signal = Signal::new(300, 17.5, 1.2, 977.0);
const SWAP_USED: Signal = Signal::new(301, 0.6, 0.1, 733.0);
const DISK_BUSY: Signal = Signal::new(310, 9.0, 8.0, 71.0);
const GPU_MEMORY: Signal = Signal::new(320, 3.4, 0.5, 411.0);
const CPU_PACKAGE_C: Signal = Signal::new(330, 56.0, 7.0, 97.0);
const BOARD_C: Signal = Signal::new(331, 36.0, 1.5, 313.0);
const STORAGE_C: Signal = Signal::new(332, 43.0, 3.0, 223.0);
const GPU_C: Signal = Signal::new(333, 51.0, 5.0, 127.0);
const PRESSURE: Signal = Signal::new(340, 6.0, 5.0, 89.0);

pub struct DemoResources {
    clock: DemoClock,
    variant: DemoVariant,
    settings: Mutex<ResourceSettings>,
}

impl DemoResources {
    pub fn new(clock: DemoClock, variant: DemoVariant) -> Self {
        Self {
            clock,
            variant,
            settings: Mutex::new(ResourceSettings::default()),
        }
    }
}

fn cpu_machine_pct(ts: i64) -> f64 {
    (APPS.iter().map(|app| app.cpu.at(ts)).sum::<f64>() + CPU_BASELINE.at(ts)).min(100.0)
}

fn app_io_bps(app: &DemoApp, ts: i64) -> f64 {
    app.read_bps.at(ts) + app.write_bps.at(ts)
}

fn process_row(app: &DemoApp, ts: i64) -> ProcessStats {
    let machine_pct = app.cpu.at(ts).min(100.0);
    ProcessStats {
        pid: app.pid,
        start_time_ticks: 133_000_000_000_000_000 + u64::from(app.pid) * 1_000_000,
        name: app.process.to_owned(),
        exe_path: (!app.exe_path.is_empty()).then(|| app.exe_path.to_owned()),
        app_identity_id: Some(app.id.to_owned()),
        cpu_pct: machine_pct * LOGICAL_CPUS as f64,
        memory_bytes: app.memory_bytes(ts),
        disk_read_bps: Some(app.read_bps.at(ts)),
        disk_write_bps: Some(app.write_bps.at(ts)),
        gpu_pct: app.gpu.map(|gpu| gpu.percent_at(ts)),
        ppid: (app.ppid != 0).then_some(app.ppid),
        cpu_total_pct: Some(machine_pct),
        service: app.service_label(),
    }
}

fn processes_at(ts: i64, sort: ProcessSort, limit: usize) -> Vec<ProcessStats> {
    let mut rows: Vec<ProcessStats> = APPS.iter().map(|app| process_row(app, ts)).collect();
    let key = |row: &ProcessStats| -> f64 {
        match sort {
            ProcessSort::Cpu => row.cpu_pct,
            ProcessSort::Memory => row.memory_bytes as f64,
            ProcessSort::DiskIo => {
                row.disk_read_bps.unwrap_or_default() + row.disk_write_bps.unwrap_or_default()
            }
            ProcessSort::Gpu => row.gpu_pct.unwrap_or_default(),
        }
    };
    rows.sort_by(|a, b| key(b).total_cmp(&key(a)).then(a.pid.cmp(&b.pid)));
    rows.truncate(limit);
    rows
}

/// The status the Windows agent reports while PawnIO is not installed.
fn sensor_status(ts: i64, variant: DemoVariant) -> CpuSensorStatus {
    if variant == DemoVariant::NoCpuSensor {
        let cause = CpuTempCause::PawnioMissing;
        return CpuSensorStatus {
            state: CpuSensorState::Off,
            cause: Some(cause.tag()),
            remedy: Some(CpuSensorRemedy::InstallPawnIo.tag()),
            detail: cause.describe(),
            checked_unix_ms: ts,
            ..CpuSensorStatus::default()
        };
    }
    CpuSensorStatus {
        state: CpuSensorState::Reading,
        cause: None,
        remedy: None,
        detail: "Reading the CPU package temperature.".to_owned(),
        facts: CpuSensorFacts {
            driver_version: Some("2.0.1".to_owned()),
            service_state: Some("running".to_owned()),
            device_present: Some(true),
            ..CpuSensorFacts::default()
        },
        checked_unix_ms: ts,
        next_check_unix_ms: None,
    }
}

fn windows(avg10: f64) -> PressureWindows {
    PressureWindows {
        avg10,
        avg60: avg10 * 0.9,
        avg300: avg10 * 0.8,
    }
}

fn pressure_at(ts: i64) -> PressureStats {
    let cpu = (PRESSURE.at(ts) * 0.8).min(100.0);
    let memory = (PRESSURE.at(ts + 17_000) * 0.5).min(100.0);
    let io = (PRESSURE.at(ts + 41_000) * 0.7).min(100.0);
    let resource = |avg10: f64, full: bool| PressureResource {
        some: Some(windows(avg10)),
        full: full.then(|| windows(avg10 * 0.3)),
        ..PressureResource::default()
    };
    PressureStats {
        cpu_some_avg10: cpu,
        memory_some_avg10: memory,
        io_some_avg10: io,
        detail: Some(PressureDetail {
            source: PressureSource::WindowsEstimate,
            cpu: resource(cpu, false),
            memory: resource(memory, true),
            io: resource(io, true),
            windows: Some(WindowsPressureFacts {
                processor_queue_length: Some(cpu / 12.0),
                logical_cpus: LOGICAL_CPUS as u32,
                page_reads_per_sec: Some(memory * 3.0),
                disk_read_latency_ms: Some(0.4 + io / 20.0),
                commit_used_bytes: Some(24 * GIB),
                commit_limit_bytes: Some(40 * GIB),
                available_bytes: Some(14 * GIB),
                busiest_disk: Some("C:".to_owned()),
                busiest_disk_busy_pct: Some(DISK_BUSY.percent_at(ts)),
            }),
        }),
    }
}

/// A Windows-shaped breakdown consistent with the snapshot's memory figures.
fn memory_breakdown_at(ts: i64) -> MemoryBreakdown {
    let total = 32 * GIB;
    let used = (MEMORY_USED.at(ts) * GIB as f64) as u64;
    let available = total - used;
    let modified = GIB / 4;
    let free = available / 4;
    MemoryBreakdown {
        total,
        free: Some(free),
        cache_standby: Some(available - free - modified),
        modified: Some(modified),
        compressed: Some(GIB / 2),
        kernel_paged: Some(GIB * 3 / 4),
        kernel_nonpaged: Some(GIB * 3 / 8),
        sampled_unix_ms: ts,
        ..MemoryBreakdown::default()
    }
}

pub fn snapshot_at(ts: i64, include_processes: bool, variant: DemoVariant) -> ResourceSnapshot {
    let total = cpu_machine_pct(ts);
    let per_core_pct = (0..LOGICAL_CPUS)
        .map(|core| {
            Signal::new(200 + core as u64, total, 14.0, 37.0 + core as f64 * 3.0).percent_at(ts)
        })
        .collect();
    let used = (MEMORY_USED.at(ts) * GIB as f64) as u64;
    let memory_total = 32 * GIB;
    let (tx_bps, rx_bps) = total_rates(ts);
    let link_speed = 2_500_000_000;
    let gpu_pct = APPS
        .iter()
        .filter_map(|app| app.gpu)
        .map(|gpu| gpu.at(ts))
        .sum::<f64>()
        .min(100.0);
    let status = sensor_status(ts, variant);
    let no_cpu_sensor = variant == DemoVariant::NoCpuSensor;
    let mut temperatures = vec![
        TemperatureReading {
            label: "CPU Package".to_owned(),
            celsius: CPU_PACKAGE_C.at(ts),
            kind: TemperatureKind::Cpu,
        },
        TemperatureReading {
            label: "Motherboard".to_owned(),
            celsius: BOARD_C.at(ts),
            kind: TemperatureKind::Board,
        },
        TemperatureReading {
            label: "Fabrikam NVMe 1 TB".to_owned(),
            celsius: STORAGE_C.at(ts),
            kind: TemperatureKind::Storage,
        },
    ];
    if no_cpu_sensor {
        temperatures.retain(|reading| {
            !matches!(reading.kind, TemperatureKind::Cpu | TemperatureKind::Board)
        });
    }
    ResourceSnapshot {
        ts_unix_ms: ts,
        cpu: CpuStats {
            total_pct: total,
            per_core_pct,
            frequency_mhz: Some(3_900 + (total * 8.0) as u64),
            physical_cores: Some(8),
        },
        memory: MemoryStats {
            total_bytes: memory_total,
            used_bytes: used,
            available_bytes: memory_total - used,
            swap_total_bytes: 4 * GIB,
            swap_used_bytes: (SWAP_USED.at(ts) * GIB as f64) as u64,
            speed_mts: Some(5_600),
        },
        disks: vec![
            DiskStats {
                name: "Fabrikam NVMe 1 TB".to_owned(),
                mount_point: Some("C:\\".to_owned()),
                total_bytes: 1_000 * GIB,
                used_bytes: 612 * GIB
                    + (Signal::new(311, 2.0, 1.0, 3_000.0).at(ts) * GIB as f64) as u64,
                read_bps: Some(APPS.iter().map(|app| app.read_bps.at(ts)).sum()),
                write_bps: Some(APPS.iter().map(|app| app.write_bps.at(ts)).sum()),
                smart: Some(SmartHealth::Passed),
                busy_pct: Some(DISK_BUSY.percent_at(ts)),
                is_system: true,
            },
            DiskStats {
                name: "Contoso SATA 2 TB".to_owned(),
                mount_point: Some("D:\\".to_owned()),
                total_bytes: 2_000 * GIB,
                used_bytes: 1_130 * GIB,
                read_bps: Some(Signal::new(312, 120_000.0, 100_000.0, 61.0).at(ts)),
                write_bps: Some(Signal::new(313, 60_000.0, 50_000.0, 67.0).at(ts)),
                smart: Some(SmartHealth::Passed),
                busy_pct: Some(Signal::new(314, 2.0, 2.0, 83.0).percent_at(ts)),
                is_system: false,
            },
        ],
        interfaces: vec![
            InterfaceStats {
                name: "Ethernet".to_owned(),
                rx_bps: Some(rx_bps),
                tx_bps: Some(tx_bps),
                rx_total_bytes: 412 * GIB + (rx_bps as u64) * 600,
                tx_total_bytes: 96 * GIB + (tx_bps as u64) * 600,
                link_speed_bps: Some(link_speed),
                is_primary: true,
                effective_link_speed: Some(EffectiveLinkSpeed::resolve(None, Some(link_speed))),
            },
            InterfaceStats {
                name: "Wi-Fi".to_owned(),
                rx_bps: Some(0.0),
                tx_bps: Some(0.0),
                rx_total_bytes: 2 * GIB,
                tx_total_bytes: GIB / 2,
                link_speed_bps: Some(866_000_000),
                is_primary: false,
                effective_link_speed: Some(EffectiveLinkSpeed::resolve(None, Some(866_000_000))),
            },
        ],
        gpus: vec![GpuStats {
            index: 0,
            name: "Contoso Graphics 4070".to_owned(),
            util_pct: Some(gpu_pct),
            memory_used_bytes: Some((GPU_MEMORY.at(ts) * GIB as f64) as u64),
            memory_total_bytes: Some(12 * GIB),
            temperature_c: Some(GPU_C.at(ts)),
        }],
        top_processes: if include_processes {
            processes_at(ts, ProcessSort::Cpu, 10)
        } else {
            Vec::new()
        },
        system: SystemStats {
            uptime_secs: UPTIME_BASE_SECS + (ts / 1_000 % 86_400) as u64,
            load_average: Some(LoadAverage {
                one: total / 100.0 * LOGICAL_CPUS as f64,
                five: total / 100.0 * LOGICAL_CPUS as f64 * 0.9,
                fifteen: total / 100.0 * LOGICAL_CPUS as f64 * 0.8,
            }),
        },
        pressure: Some(pressure_at(ts)),
        temperatures,
        capabilities: ResourceCapabilities {
            cpu_frequency_available: true,
            disk_io_available: true,
            gpu_available: true,
            per_process_gpu_available: true,
            pressure_available: true,
            load_average_available: false,
            temperatures_available: true,
            smart_available: true,
            cpu_temps_requires: no_cpu_sensor.then(|| CpuTempCause::PawnioMissing.reason()),
            cpu_temps_action_url: None,
            process_io: ProcessIoScope::AllIo,
            cpu_sensor: Some(status),
            ..ResourceCapabilities::default()
        },
    }
}

fn usage_value(app: &DemoApp, metric: UsageMetric, ts: i64) -> f64 {
    match metric {
        UsageMetric::Cpu => app.cpu.at(ts).min(100.0),
        UsageMetric::Memory => app.memory_bytes(ts) as f64,
        UsageMetric::Io | UsageMetric::Network => app_io_bps(app, ts),
        UsageMetric::Gpu => app.gpu.map_or(0.0, |gpu| gpu.percent_at(ts)),
        UsageMetric::GpuMemory => app.gpu.map_or(0.0, |gpu| {
            gpu.percent_at(ts) / 100.0 * GPU_MEMORY.at(ts) * GIB as f64
        }),
    }
}

fn app_kind(app: &DemoApp) -> &'static str {
    if app.exe_path.is_empty() {
        "system"
    } else if app.services.is_empty() {
        "app"
    } else {
        "service"
    }
}

fn process_history(query: &ProcessHistoryQuery) -> ProcessHistory {
    let buckets = query.max_buckets.clamp(1, MAX_HISTORY_POINTS) as i64;
    let step = (query.range.duration_ms() / buckets).max(1_000);
    let starts: Vec<i64> = (0..buckets)
        .map(|i| query.range.start_unix_ms + i * step)
        .collect();
    let series = |app: &DemoApp| -> Vec<Option<f64>> {
        starts
            .iter()
            .map(|start| Some(usage_value(app, query.metric, start + step / 2)))
            .collect()
    };
    let mut apps: Vec<ProcessHistoryApp> = APPS
        .iter()
        .filter(|app| {
            !matches!(query.metric, UsageMetric::Gpu | UsageMetric::GpuMemory) || app.gpu.is_some()
        })
        .map(|app| {
            let values = series(app);
            let present: Vec<f64> = values.iter().flatten().copied().collect();
            ProcessHistoryApp {
                key: app.id.to_owned(),
                label: app.process.to_owned(),
                kind: app_kind(app).to_owned(),
                exe_path: (!app.exe_path.is_empty()).then(|| app.exe_path.to_owned()),
                service: app.service_label(),
                average: present.iter().sum::<f64>() / present.len().max(1) as f64,
                peak: present.iter().copied().fold(0.0, f64::max),
                values,
            }
        })
        .collect();
    apps.sort_by(|a, b| b.average.total_cmp(&a.average));
    let sum = |apps: &[ProcessHistoryApp]| -> Vec<Option<f64>> {
        (0..starts.len())
            .map(|i| Some(apps.iter().filter_map(|app| app.values[i]).sum()))
            .collect()
    };
    let total = sum(&apps);
    let kept = (query.top as usize).min(apps.len());
    let rest = apps.split_off(kept);
    let other = sum(&rest);
    ProcessHistory {
        metric: query.metric,
        bucket_ms: step,
        buckets: starts,
        apps,
        other,
        total,
        io_scope: ProcessIoScope::AllIo,
        recording: true,
    }
}

impl DemoResources {
    fn history(
        &self,
        series: &SeriesKey,
        range: uplink_proto::query::TimeRange,
        max: u32,
    ) -> SeriesHistory {
        let points = max.clamp(2, MAX_HISTORY_POINTS) as i64;
        let step = (range.duration_ms() / points).max(1_000);
        let mut out = Vec::new();
        let mut ts = range.start_unix_ms;
        while ts < range.end_unix_ms {
            if let Some(sample) = metric_samples(&snapshot_at(ts, false, self.variant))
                .into_iter()
                .find(|sample| &sample.key == series)
            {
                out.push(SeriesPoint {
                    ts_unix_ms: ts,
                    value: sample.value,
                });
            }
            ts += step;
        }
        SeriesHistory {
            key: series.clone(),
            points: out,
        }
    }
}

#[async_trait]
impl PillarBackend for DemoResources {
    type Command = Command;
    type Topic = Topic;

    async fn handle(
        &self,
        command: Command,
        _ctx: &BackendContext,
    ) -> Result<Response, RemoteError> {
        let now = self.clock.now_ms();
        match command {
            Command::Read(ReadCommand::Snapshot) => Ok(Response::Snapshot(Box::new(snapshot_at(
                now,
                true,
                self.variant,
            )))),
            Command::Read(ReadCommand::ListSeries) => Ok(Response::Series(
                metric_samples(&snapshot_at(now, false, self.variant))
                    .into_iter()
                    .map(|sample| SeriesDescriptor {
                        unit: sample.key.metric.unit().to_owned(),
                        key: sample.key,
                    })
                    .collect(),
            )),
            Command::Read(ReadCommand::History { series, query }) => Ok(Response::History(
                self.history(&series, query.range, query.effective_max_points()),
            )),
            Command::Read(ReadCommand::Processes { sort, limit }) => {
                Ok(Response::Processes(processes_at(now, sort, limit as usize)))
            }
            Command::Read(ReadCommand::Settings) => {
                Ok(Response::Settings(self.settings.lock().clone()))
            }
            Command::Read(ReadCommand::ProbeCpuSensor) => {
                Ok(Response::CpuSensor(sensor_status(now, self.variant)))
            }
            Command::Read(ReadCommand::ProcessHistory(query)) => {
                query
                    .validate()
                    .map_err(|message| RemoteError::new(ErrorCode::BadRequest, message))?;
                Ok(Response::ProcessHistory(process_history(&query)))
            }
            Command::Read(ReadCommand::MemoryBreakdown) => {
                Ok(Response::MemoryBreakdown(memory_breakdown_at(now)))
            }
            Command::Configure(ConfigureCommand::SetSettings(settings)) => {
                settings
                    .validate()
                    .map_err(|message| RemoteError::new(ErrorCode::BadRequest, message))?;
                *self.settings.lock() = settings;
                Ok(Response::Ack)
            }
        }
    }

    async fn subscribe(
        &self,
        topic: Topic,
        _ctx: &BackendContext,
    ) -> Result<mpsc::Receiver<Event>, RemoteError> {
        let Topic::Snapshot {
            interval_ms,
            include_processes,
        } = topic;
        let (clock, variant) = (self.clock, self.variant);
        Ok(periodic(interval_ms, move || {
            Event::Snapshot(Box::new(snapshot_at(
                clock.now_ms(),
                include_processes,
                variant,
            )))
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TS: i64 = 1_800_000_000_000;

    #[test]
    fn the_standard_machine_reads_the_cpu_temperature() {
        let snapshot = snapshot_at(TS, false, DemoVariant::Standard);
        assert!(snapshot
            .temperatures
            .iter()
            .any(|reading| reading.kind == TemperatureKind::Cpu));
        assert_eq!(snapshot.capabilities.cpu_temps_requires, None);
        let sensor = snapshot.capabilities.cpu_sensor.unwrap();
        assert_eq!(sensor.state, CpuSensorState::Reading);
    }

    #[test]
    fn the_no_cpu_sensor_machine_reports_pawnio_missing_like_the_windows_agent() {
        let snapshot = snapshot_at(TS, false, DemoVariant::NoCpuSensor);
        assert!(snapshot
            .temperatures
            .iter()
            .all(|reading| !matches!(reading.kind, TemperatureKind::Cpu | TemperatureKind::Board)));
        assert!(snapshot.capabilities.temperatures_available);
        let reason = snapshot.capabilities.cpu_temps_requires.unwrap();
        assert_eq!(
            CpuTempCause::parse(&reason).map(|(cause, _)| cause),
            Some(CpuTempCause::PawnioMissing)
        );
        let sensor = snapshot.capabilities.cpu_sensor.unwrap();
        assert_eq!(sensor.state, CpuSensorState::Off);
        assert_eq!(sensor.cause.as_deref(), Some("pawnio_missing"));
        assert_eq!(
            sensor.remedy.as_deref().and_then(CpuSensorRemedy::parse),
            Some(CpuSensorRemedy::InstallPawnIo)
        );
        assert_eq!(sensor, sensor_status(TS, DemoVariant::NoCpuSensor));
    }
}
