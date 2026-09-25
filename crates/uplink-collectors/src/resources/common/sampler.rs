//! [`ResourceSampler`] and snapshot flattening.

use uplink_proto::query::UnixMs;
use uplink_proto::resources::{
    ProcessSort, ProcessStats, ResourceCapabilities, ResourceMetric, ResourceSettings,
    ResourceSnapshot, SeriesKey,
};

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
    /// `top_processes` (item 7-3); implementations must skip process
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
        let name = Some(disk.name.clone());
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
    for gpu in &snapshot.gpus {
        let index = Some(gpu.index.to_string());
        if let Some(pct) = gpu.util_pct {
            push(ResourceMetric::GpuUtilPct, index.clone(), pct);
        }
        if let Some(bytes) = gpu.memory_used_bytes {
            push(ResourceMetric::GpuMemoryUsedBytes, index, bytes as f64);
        }
    }
    if let Some(load) = snapshot.system.load_average {
        push(ResourceMetric::LoadAverage1m, None, load.one);
    }
    if let Some(pressure) = snapshot.pressure {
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
        CpuStats, DiskStats, GpuStats, MemoryStats, PressureStats, SystemStats,
    };

    fn snapshot() -> ResourceSnapshot {
        ResourceSnapshot {
            ts_unix_ms: 42,
            cpu: CpuStats {
                total_pct: 50.0,
                per_core_pct: vec![40.0, 60.0],
                frequency_mhz: None,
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
                "resources.pressure.cpu_some_avg10",
                "resources.pressure.memory_some_avg10",
                "resources.pressure.io_some_avg10",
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
}
