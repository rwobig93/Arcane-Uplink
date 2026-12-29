//! Pure derivation of the summary tiles from pillar data.
//!
//! Every function returns an unknown tile (no value, a reason) rather than a fabricated zero
//! when the data it needs is missing.

use std::sync::Arc;

use uplink_proto::network::{AppTraffic, LiveView};
use uplink_proto::reachability::{TargetState, TargetStatus};
use uplink_proto::resources::{DiskStats, ResourceSnapshot};

use crate::config::NetworkRateUnit;
use crate::format::rate::format_network_rate;
use crate::format::units::format_size;
use crate::kit::badge::Tone;

/// The latest state of one pillar feed as the tiles see it.
#[derive(Debug, Clone, PartialEq)]
pub struct Feed<T> {
    pub data: Option<T>,
    pub degraded: Option<String>,
    pub error: Option<String>,
    pub loading: bool,
}

impl<T> Default for Feed<T> {
    fn default() -> Self {
        Self {
            data: None,
            degraded: None,
            error: None,
            loading: true,
        }
    }
}

impl<T> Feed<T> {
    pub fn with_data(data: T) -> Self {
        Self {
            data: Some(data),
            degraded: None,
            error: None,
            loading: false,
        }
    }

    pub fn set(&mut self, data: T) {
        *self = Self::with_data(data);
    }

    /// The pillar is not served; whatever was shown before is dropped.
    pub fn degrade(&mut self, reason: impl Into<String>) {
        *self = Self {
            data: None,
            degraded: Some(reason.into()),
            error: None,
            loading: false,
        };
    }

    /// A call failed; the previous data stays visible.
    pub fn fail(&mut self, message: impl Into<String>) {
        self.error = Some(message.into());
        self.degraded = None;
        self.loading = false;
    }

    /// Why the value is unknown: the degraded reason, the failure, "Loading..." or "No data yet".
    pub fn unknown_reason(&self) -> String {
        if let Some(reason) = &self.degraded {
            reason.clone()
        } else if let Some(error) = &self.error {
            format!("Could not load ({error})")
        } else if self.loading {
            "Loading...".into()
        } else {
            "No data yet".into()
        }
    }
}

/// What one tile shows.
#[derive(Debug, Clone, PartialEq)]
pub struct TileView {
    pub value: Option<String>,
    /// Secondary figure beneath the value; only ever set alongside a known value.
    pub detail: Option<String>,
    pub tone: Tone,
    /// Why the value is unknown; never set alongside a known value.
    pub reason: Option<String>,
    pub loading: bool,
    /// The number the tile's gauge, bar or sparkline follows (percent, or bytes per second for
    /// the throughput sparkline).
    pub reading: Option<f64>,
}

impl TileView {
    fn unknown(reason: String, loading: bool) -> Self {
        Self {
            value: None,
            detail: None,
            tone: Tone::Neutral,
            reason: Some(reason),
            loading,
            reading: None,
        }
    }

    fn known(value: String, tone: Tone, reading: f64) -> Self {
        Self {
            value: Some(value),
            detail: None,
            tone,
            reason: None,
            loading: false,
            reading: Some(reading),
        }
    }

    fn with_detail(mut self, detail: String) -> Self {
        self.detail = Some(detail);
        self
    }
}

/// Ring thresholds shared with the resources page so the tone agrees there.
pub fn percent_tone(pct: f64) -> Tone {
    if pct >= 90.0 {
        Tone::Danger
    } else if pct >= 70.0 {
        Tone::Warning
    } else {
        Tone::Success
    }
}

fn percent_text(pct: f64) -> String {
    format!("{}%", pct.round() as i64)
}

pub fn cpu_percent(snapshot: &ResourceSnapshot) -> f64 {
    snapshot.cpu.total_pct
}

/// `None` when the snapshot reports no memory total.
pub fn memory_percent(snapshot: &ResourceSnapshot) -> Option<f64> {
    let memory = &snapshot.memory;
    (memory.total_bytes > 0).then(|| memory.used_bytes as f64 / memory.total_bytes as f64 * 100.0)
}

