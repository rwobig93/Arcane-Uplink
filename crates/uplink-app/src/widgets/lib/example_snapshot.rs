//! A fixed, hand-authored snapshot for the Widgets page's tile previews.
//!
//! Previews only need to look like real data, so nothing here reads the clock or the machine:
//! a preview never flickers and tests never flake. One illustrative GPU is reported so GPU
//! tiles preview with values. Drive discovery (which ids the picker
//! offers) still needs the live feed; this fixture is preview data only.

use uplink_proto::resources::{
    CpuStats, DiskStats, GpuStats, InterfaceStats, MemoryStats, PressureStats,
    ResourceCapabilities, ResourceSnapshot, SystemStats, TemperatureKind, TemperatureReading,
};

use super::tiles::{disk_busy_name_from_tile_id, disk_name_from_tile_id, network_tile_parts};

const GIB: u64 = 1024 * 1024 * 1024;

/// One illustrative drive named `name`; `mount_point` is `None` so tiles label it by name.
fn example_disk(name: &str) -> DiskStats {
    DiskStats {
        name: name.to_owned(),
        mount_point: None,
        total_bytes: 512 * GIB,
        used_bytes: 256 * GIB,
        read_bps: None,
        write_bps: None,
        smart: None,
        busy_pct: Some(12.0),
        is_system: false,
    }
}

/// The preview snapshot. Its one drive is named "C:" only so generic previews have a disk; a
/// drive tile preview goes through [`example_snapshot_for_tile`] instead.
pub fn example_snapshot() -> ResourceSnapshot {
    ResourceSnapshot {
        ts_unix_ms: 0,
        cpu: CpuStats {
            total_pct: 42.0,
            per_core_pct: Vec::new(),
            frequency_mhz: None,
            physical_cores: None,
        },
        memory: MemoryStats {
            total_bytes: 16 * GIB,
            used_bytes: 8 * GIB,
            available_bytes: 8 * GIB,
            swap_total_bytes: 0,
            swap_used_bytes: 0,
            speed_mts: None,
        },
        disks: vec![example_disk("C:")],
        interfaces: vec![InterfaceStats {
            name: "eth0".to_owned(),
            rx_bps: Some(1024.0 * 1024.0),
            tx_bps: Some(256.0 * 1024.0),
            rx_total_bytes: 0,
            tx_total_bytes: 0,
            link_speed_bps: None,
            is_primary: false,
            effective_link_speed: None,
        }],
        gpus: vec![GpuStats {
            index: 0,
            name: "GPU 0".to_owned(),
            util_pct: Some(30.0),
            memory_used_bytes: Some(2 * GIB),
            memory_total_bytes: Some(8 * GIB),
            temperature_c: Some(45.0),
        }],
        top_processes: Vec::new(),
        system: SystemStats {
            uptime_secs: 0,
            load_average: None,
        },
        pressure: Some(PressureStats {
            cpu_some_avg10: 6.0,
            memory_some_avg10: 3.0,
            io_some_avg10: 9.0,
            detail: None,
        }),
        temperatures: vec![TemperatureReading {
            label: "CPU Package".to_owned(),
            celsius: 47.0,
            kind: TemperatureKind::Cpu,
        }],
        capabilities: ResourceCapabilities::default(),
    }
}

/// The preview snapshot for tile `id`: a drive tile gets a synthesised drive under its own
/// name (real drive names are volume labels, often empty), anything else the plain fixture.
pub fn example_snapshot_for_tile(id: &str) -> ResourceSnapshot {
    let mut snapshot = example_snapshot();
    if let Some(name) = disk_name_from_tile_id(id).or_else(|| disk_busy_name_from_tile_id(id)) {
        snapshot.disks = vec![example_disk(name)];
    }
    if let Some((_, Some(adapter))) = network_tile_parts(id) {
        snapshot.interfaces[0].name = adapter.to_owned();
    }
    snapshot
}

#[cfg(test)]
mod tests {
    use super::super::tiles::{
        build_tiles, disk_busy_tile_id, disk_tile_id, STATIC_TILE_IDS, UNKNOWN_VALUE,
    };
    use super::*;
    use crate::config::NetworkRateUnit;

    const UNIT: NetworkRateUnit = NetworkRateUnit::Bits;

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|id| (*id).to_owned()).collect()
    }

    #[test]
    fn is_deterministic() {
        let snapshot = example_snapshot();
        assert_eq!(snapshot.ts_unix_ms, 0);
        let all = ids(&STATIC_TILE_IDS);
        assert_eq!(
            build_tiles(Some(&snapshot), &all, UNIT),
            build_tiles(Some(&example_snapshot()), &all, UNIT)
        );
    }

    #[test]
    fn reports_one_gpu_so_gpu_tiles_preview_with_values() {
        let snapshot = example_snapshot();
        assert_eq!(snapshot.gpus.len(), 1);
        let wanted = ids(&["gpu-load", "gpu-vram", "gpu-temp"]);
        let tiles = build_tiles(Some(&snapshot), &wanted, UNIT);
        let values: Vec<&str> = tiles.iter().map(|t| t.value.as_str()).collect();
        assert_eq!(values, ["30%", "2.0 / 8.0 GiB", "45°C"]);
    }

    #[test]
    fn every_static_tile_resolves_to_a_real_value() {
        let wanted = ids(&STATIC_TILE_IDS);
        let tiles = build_tiles(Some(&example_snapshot()), &wanted, UNIT);
        assert_eq!(tiles.len(), wanted.len());
        for tile in tiles {
            assert_ne!(tile.value, UNKNOWN_VALUE, "{}", tile.id);
        }
    }

    #[test]
    fn carries_one_drive_for_both_drive_tile_families() {
        let snapshot = example_snapshot();
        assert_eq!(snapshot.disks.len(), 1);
        let name = &snapshot.disks[0].name;
        let wanted = vec![disk_tile_id(name), disk_busy_tile_id(name)];
        assert_eq!(build_tiles(Some(&snapshot), &wanted, UNIT).len(), 2);
    }

    #[test]
    fn drive_tiles_resolve_for_any_drive_name_including_an_empty_label() {
        for id in [
            disk_tile_id("Data"),
            disk_busy_tile_id("Data"),
            disk_tile_id(""),
        ] {
            let tiles = build_tiles(
                Some(&example_snapshot_for_tile(&id)),
                std::slice::from_ref(&id),
                UNIT,
            );
            assert_eq!(tiles.len(), 1, "{id}");
            assert_ne!(tiles[0].value, UNKNOWN_VALUE, "{id}");
        }
    }

    #[test]
    fn gpu_tiles_resolve_regardless_of_drive_resolution() {
        let snapshot = example_snapshot_for_tile("gpu-load");
        let tiles = build_tiles(Some(&snapshot), &ids(&["gpu-load"]), UNIT);
        assert_eq!(tiles.len(), 1);
        assert_eq!(tiles[0].value, "30%");
    }
}
