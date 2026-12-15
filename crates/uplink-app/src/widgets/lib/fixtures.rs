//! Snapshot builders for the widget tests.

use uplink_proto::resources::{
    CpuStats, DiskStats, GpuStats, InterfaceStats, MemoryStats, PressureDetail, PressureResource,
    PressureSource, PressureStats, ResourceCapabilities, ResourceSnapshot, SystemStats,
    TemperatureKind, TemperatureReading,
};

pub const GIB: u64 = 1024 * 1024 * 1024;

pub fn snapshot() -> ResourceSnapshot {
    ResourceSnapshot {
        ts_unix_ms: 1,
        cpu: CpuStats {
            total_pct: 42.4,
            per_core_pct: vec![1.0, 2.0, 3.0, 4.0],
            frequency_mhz: None,
            physical_cores: None,
        },
        memory: MemoryStats {
            total_bytes: 16 * GIB,
            used_bytes: 4 * GIB,
            available_bytes: 0,
            swap_total_bytes: 0,
            swap_used_bytes: 0,
            speed_mts: None,
        },
        disks: Vec::new(),
        interfaces: Vec::new(),
        gpus: Vec::new(),
        top_processes: Vec::new(),
        system: SystemStats {
            uptime_secs: 0,
            load_average: None,
        },
        pressure: None,
        temperatures: Vec::new(),
        capabilities: ResourceCapabilities::default(),
    }
}

pub fn disk(name: &str, mount: Option<&str>, total: u64, used: u64) -> DiskStats {
    DiskStats {
        name: name.to_owned(),
        mount_point: mount.map(str::to_owned),
        total_bytes: total,
        used_bytes: used,
        read_bps: None,
        write_bps: None,
        smart: None,
        busy_pct: None,
        is_system: false,
    }
}

pub fn gpu(util: f64, used: u64, total: u64, temp: f64) -> GpuStats {
    GpuStats {
        index: 0,
        name: "GPU 0".to_owned(),
        util_pct: Some(util),
        memory_used_bytes: Some(used),
        memory_total_bytes: Some(total),
        temperature_c: Some(temp),
    }
}

pub fn interface(name: &str, rx: Option<f64>, tx: Option<f64>) -> InterfaceStats {
    InterfaceStats {
        name: name.to_owned(),
        rx_bps: rx,
        tx_bps: tx,
        rx_total_bytes: 0,
        tx_total_bytes: 0,
        link_speed_bps: None,
        is_primary: false,
        effective_link_speed: None,
    }
}

pub fn temperature(label: &str, celsius: f64) -> TemperatureReading {
    temperature_of_kind(label, celsius, TemperatureKind::Other)
}

pub fn temperature_of_kind(label: &str, celsius: f64, kind: TemperatureKind) -> TemperatureReading {
    TemperatureReading {
        label: label.to_owned(),
        celsius,
        kind,
    }
}

/// Pressure readings; `source` fills `detail` so a test can pick the Windows estimate label.
pub fn pressure(cpu: f64, memory: f64, io: f64, source: Option<PressureSource>) -> PressureStats {
    PressureStats {
        cpu_some_avg10: cpu,
        memory_some_avg10: memory,
        io_some_avg10: io,
        detail: source.map(|source| PressureDetail {
            source,
            cpu: PressureResource::default(),
            memory: PressureResource::default(),
            io: PressureResource::default(),
            windows: None,
        }),
    }
}
