//! [`ResourceSampler`] and snapshot flattening.

use uplink_proto::query::UnixMs;
use uplink_proto::resources::{
    CpuSensorStatus, ProcessSort, ProcessStats, ResourceCapabilities, ResourceMetric,
    ResourceSettings, ResourceSnapshot, SeriesKey,
};

use super::process_usage::ProcessUsageTick;
use crate::error::SourceError;

/// Per-OS resource snapshot producer (sysinfo + PDH/NVML on Windows,
/// sysinfo + procfs/PSI/hwmon/DRM on Linux).
///
/// Synchronous by design: sampling is blocking OS I/O, so the service calls
/// it from `tokio::task::spawn_blocking` on its interval. `&mut self` lets
/// implementations keep previous counters for rate computation.
pub trait ResourceSampler: Send {
    fn capabilities(&self) -> ResourceCapabilities;

    /// One snapshot. Must only refresh what `settings` asks for (top-N
    /// processes, GPU/SMART toggles) - never the full process table.
    /// `gather_processes` is `false` when no current subscriber wants
    /// `top_processes`; implementations must skip process
    /// enumeration entirely in that case rather than gather and discard it,
    /// and return an empty `top_processes`.
    fn sample(
        &mut self,
        settings: &ResourceSettings,
        gather_processes: bool,
    ) -> Result<ResourceSnapshot, SourceError>;

    /// On-demand process table, refreshing only the returned rows' details.
    fn processes(
        &mut self,
        sort: ProcessSort,
        limit: u32,
    ) -> Result<Vec<ProcessStats>, SourceError>;

    /// Cumulative counters of every process for per-app usage history;
    /// `Ok(None)` where the platform has no source.
    fn process_usage(&mut self) -> Result<Option<ProcessUsageTick>, SourceError> {
        Ok(None)
    }

    /// Re-probes the CPU package sensor now and returns its status; `None` where the platform
    /// has no such sensor check.
    fn probe_cpu_sensor(&mut self) -> Option<CpuSensorStatus> {
        None
    }
}

/// One value for one store series.
#[derive(Debug, Clone, PartialEq)]
pub struct MetricSample {
    pub key: SeriesKey,
    pub value: f64,
    pub ts_unix_ms: UnixMs,
}

