//! Derived readings for the overview HUD. `None` always means unknown; callers show an empty
//! state and never a fabricated zero.

use uplink_proto::resources::{
    DiskStats, EffectiveLinkSpeed, InterfaceStats, LinkSpeedSource, ResourceMetric,
    ResourceSnapshot, SeriesKey, DEFAULT_LINK_SPEED_BPS,
};

pub fn cpu_percent(snapshot: &ResourceSnapshot) -> Option<f64> {
    Some(snapshot.cpu.total_pct).filter(|v| v.is_finite())
}

pub fn memory_percent(snapshot: &ResourceSnapshot) -> Option<f64> {
    let memory = &snapshot.memory;
    (memory.total_bytes > 0).then(|| memory.used_bytes as f64 / memory.total_bytes as f64 * 100.0)
}

/// The disk the Disk gauge tracks: the mount point chosen in settings when set, else the system
/// disk. `None` when nothing matches (no system disk reported, or the chosen mount point is gone).
pub fn selected_disk<'a>(
    snapshot: &'a ResourceSnapshot,
    overview_disk: Option<&str>,
) -> Option<&'a DiskStats> {
    match overview_disk {
        Some(mount) => snapshot
            .disks
            .iter()
            .find(|disk| disk.mount_point.as_deref() == Some(mount))
            .or_else(|| legacy_disk_by_label(snapshot, mount)),
        None => snapshot.disks.iter().find(|disk| disk.is_system),
    }
}

/// A stored `overview_disk` written before disks were keyed by mount point holds the volume
/// label. It still selects a disk when exactly one disk carries that label.
pub fn legacy_disk_by_label<'a>(
    snapshot: &'a ResourceSnapshot,
    label: &str,
) -> Option<&'a DiskStats> {
    let mut matching = snapshot.disks.iter().filter(|disk| disk.name == label);
    let first = matching.next()?;
    matching.next().is_none().then_some(first)
}

/// I/O busy share of the selected disk (not how full it is).
pub fn disk_busy_percent(snapshot: &ResourceSnapshot, overview_disk: Option<&str>) -> Option<f64> {
    selected_disk(snapshot, overview_disk)?.busy_pct
}

/// Stored `DiskBusyPct` series of the selected disk, keyed by `DiskStats::series_instance`
/// (mount point on Windows, device name elsewhere). Only returned when that key is non-empty and
/// unique among the snapshot's disks; a shared or empty key would seed the gauge from another
/// disk's history.
pub fn disk_busy_series_key(
    snapshot: &ResourceSnapshot,
    overview_disk: Option<&str>,
) -> Option<SeriesKey> {
    let disk = selected_disk(snapshot, overview_disk)?;
    let instance = disk.series_instance();
    if instance.is_empty() {
        return None;
    }
    let sharing = snapshot
        .disks
        .iter()
        .filter(|candidate| candidate.series_instance() == instance)
        .count();
    (sharing == 1).then(|| SeriesKey::new(ResourceMetric::DiskBusyPct, Some(instance.to_owned())))
}

/// The interface carrying the default route.
pub fn primary_interface(snapshot: &ResourceSnapshot) -> Option<&InterfaceStats> {
    snapshot.interfaces.iter().find(|iface| iface.is_primary)
}

/// Link utilisation of the primary interface, 0-100.
pub fn network_util_percent(snapshot: &ResourceSnapshot) -> Option<f64> {
    primary_interface(snapshot)?.link_util_pct()
}

/// Caption under the Network gauge: interface name plus effective link speed and its origin.
pub fn network_ring_detail(snapshot: &ResourceSnapshot) -> Option<String> {
    let iface = primary_interface(snapshot)?;
    let (bps, source) = match iface.effective_link_speed {
        Some(EffectiveLinkSpeed { bps, source }) => (bps, link_speed_source_label(source)),
        None => (DEFAULT_LINK_SPEED_BPS, "assumed"),
    };
    Some(format!(
        "{} \u{b7} {} ({source})",
        iface.name,
        format_mbps(bps)
    ))
}

