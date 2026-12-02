//! Lookup options for the rule editor's pickers: known metric series, network apps and
//! reachability targets.

use std::fmt;

use uplink_proto::network::AppTraffic;
use uplink_proto::reachability::TargetStatus;
use uplink_proto::resources::{ResourceMetric, SeriesDescriptor, SeriesKey};

/// One pickable value with a display label and optional secondary text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickOption {
    pub value: String,
    pub label: String,
    pub description: Option<String>,
}

impl PickOption {
    pub fn new(value: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
            description: None,
        }
    }

    pub fn described(mut self, description: Option<String>) -> Self {
        self.description = description;
        self
    }
}

impl fmt::Display for PickOption {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.description {
            Some(description) => write!(f, "{} - {description}", self.label),
            None => f.write_str(&self.label),
        }
    }
}

/// Lookups the rule editor can check a typed value against; `None` while unknown (loading or
/// the pillar being unavailable), so no warning is raised on missing data.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lookups {
    pub series: Option<Vec<PickOption>>,
    pub apps: Option<Vec<PickOption>>,
    pub targets: Option<Vec<PickOption>>,
}

impl Lookups {
    /// A non-empty series the agent has not reported yet. `ListSeries` only lists sampled
    /// series, so this is a warning and never a validation error.
    pub fn series_not_reporting(&self, series: &str) -> bool {
        let series = series.trim();
        !series.is_empty()
            && self
                .series
                .as_ref()
                .is_some_and(|known| !known.iter().any(|option| option.value == series))
    }

    pub fn app_not_reporting(&self, app_id: &str) -> bool {
        !app_id.is_empty()
            && self
                .apps
                .as_ref()
                .is_some_and(|known| !known.iter().any(|option| option.value == app_id))
    }

    pub fn target_not_configured(&self, target_id: &str) -> bool {
        !target_id.is_empty()
            && self
                .targets
                .as_ref()
                .is_some_and(|known| !known.iter().any(|option| option.value == target_id))
    }
}

/// Human label per metric, independent of the raw series name shown as secondary text. The
/// match is exhaustive so a new metric cannot ship without one.
pub fn metric_label(metric: ResourceMetric) -> &'static str {
    match metric {
        ResourceMetric::CpuTotalPct => "CPU total",
        ResourceMetric::CpuCorePct => "CPU core",
        ResourceMetric::CpuFrequencyMhz => "CPU frequency",
        ResourceMetric::MemoryUsedBytes => "Memory used",
        ResourceMetric::SwapUsedBytes => "Swap used",
        ResourceMetric::DiskUsedBytes => "Disk used",
        ResourceMetric::DiskReadBps => "Disk read",
        ResourceMetric::DiskWriteBps => "Disk write",
        ResourceMetric::DiskBusyPct => "Disk busy",
        ResourceMetric::NetRxBps => "Network in",
        ResourceMetric::NetTxBps => "Network out",
        ResourceMetric::NetworkUtilPct => "Network link utilization",
        ResourceMetric::GpuUtilPct => "GPU utilization",
        ResourceMetric::GpuMemoryUsedBytes => "GPU memory used",
        ResourceMetric::LoadAverage1m => "Load average (1m)",
        ResourceMetric::PressureCpuSomeAvg10 => "CPU pressure (some, 10s avg)",
        ResourceMetric::PressureMemorySomeAvg10 => "Memory pressure (some, 10s avg)",
        ResourceMetric::PressureIoSomeAvg10 => "IO pressure (some, 10s avg)",
        ResourceMetric::TemperatureCelsius => "Temperature",
    }
}

fn series_option_label(key: &SeriesKey) -> String {
    let base = metric_label(key.metric);
    match &key.instance {
        Some(instance) => format!("{base} ({instance})"),
        None => base.to_owned(),
    }
}

fn sort_by_label(options: &mut [PickOption]) {
    options.sort_by_cached_key(|option| option.label.to_lowercase());
}