/// Flattens a snapshot into the series persisted to the store and fed to
/// the alert engine (`AlertInput::Metric`). Absent values (`None`) produce
/// no sample. Order is stable.
pub fn metric_samples(snapshot: &ResourceSnapshot) -> Vec<MetricSample> {
    let ts = snapshot.ts_unix_ms;
    let mut out = Vec::new();
    let mut push = |metric, instance: Option<String>, value: f64| {
        out.push(MetricSample {
            key: SeriesKey::new(metric, instance),
            value,
            ts_unix_ms: ts,
        });
    };

    push(ResourceMetric::CpuTotalPct, None, snapshot.cpu.total_pct);
    for (core, pct) in snapshot.cpu.per_core_pct.iter().enumerate() {
        push(ResourceMetric::CpuCorePct, Some(core.to_string()), *pct);
    }
    if let Some(mhz) = snapshot.cpu.frequency_mhz {
        push(ResourceMetric::CpuFrequencyMhz, None, mhz as f64);
    }
    push(
        ResourceMetric::MemoryUsedBytes,
        None,
        snapshot.memory.used_bytes as f64,
    );
    push(
        ResourceMetric::SwapUsedBytes,
        None,
        snapshot.memory.swap_used_bytes as f64,
    );
    for disk in &snapshot.disks {
        let name = Some(disk.series_instance().to_owned());
        push(
            ResourceMetric::DiskUsedBytes,
            name.clone(),
            disk.used_bytes as f64,
        );
        if let Some(bps) = disk.read_bps {
            push(ResourceMetric::DiskReadBps, name.clone(), bps);
        }
        if let Some(bps) = disk.write_bps {
            push(ResourceMetric::DiskWriteBps, name.clone(), bps);
        }
        if let Some(pct) = disk.busy_pct {
            push(ResourceMetric::DiskBusyPct, name, pct);
        }
    }
    for iface in &snapshot.interfaces {
        let name = Some(iface.name.clone());
        if let Some(bps) = iface.rx_bps {
            push(ResourceMetric::NetRxBps, name.clone(), bps);
        }
        if let Some(bps) = iface.tx_bps {
            push(ResourceMetric::NetTxBps, name, bps);
        }
    }
    // One overview series for the primary interface's link utilisation, so
    // the ring seeds from history. Absent without a primary interface or
    // before its second sample - never a fabricated 0.
    if let Some(pct) = snapshot
        .interfaces
        .iter()
        .find(|iface| iface.is_primary)
        .and_then(|iface| iface.link_util_pct())
    {
        push(ResourceMetric::NetworkUtilPct, None, pct);
    }
    for gpu in &snapshot.gpus {
        let index = Some(gpu.index.to_string());
        if let Some(pct) = gpu.util_pct {
            push(ResourceMetric::GpuUtilPct, index.clone(), pct);
        }
        if let Some(bytes) = gpu.memory_used_bytes {
            push(ResourceMetric::GpuMemoryUsedBytes, index, bytes as f64);
        }
        if let Some(celsius) = gpu.temperature_c {
            push(
                ResourceMetric::TemperatureCelsius,
                Some(format!("GPU {}", gpu.index)),
                celsius,
            );
        }
    }
    // Aggregate overview series: the busiest adapter. The OS samplers list
    // hardware adapters only (Windows drops `DXGI_ADAPTER_FLAG_SOFTWARE`), so
    // this is the max across non-software adapters. Absent when no adapter
    // reported a value this tick.
    if let Some(busiest) = snapshot
        .gpus
        .iter()
        .filter_map(|gpu| gpu.util_pct)
        .reduce(f64::max)
    {
        push(ResourceMetric::GpuUtilPct, None, busiest);
    }
    if let Some(load) = snapshot.system.load_average {
        push(ResourceMetric::LoadAverage1m, None, load.one);
    }
    if let Some(pressure) = &snapshot.pressure {
        push(
            ResourceMetric::PressureCpuSomeAvg10,
            None,
            pressure.cpu_some_avg10,
        );
        push(
            ResourceMetric::PressureMemorySomeAvg10,
            None,
            pressure.memory_some_avg10,
        );
        push(
            ResourceMetric::PressureIoSomeAvg10,
            None,
            pressure.io_some_avg10,
        );
        if let Some(detail) = &pressure.detail {
            if let Some(full) = detail.memory.full {
                push(ResourceMetric::PressureMemoryFullAvg10, None, full.avg10);
            }
            if let Some(full) = detail.io.full {
                push(ResourceMetric::PressureIoFullAvg10, None, full.avg10);
            }
        }
    }
    for reading in &snapshot.temperatures {
        push(
            ResourceMetric::TemperatureCelsius,
            Some(reading.label.clone()),
            reading.celsius,
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_proto::resources::{
        CpuStats, DiskStats, EffectiveLinkSpeed, GpuStats, InterfaceStats, MemoryStats,
        PressureDetail, PressureResource, PressureSource, PressureStats, PressureWindows,
        SystemStats, TemperatureReading,
    };

    fn snapshot() -> ResourceSnapshot {
        ResourceSnapshot {
            ts_unix_ms: 42,
            cpu: CpuStats {
                total_pct: 50.0,
                per_core_pct: vec![40.0, 60.0],
                frequency_mhz: None,
                physical_cores: None,
            },
            memory: MemoryStats {
                used_bytes: 8,
                swap_used_bytes: 1,
                ..MemoryStats::default()
            },
            disks: vec![DiskStats {
                name: "sda".into(),
                mount_point: None,
                total_bytes: 10,
                used_bytes: 5,
                read_bps: Some(100.0),
                write_bps: None,
                smart: None,
                busy_pct: Some(37.5),
                is_system: true,
            }],
            interfaces: vec![],
            gpus: vec![GpuStats {
                index: 0,
                name: "gpu".into(),
                util_pct: Some(12.0),
                memory_used_bytes: None,
                memory_total_bytes: None,
                temperature_c: None,
            }],
            top_processes: vec![],
            system: SystemStats {
                uptime_secs: 1,
                load_average: None,
            },
            pressure: Some(PressureStats {
                cpu_some_avg10: 1.0,
                memory_some_avg10: 2.0,
                io_some_avg10: 3.0,
                detail: None,
            }),
            temperatures: vec![],
            capabilities: ResourceCapabilities::default(),
        }
    }

    #[test]
    fn flattens_present_values_only() {
        let names: Vec<_> = metric_samples(&snapshot())
            .iter()
            .map(|s| {
                assert_eq!(s.ts_unix_ms, 42);
                s.key.series_name()
            })
            .collect();
        assert_eq!(
            names,
            vec![
                "resources.cpu.total_pct",
                "resources.cpu.core_pct[0]",
                "resources.cpu.core_pct[1]",
                "resources.memory.used_bytes",
                "resources.swap.used_bytes",
                "resources.disk.used_bytes[sda]",
                "resources.disk.read_bps[sda]",
                "resources.disk.busy_pct[sda]",
                "resources.gpu.util_pct[0]",
                "resources.gpu.util_pct",
                "resources.pressure.cpu_some_avg10",
                "resources.pressure.memory_some_avg10",
                "resources.pressure.io_some_avg10",
            ]
        );
    }

    #[test]
    fn full_pressure_series_are_emitted_only_when_present() {
        let full = PressureWindows {
            avg10: 7.0,
            avg60: 0.0,
            avg300: 0.0,
        };
        let mut snapshot = snapshot();
        let full_series = |snapshot: &ResourceSnapshot| -> Vec<(String, f64)> {
            metric_samples(snapshot)
                .into_iter()
                .filter(|s| s.key.series_name().contains("_full_"))
                .map(|s| (s.key.series_name(), s.value))
                .collect()
        };
        assert!(full_series(&snapshot).is_empty());

        snapshot.pressure.as_mut().unwrap().detail = Some(PressureDetail {
            source: PressureSource::LinuxSystem,
            cpu: PressureResource::default(),
            memory: PressureResource {
                full: Some(full),
                ..PressureResource::default()
            },
            io: PressureResource::default(),
            windows: None,
        });
        assert_eq!(
            full_series(&snapshot),
            vec![("resources.pressure.memory_full_avg10".to_owned(), 7.0)]
        );
    }

    /// GPU temperature is a sensor series like the thermal-zone readings, so it reaches the
    /// store and the Temperatures section instead of living only in the live snapshot.
    #[test]
    fn gpu_and_thermal_zone_temperatures_become_sensor_series() {
        let mut snapshot = snapshot();
        snapshot.gpus[0].temperature_c = Some(61.0);
        snapshot.temperatures = vec![TemperatureReading {
            label: "Thermal zone (board)".into(),
            celsius: 40.0,
            kind: Default::default(),
        }];
        let temps: Vec<_> = metric_samples(&snapshot)
            .into_iter()
            .filter(|s| s.key.metric == ResourceMetric::TemperatureCelsius)
            .map(|s| (s.key.series_name(), s.value))
            .collect();
        assert_eq!(
            temps,
            vec![
                ("resources.sensor.temperature_c[GPU 0]".to_owned(), 61.0),
                (
                    "resources.sensor.temperature_c[Thermal zone (board)]".to_owned(),
                    40.0
                ),
            ]
        );
    }

    /// Disk busy-percent follows this function's "absent values produce no
    /// sample" contract: a disk whose OS busy-time counter is unavailable
    /// (no second sample yet, no counter, or no correlation to this entry)
    /// contributes no `disk.busy_pct` sample at all, rather than a `0` that
    /// would read as a genuinely idle disk.
    #[test]
    fn an_unknown_disk_busy_percent_produces_no_sample() {
        let mut snapshot = snapshot();
        snapshot.disks[0].busy_pct = None;

        let names: Vec<_> = metric_samples(&snapshot)
            .iter()
            .map(|sample| sample.key.series_name())
            .collect();

        assert!(
            !names
                .iter()
                .any(|name| name.starts_with("resources.disk.busy_pct")),
            "{names:?}"
        );
    }

    fn interface(name: &str, primary: bool, rate: Option<f64>) -> InterfaceStats {
        InterfaceStats {
            name: name.into(),
            rx_bps: rate,
            tx_bps: rate,
            rx_total_bytes: 0,
            tx_total_bytes: 0,
            link_speed_bps: Some(100_000_000),
            is_primary: primary,
            effective_link_speed: Some(EffectiveLinkSpeed::resolve(None, Some(100_000_000))),
        }
    }

    fn samples_named(snapshot: &ResourceSnapshot, name: &str) -> Vec<f64> {
        metric_samples(snapshot)
            .into_iter()
            .filter(|sample| sample.key.series_name() == name)
            .map(|sample| sample.value)
            .collect()
    }

    /// `network.util_pct` follows the primary interface only, and is absent
    /// when there is none.
    #[test]
    fn network_utilisation_is_recorded_for_the_primary_interface_only() {
        let mut snapshot = snapshot();
        // 6.25 MB/s each way on a 100 Mbit/s link: 100 Mbit/s total = 100%.
        snapshot.interfaces = vec![
            interface("wlan0", false, Some(1_000_000.0)),
            interface("eth0", true, Some(6_250_000.0)),
        ];
        assert_eq!(
            samples_named(&snapshot, "resources.network.util_pct"),
            vec![100.0]
        );

        snapshot.interfaces[1].is_primary = false;
        assert!(samples_named(&snapshot, "resources.network.util_pct").is_empty());
    }

    /// `gpu.util_pct` (no instance) is the busiest adapter; adapters with an
    /// unknown value are skipped, and all-unknown records nothing.
    #[test]
    fn gpu_aggregate_is_the_max_across_adapters() {
        let mut snapshot = snapshot();
        let mut second = snapshot.gpus[0].clone();
        second.index = 1;
        second.util_pct = Some(64.0);
        let mut third = snapshot.gpus[0].clone();
        third.index = 2;
        third.util_pct = None;
        snapshot.gpus.extend([second, third]);
        assert_eq!(
            samples_named(&snapshot, "resources.gpu.util_pct"),
            vec![64.0]
        );

        for gpu in &mut snapshot.gpus {
            gpu.util_pct = None;
        }
        assert!(samples_named(&snapshot, "resources.gpu.util_pct").is_empty());
    }
}