pub fn cpu_tile(feed: &Feed<ResourceSnapshot>) -> TileView {
    match &feed.data {
        Some(snapshot) => {
            let pct = cpu_percent(snapshot);
            TileView::known(percent_text(pct), percent_tone(pct), pct)
        }
        None => TileView::unknown(feed.unknown_reason(), feed.loading),
    }
}

fn format_gib(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / 1024.0_f64.powi(3))
}

/// Percentage as the value, with used and total gigabytes as the detail.
pub fn memory_tile(feed: &Feed<ResourceSnapshot>) -> TileView {
    let known = feed
        .data
        .as_ref()
        .and_then(|snapshot| memory_percent(snapshot).map(|pct| (snapshot, pct)));
    match known {
        Some((snapshot, pct)) => {
            let memory = &snapshot.memory;
            TileView::known(percent_text(pct), percent_tone(pct), pct).with_detail(format!(
                "{} / {} GB",
                format_gib(memory.used_bytes),
                format_gib(memory.total_bytes)
            ))
        }
        None => TileView::unknown(feed.unknown_reason(), feed.loading),
    }
}

/// The disk the ring tracks: the configured mount point when set, else the system disk.
pub fn selected_disk<'a>(
    snapshot: &'a ResourceSnapshot,
    overview_disk: Option<&str>,
) -> Option<&'a DiskStats> {
    crate::features::resources::live::metrics::selected_disk(snapshot, overview_disk)
}

/// Activity share of the selected disk (not how full it is).
pub fn disk_tile(feed: &Feed<ResourceSnapshot>, overview_disk: Option<&str>) -> TileView {
    let Some(snapshot) = &feed.data else {
        return TileView::unknown(feed.unknown_reason(), feed.loading);
    };
    let Some(disk) = selected_disk(snapshot, overview_disk) else {
        return TileView::unknown("Chosen disk not found - check Settings".into(), false);
    };
    let Some(busy) = disk.busy_pct else {
        return TileView::unknown("Disk activity not available yet".into(), false);
    };
    let label = disk
        .mount_point
        .clone()
        .filter(|mount| !mount.is_empty())
        .unwrap_or_else(|| disk.name.clone());
    TileView::known(percent_text(busy), percent_tone(busy), busy)
        .with_detail(format!("{label} activity"))
}

/// How full the selected disk is: used share as the value, used and total size as the detail.
pub fn disk_space_tile(feed: &Feed<ResourceSnapshot>, overview_disk: Option<&str>) -> TileView {
    let Some(snapshot) = &feed.data else {
        return TileView::unknown(feed.unknown_reason(), feed.loading);
    };
    let Some(disk) = selected_disk(snapshot, overview_disk) else {
        return TileView::unknown("Chosen disk not found - check Settings".into(), false);
    };
    if disk.total_bytes == 0 {
        return TileView::unknown("Disk size not available".into(), false);
    }
    let pct = (disk.used_bytes as f64 / disk.total_bytes as f64 * 100.0).clamp(0.0, 100.0);
    let label = disk
        .mount_point
        .clone()
        .filter(|mount| !mount.is_empty())
        .unwrap_or_else(|| disk.name.clone());
    TileView::known(percent_text(pct), percent_tone(pct), pct).with_detail(format!(
        "{} of {} on {label}",
        format_size(Some(disk.used_bytes)),
        format_size(Some(disk.total_bytes))
    ))
}

/// Sums one direction across apps: `None` when no app reports it, `0` when there are no apps.
fn sum_direction(apps: &[AppTraffic], pick: impl Fn(&AppTraffic) -> Option<f64>) -> Option<f64> {
    if apps.is_empty() {
        return Some(0.0);
    }
    apps.iter()
        .filter_map(pick)
        .fold(None, |total, value| Some(total.unwrap_or(0.0) + value))
}