/// Options keyed by the exact series name the alert engine matches, sorted by label.
pub fn series_descriptors_to_options(descriptors: &[SeriesDescriptor]) -> Vec<PickOption> {
    let mut options: Vec<PickOption> = descriptors
        .iter()
        .map(|descriptor| {
            let name = descriptor.key.series_name();
            PickOption::new(name.clone(), series_option_label(&descriptor.key))
                .described(Some(name))
        })
        .collect();
    sort_by_label(&mut options);
    options
}

/// Apps keyed by their stable identity id (what `NetworkActivity` rules store), sorted by name.
pub fn app_traffic_to_options(apps: &[AppTraffic]) -> Vec<PickOption> {
    let mut options: Vec<PickOption> = apps
        .iter()
        .map(|traffic| {
            PickOption::new(&traffic.app.app_identity_id, &traffic.app.display_name)
                .described(traffic.app.exe_path.clone())
        })
        .collect();
    sort_by_label(&mut options);
    options
}

/// Targets keyed by their stable id (what `Reachability` rules store), sorted by name.
pub fn target_statuses_to_options(targets: &[TargetStatus]) -> Vec<PickOption> {
    let mut options: Vec<PickOption> = targets
        .iter()
        .map(|status| {
            PickOption::new(&status.target.id, &status.target.name)
                .described(Some(status.target.host.clone()))
        })
        .collect();
    sort_by_label(&mut options);
    options
}

#[cfg(test)]
mod tests {
    use super::*;

    fn descriptor(metric: ResourceMetric, instance: Option<&str>, unit: &str) -> SeriesDescriptor {
        SeriesDescriptor {
            key: SeriesKey::new(metric, instance.map(str::to_owned)),
            unit: unit.into(),
        }
    }

    #[test]
    fn series_names_come_straight_from_the_proto_mapping() {
        assert_eq!(
            SeriesKey::new(ResourceMetric::CpuTotalPct, None).series_name(),
            "resources.cpu.total_pct"
        );
        assert_eq!(
            SeriesKey::new(ResourceMetric::DiskReadBps, Some("sda".into())).series_name(),
            "resources.disk.read_bps[sda]"
        );
    }

    #[test]
    fn descriptors_map_to_options_keyed_by_series_name_and_sorted_by_label() {
        let options = series_descriptors_to_options(&[
            descriptor(ResourceMetric::MemoryUsedBytes, None, "bytes"),
            descriptor(ResourceMetric::CpuTotalPct, None, "percent"),
            descriptor(ResourceMetric::DiskReadBps, Some("sda"), "bytes/s"),
        ]);
        assert_eq!(
            options,
            vec![
                PickOption::new("resources.cpu.total_pct", "CPU total")
                    .described(Some("resources.cpu.total_pct".into())),
                PickOption::new("resources.disk.read_bps[sda]", "Disk read (sda)")
                    .described(Some("resources.disk.read_bps[sda]".into())),
                PickOption::new("resources.memory.used_bytes", "Memory used")
                    .described(Some("resources.memory.used_bytes".into())),
            ]
        );
    }

    #[test]
    fn a_series_is_not_reporting_only_once_a_list_exists_to_check() {
        let mut lookups = Lookups::default();
        assert!(!lookups.series_not_reporting("resources.cpu.total_pct"));
        lookups.series = Some(series_descriptors_to_options(&[descriptor(
            ResourceMetric::CpuTotalPct,
            None,
            "percent",
        )]));
        assert!(!lookups.series_not_reporting(" resources.cpu.total_pct "));
        assert!(lookups.series_not_reporting("resources.cpu.totl_pct"));
        assert!(!lookups.series_not_reporting("  "));
    }

    #[test]
    fn options_show_their_secondary_text() {
        let option = PickOption::new("a", "App").described(Some("C:\\app.exe".into()));
        assert_eq!(option.to_string(), "App - C:\\app.exe");
        assert_eq!(PickOption::new("a", "App").to_string(), "App");
    }
}