fn link_speed_source_label(source: LinkSpeedSource) -> &'static str {
    match source {
        LinkSpeedSource::Override => "set by you",
        LinkSpeedSource::Reported => "detected",
        LinkSpeedSource::Default => "assumed",
    }
}

/// `1,000 Mbps` style: thousands separators, at most three decimals.
fn format_mbps(bps: u64) -> String {
    let milli = (bps + 500) / 1000;
    let whole = milli / 1000;
    let fraction = milli % 1000;
    let mut text = group_thousands(whole);
    if fraction > 0 {
        let digits = format!("{fraction:03}");
        text.push('.');
        text.push_str(digits.trim_end_matches('0'));
    }
    format!("{text} Mbps")
}

/// Formats a count with comma grouping, e.g. `1,234`.
pub fn group_thousands(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Busiest reported GPU, matching the agent's max-across-adapters aggregate series.
pub fn gpu_percent(snapshot: &ResourceSnapshot) -> Option<f64> {
    snapshot
        .gpus
        .iter()
        .filter_map(|gpu| gpu.util_pct)
        .filter(|v| v.is_finite())
        .reduce(f64::max)
}

/// Video memory in use across every GPU that reports both figures.
pub fn vram_percent(snapshot: &ResourceSnapshot) -> Option<f64> {
    let (used, total) = snapshot
        .gpus
        .iter()
        .filter_map(|gpu| Some((gpu.memory_used_bytes?, gpu.memory_total_bytes?)))
        .fold((0_u64, 0_u64), |(u, t), (used, total)| {
            (u.saturating_add(used), t.saturating_add(total))
        });
    (total > 0).then(|| used as f64 / total as f64 * 100.0)
}

/// Whether any GPU reports a memory total, so the video memory gauge has something to show.
pub fn has_vram(snapshot: &ResourceSnapshot) -> bool {
    snapshot
        .gpus
        .iter()
        .any(|gpu| gpu.memory_total_bytes.is_some_and(|total| total > 0))
}

#[cfg(test)]
pub(crate) mod tests {
    use uplink_proto::resources::{
        CpuStats, GpuStats, MemoryStats, ResourceCapabilities, SystemStats,
    };

    use super::*;

    pub(crate) fn disk(name: &str, mount: &str, is_system: bool) -> DiskStats {
        DiskStats {
            name: name.into(),
            mount_point: Some(mount.into()),
            total_bytes: 1000,
            used_bytes: 500,
            read_bps: None,
            write_bps: None,
            smart: None,
            busy_pct: None,
            is_system,
        }
    }

    pub(crate) fn iface(name: &str) -> InterfaceStats {
        InterfaceStats {
            name: name.into(),
            rx_bps: None,
            tx_bps: None,
            rx_total_bytes: 0,
            tx_total_bytes: 0,
            link_speed_bps: None,
            is_primary: false,
            effective_link_speed: None,
        }
    }

    pub(crate) fn gpu(util: Option<f64>) -> GpuStats {
        GpuStats {
            index: 0,
            name: "gpu0".into(),
            util_pct: util,
            memory_used_bytes: None,
            memory_total_bytes: None,
            temperature_c: None,
        }
    }

    pub(crate) fn snapshot() -> ResourceSnapshot {
        ResourceSnapshot {
            ts_unix_ms: 0,
            cpu: CpuStats {
                total_pct: 10.0,
                per_core_pct: vec![10.0],
                frequency_mhz: None,
                physical_cores: None,
            },
            memory: MemoryStats {
                total_bytes: 1000,
                used_bytes: 250,
                available_bytes: 750,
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

    #[test]
    fn cpu_reads_straight_through() {
        let mut s = snapshot();
        s.cpu.total_pct = 55.0;
        assert_eq!(cpu_percent(&s), Some(55.0));
    }

    #[test]
    fn memory_is_used_over_total_and_unknown_without_a_total() {
        assert_eq!(memory_percent(&snapshot()), Some(25.0));
        let mut s = snapshot();
        s.memory.total_bytes = 0;
        s.memory.used_bytes = 0;
        assert_eq!(memory_percent(&s), None);
    }

    #[test]
    fn selected_disk_defaults_to_the_system_disk() {
        let mut s = snapshot();
        s.disks = vec![disk("data", "/data", false), disk("os", "/", true)];
        assert_eq!(selected_disk(&s, None).unwrap().name, "os");
    }

    #[test]
    fn a_legacy_label_still_selects_a_unique_disk() {
        let mut s = snapshot();
        s.disks = vec![disk("Data", "D:\\", false), disk("Twin", "E:\\", false)];
        assert_eq!(selected_disk(&s, Some("Data")).unwrap().name, "Data");
        s.disks.push(disk("Twin", "F:\\", false));
        assert!(selected_disk(&s, Some("Twin")).is_none());
        assert_eq!(
            selected_disk(&s, Some("E:\\"))
                .unwrap()
                .mount_point
                .as_deref(),
            Some("E:\\")
        );
    }

    #[test]
    fn busy_series_is_keyed_by_mount_point_even_with_duplicate_or_empty_labels() {
        let mut s = snapshot();
        s.disks = vec![disk("", "C:\\", true), disk("", "D:\\", false)];
        let key = disk_busy_series_key(&s, Some("D:\\")).unwrap();
        assert_eq!(key.instance.as_deref(), Some("D:\\"));
        assert_eq!(
            disk_busy_series_key(&s, None).unwrap().instance.as_deref(),
            Some("C:\\")
        );
    }

    #[test]
    fn selected_disk_prefers_the_chosen_mount_point() {
        let mut s = snapshot();
        s.disks = vec![disk("data", "/data", false), disk("os", "/", true)];
        assert_eq!(selected_disk(&s, Some("/data")).unwrap().name, "data");
    }

    #[test]
    fn selected_disk_is_none_when_the_mount_is_gone_or_no_system_disk() {
        let mut s = snapshot();
        s.disks = vec![disk("data", "/data", false)];
        assert!(selected_disk(&s, Some("/missing")).is_none());
        assert!(selected_disk(&s, None).is_none());
    }

    #[test]
    fn disk_busy_reads_io_busy_not_capacity() {
        let mut s = snapshot();
        let mut d = disk("os", "/", true);
        d.used_bytes = 999;
        d.busy_pct = Some(37.5);
        s.disks = vec![d];
        assert_eq!(disk_busy_percent(&s, None), Some(37.5));
    }

    #[test]
    fn disk_busy_is_unknown_until_reported() {
        let mut s = snapshot();
        s.disks = vec![disk("os", "/", true)];
        assert_eq!(disk_busy_percent(&s, None), None);
    }

    #[test]
    fn disk_series_key_needs_a_unique_non_empty_name() {
        let mut s = snapshot();
        s.disks = vec![disk("C-drive", "/", true)];
        assert_eq!(
            disk_busy_series_key(&s, None),
            Some(SeriesKey::new(
                ResourceMetric::DiskBusyPct,
                Some("C-drive".into())
            ))
        );

        s.disks = vec![disk("", "/", true)];
        assert_eq!(disk_busy_series_key(&s, None), None);

        s.disks = vec![disk("Data", "/", true), disk("Data", "/other", false)];
        assert_eq!(disk_busy_series_key(&s, None), None);

        assert_eq!(disk_busy_series_key(&snapshot(), None), None);
    }

    #[test]
    fn network_is_unknown_without_a_primary_or_before_both_rates() {
        let mut s = snapshot();
        let mut other = iface("eth0");
        other.rx_bps = Some(1.0);
        other.tx_bps = Some(1.0);
        s.interfaces = vec![other];
        assert!(primary_interface(&s).is_none());
        assert_eq!(network_util_percent(&s), None);

        let mut primary = iface("eth0");
        primary.is_primary = true;
        s.interfaces = vec![primary];
        assert_eq!(network_util_percent(&s), None);
    }

    #[test]
    fn network_util_is_clamped_and_uses_effective_speed() {
        let mut s = snapshot();
        let mut primary = iface("eth0");
        primary.is_primary = true;
        primary.rx_bps = Some(12_500_000.0);
        primary.tx_bps = Some(12_500_000.0);
        primary.effective_link_speed = Some(EffectiveLinkSpeed {
            bps: 1_000_000_000,
            source: LinkSpeedSource::Reported,
        });
        s.interfaces = vec![primary.clone()];
        assert!((network_util_percent(&s).unwrap() - 20.0).abs() < 1e-9);

        primary.rx_bps = Some(125_000_000.0);
        primary.tx_bps = Some(125_000_000.0);
        s.interfaces = vec![primary];
        assert_eq!(network_util_percent(&s), Some(100.0));
    }

    #[test]
    fn network_util_falls_back_to_one_gigabit() {
        let mut s = snapshot();
        let mut primary = iface("eth0");
        primary.is_primary = true;
        primary.rx_bps = Some(62_500_000.0);
        primary.tx_bps = Some(0.0);
        s.interfaces = vec![primary];
        assert!((network_util_percent(&s).unwrap() - 50.0).abs() < 1e-9);
    }

    #[test]
    fn ring_detail_names_interface_speed_and_source() {
        let mut s = snapshot();
        assert_eq!(network_ring_detail(&s), None);

        let mut primary = iface("Ethernet");
        primary.is_primary = true;
        primary.effective_link_speed = Some(EffectiveLinkSpeed {
            bps: 10_000_000_000,
            source: LinkSpeedSource::Reported,
        });
        s.interfaces = vec![primary];
        assert_eq!(
            network_ring_detail(&s).as_deref(),
            Some("Ethernet \u{b7} 10,000 Mbps (detected)")
        );

        let mut overridden = iface("eth1");
        overridden.is_primary = true;
        overridden.effective_link_speed = Some(EffectiveLinkSpeed {
            bps: 2_000_000_000,
            source: LinkSpeedSource::Override,
        });
        s.interfaces = vec![overridden];
        assert_eq!(
            network_ring_detail(&s).as_deref(),
            Some("eth1 \u{b7} 2,000 Mbps (set by you)")
        );

        let mut defaulted = iface("eth2");
        defaulted.is_primary = true;
        s.interfaces = vec![defaulted];
        assert_eq!(
            network_ring_detail(&s).as_deref(),
            Some("eth2 \u{b7} 1,000 Mbps (assumed)")
        );
    }

    #[test]
    fn mbps_keeps_up_to_three_decimals() {
        assert_eq!(format_mbps(100_000_000), "100 Mbps");
        assert_eq!(format_mbps(2_500_000), "2.5 Mbps");
        assert_eq!(format_mbps(1_234_567), "1.235 Mbps");
    }

    #[test]
    fn gpu_is_the_busiest_reported_adapter() {
        let mut s = snapshot();
        s.gpus = vec![gpu(Some(10.0)), gpu(Some(80.0)), gpu(Some(30.0))];
        assert_eq!(gpu_percent(&s), Some(80.0));
    }

    #[test]
    fn gpu_is_unknown_without_an_adapter_or_a_reading() {
        let mut s = snapshot();
        assert_eq!(gpu_percent(&s), None);
        s.gpus = vec![gpu(None)];
        assert_eq!(gpu_percent(&s), None);
    }

    #[test]
    fn vram_sums_adapters_that_report_both_figures() {
        let mut s = snapshot();
        let mut a = gpu(None);
        a.memory_used_bytes = Some(2);
        a.memory_total_bytes = Some(8);
        let mut b = gpu(None);
        b.memory_used_bytes = Some(6);
        b.memory_total_bytes = Some(8);
        s.gpus = vec![a, b, gpu(None)];
        assert_eq!(vram_percent(&s), Some(50.0));
        assert!(has_vram(&s));

        s.gpus = vec![gpu(Some(5.0))];
        assert_eq!(vram_percent(&s), None);
        assert!(!has_vram(&s));
    }
}