/// Combined throughput as the value, with the up and down split as the detail.
pub fn network_tile(feed: &Feed<Arc<LiveView>>, unit: NetworkRateUnit) -> TileView {
    let Some(live) = &feed.data else {
        return TileView::unknown(feed.unknown_reason(), feed.loading);
    };
    let up = sum_direction(&live.apps, |app| app.tx_bps);
    let down = sum_direction(&live.apps, |app| app.rx_bps);
    let (Some(up), Some(down)) = (up, down) else {
        return TileView::unknown(
            "Network speed needs the Arcane Uplink service".into(),
            false,
        );
    };
    let rate = |value: f64| format_network_rate(Some(value), unit);
    TileView::known(rate(up + down), Tone::Info, up + down).with_detail(format!(
        "\u{2191} {} / \u{2193} {}",
        rate(up),
        rate(down)
    ))
}

fn state_severity(state: TargetState) -> u8 {
    match state {
        TargetState::Up => 0,
        TargetState::Unknown => 1,
        TargetState::Degraded => 2,
        TargetState::Down => 3,
    }
}

fn state_tone(state: TargetState) -> Tone {
    match state {
        TargetState::Up => Tone::Success,
        TargetState::Unknown => Tone::Neutral,
        TargetState::Degraded => Tone::Warning,
        TargetState::Down => Tone::Danger,
    }
}

/// Targets up out of the total, toned by the worst current state.
pub fn reachability_tile(feed: &Feed<Vec<TargetStatus>>) -> TileView {
    let Some(targets) = &feed.data else {
        return TileView::unknown(feed.unknown_reason(), feed.loading);
    };
    if targets.is_empty() {
        return TileView::known("0 / 0".into(), Tone::Neutral, 0.0);
    }
    let up = targets
        .iter()
        .filter(|target| target.state == TargetState::Up)
        .count();
    let worst = targets
        .iter()
        .map(|target| target.state)
        .fold(TargetState::Up, |worst, state| {
            if state_severity(state) > state_severity(worst) {
                state
            } else {
                worst
            }
        });
    TileView::known(
        format!("{up} / {}", targets.len()),
        state_tone(worst),
        up as f64 / targets.len() as f64 * 100.0,
    )
}

#[cfg(test)]
mod tests {
    use uplink_proto::network::{AppRef, CollectionMode, NetworkCapabilities};
    use uplink_proto::reachability::Target;
    use uplink_proto::resources::{CpuStats, MemoryStats, ResourceCapabilities, SystemStats};

    use super::*;

    const GIB: u64 = 1024 * 1024 * 1024;

    fn snapshot(cpu_pct: f64, memory: MemoryStats) -> ResourceSnapshot {
        ResourceSnapshot {
            ts_unix_ms: 0,
            cpu: CpuStats {
                total_pct: cpu_pct,
                per_core_pct: vec![cpu_pct],
                frequency_mhz: None,
                physical_cores: None,
            },
            memory,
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

    fn half_memory() -> MemoryStats {
        MemoryStats {
            total_bytes: 16 * GIB,
            used_bytes: 8 * GIB,
            available_bytes: 8 * GIB,
            ..MemoryStats::default()
        }
    }

    fn disk(name: &str, mount: Option<&str>, busy: Option<f64>, is_system: bool) -> DiskStats {
        DiskStats {
            name: name.into(),
            mount_point: mount.map(Into::into),
            total_bytes: 0,
            used_bytes: 0,
            read_bps: None,
            write_bps: None,
            smart: None,
            busy_pct: busy,
            is_system,
        }
    }

    fn traffic(tx: Option<f64>, rx: Option<f64>) -> AppTraffic {
        AppTraffic {
            app: AppRef {
                app_identity_id: "app-1".into(),
                display_name: "App".into(),
                exe_path: None,
                pid: None,
                services: Vec::new(),
                systemd_unit: None,
                system_process: false,
            },
            tx_bps: tx,
            rx_bps: rx,
            bytes_sent: None,
            bytes_recv: None,
            active_flows: 0,
        }
    }

    fn live(apps: Vec<AppTraffic>) -> Arc<LiveView> {
        Arc::new(LiveView {
            ts_unix_ms: 0,
            window_ms: 1000,
            apps,
            flows: Vec::new(),
            capabilities: NetworkCapabilities {
                mode: CollectionMode::Full,
                byte_counts_available: true,
                all_processes_visible: true,
                dns_names_available: true,
                service_attribution_available: true,
                events_lost: 0,
                degraded_reason: None,
                geoip: Default::default(),
            },
        })
    }

    fn target(state: TargetState) -> TargetStatus {
        TargetStatus {
            target: Target::new("target-1", "example.com"),
            state,
            consecutive_failures: 0,
            last_run: None,
        }
    }

    #[test]
    fn cpu_tile_shows_the_percentage_and_a_threshold_tone() {
        let feed = Feed::with_data(snapshot(95.0, MemoryStats::default()));
        let tile = cpu_tile(&feed);
        assert_eq!(tile.value.as_deref(), Some("95%"));
        assert_eq!(tile.tone, Tone::Danger);
        assert_eq!(tile.reading, Some(95.0));
    }

    #[test]
    fn cpu_tile_is_unknown_with_the_degraded_reason() {
        let mut feed: Feed<ResourceSnapshot> = Feed::default();
        feed.degrade("The Arcane Uplink service is not running");
        let tile = cpu_tile(&feed);
        assert_eq!(tile.value, None);
        assert_eq!(
            tile.reason.as_deref(),
            Some("The Arcane Uplink service is not running")
        );
        assert_eq!(tile.reading, None);
    }

    #[test]
    fn thresholds_tone_warning_and_success() {
        assert_eq!(percent_tone(70.0), Tone::Warning);
        assert_eq!(percent_tone(69.9), Tone::Success);
        assert_eq!(percent_tone(90.0), Tone::Danger);
    }

    #[test]
    fn memory_tile_shows_a_percentage_with_used_and_total_as_detail() {
        let tile = memory_tile(&Feed::with_data(snapshot(0.0, half_memory())));
        assert_eq!(tile.value.as_deref(), Some("50%"));
        assert_eq!(tile.detail.as_deref(), Some("8.0 / 16.0 GB"));
        assert_eq!(tile.tone, Tone::Success);
    }

    #[test]
    fn memory_tile_is_unknown_without_a_reported_total() {
        let mut feed = Feed::with_data(snapshot(0.0, MemoryStats::default()));
        feed.loading = true;
        feed.data = None;
        let tile = memory_tile(&feed);
        assert_eq!(tile.value, None);
        assert_eq!(tile.reason.as_deref(), Some("Loading..."));

        let zero_total = Feed::with_data(snapshot(0.0, MemoryStats::default()));
        assert_eq!(memory_tile(&zero_total).value, None);
    }

    #[test]
    fn network_tile_combines_throughput_and_splits_the_detail() {
        let feed = Feed::with_data(live(vec![
            traffic(Some(1024.0), Some(2048.0)),
            traffic(Some(1024.0), Some(0.0)),
        ]));
        let tile = network_tile(&feed, NetworkRateUnit::Bits);
        assert_eq!(tile.value.as_deref(), Some("32.8 Kbps"));
        assert_eq!(
            tile.detail.as_deref(),
            Some("\u{2191} 16.4 Kbps / \u{2193} 16.4 Kbps")
        );
        assert_eq!(tile.reading, Some(4096.0));
    }

    #[test]
    fn network_tile_shows_a_real_zero_when_there_are_no_apps() {
        let tile = network_tile(&Feed::with_data(live(Vec::new())), NetworkRateUnit::Bits);
        assert_eq!(tile.value.as_deref(), Some("0.0 Mbps"));
        assert_eq!(
            tile.detail.as_deref(),
            Some("\u{2191} 0.0 Mbps / \u{2193} 0.0 Mbps")
        );
    }

    #[test]
    fn network_tile_is_unknown_when_no_app_reports_a_direction() {
        let feed = Feed::with_data(live(vec![traffic(None, None)]));
        assert_eq!(network_tile(&feed, NetworkRateUnit::Bits).value, None);
    }

    #[test]
    fn network_tile_is_unknown_while_loading() {
        let feed: Feed<Arc<LiveView>> = Feed::default();
        let tile = network_tile(&feed, NetworkRateUnit::Bits);
        assert_eq!(tile.value, None);
        assert_eq!(tile.reason.as_deref(), Some("Loading..."));
        assert!(tile.loading);
    }

    #[test]
    fn reachability_tile_counts_targets_up() {
        let feed = Feed::with_data(vec![
            target(TargetState::Up),
            target(TargetState::Up),
            target(TargetState::Down),
        ]);
        assert_eq!(reachability_tile(&feed).value.as_deref(), Some("2 / 3"));
    }

    #[test]
    fn reachability_tile_tones_by_the_worst_state() {
        let feed = Feed::with_data(vec![
            target(TargetState::Up),
            target(TargetState::Degraded),
            target(TargetState::Down),
        ]);
        assert_eq!(reachability_tile(&feed).tone, Tone::Danger);
    }

    #[test]
    fn reachability_tile_shows_zero_of_zero_as_a_real_count() {
        let tile = reachability_tile(&Feed::with_data(Vec::new()));
        assert_eq!(tile.value.as_deref(), Some("0 / 0"));
        assert_eq!(tile.tone, Tone::Neutral);
    }

    #[test]
    fn reachability_tile_is_unknown_without_the_service() {
        let mut feed: Feed<Vec<TargetStatus>> = Feed::default();
        feed.degrade("Targets need the Arcane Uplink service");
        let tile = reachability_tile(&feed);
        assert_eq!(tile.value, None);
        assert_eq!(
            tile.reason.as_deref(),
            Some("Targets need the Arcane Uplink service")
        );
    }

    #[test]
    fn disk_tile_follows_the_selected_mount_point() {
        let mut data = snapshot(0.0, MemoryStats::default());
        data.disks = vec![
            disk("System", Some("C:\\"), Some(12.0), true),
            disk("Data", Some("D:\\"), Some(80.0), false),
        ];
        let feed = Feed::with_data(data);
        assert_eq!(
            disk_tile(&feed, None).detail.as_deref(),
            Some("C:\\ activity")
        );
        let chosen = disk_tile(&feed, Some("D:\\"));
        assert_eq!(chosen.value.as_deref(), Some("80%"));
        assert_eq!(chosen.tone, Tone::Warning);
    }

    #[test]
    fn disk_tile_is_unknown_for_a_missing_disk_or_busy_reading() {
        let mut data = snapshot(0.0, MemoryStats::default());
        data.disks = vec![disk("System", Some("C:\\"), None, true)];
        let feed = Feed::with_data(data);
        assert_eq!(disk_tile(&feed, None).value, None);
        assert_eq!(disk_tile(&feed, Some("Z:\\")).value, None);
    }

    fn sized_disk(used: u64, total: u64) -> DiskStats {
        DiskStats {
            total_bytes: total,
            used_bytes: used,
            ..disk("System", Some("C:\\"), None, true)
        }
    }

    #[test]
    fn disk_space_tile_shows_used_share_with_sizes() {
        let mut data = snapshot(0.0, MemoryStats::default());
        data.disks = vec![sized_disk(50 * GIB, 200 * GIB)];
        let tile = disk_space_tile(&Feed::with_data(data), None);
        assert_eq!(tile.value.as_deref(), Some("25%"));
        assert_eq!(
            tile.detail.as_deref(),
            Some("50.0 GiB of 200.0 GiB on C:\\")
        );
        assert_eq!(tile.tone, Tone::Success);
        assert_eq!(tile.reading, Some(25.0));
    }

    #[test]
    fn disk_space_tile_tones_a_full_disk() {
        let mut data = snapshot(0.0, MemoryStats::default());
        data.disks = vec![sized_disk(99 * GIB, 100 * GIB)];
        let tile = disk_space_tile(&Feed::with_data(data), None);
        assert_eq!(tile.value.as_deref(), Some("99%"));
        assert_eq!(tile.tone, Tone::Danger);
    }

    #[test]
    fn disk_space_tile_is_unknown_for_zero_total_or_missing_disk() {
        let mut data = snapshot(0.0, MemoryStats::default());
        data.disks = vec![sized_disk(0, 0)];
        let feed = Feed::with_data(data);
        assert_eq!(disk_space_tile(&feed, None).value, None);
        assert_eq!(disk_space_tile(&feed, Some("Z:\\")).value, None);
    }
}
