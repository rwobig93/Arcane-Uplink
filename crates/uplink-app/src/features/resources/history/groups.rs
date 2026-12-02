//! Arrangement of the stored series into the History tab's sections.

use uplink_proto::resources::{ResourceMetric, SeriesDescriptor};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GroupId {
    Cpu,
    Memory,
    Disk,
    Network,
    Gpu,
    Pressure,
    Sensors,
}

impl GroupId {
    /// Display order of the sections.
    pub const ORDER: [GroupId; 7] = [
        Self::Cpu,
        Self::Memory,
        Self::Disk,
        Self::Network,
        Self::Gpu,
        Self::Pressure,
        Self::Sensors,
    ];

    pub const fn key(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Memory => "memory",
            Self::Disk => "disk",
            Self::Network => "network",
            Self::Gpu => "gpu",
            Self::Pressure => "pressure",
            Self::Sensors => "sensors",
        }
    }

    pub const fn title(self) -> &'static str {
        match self {
            Self::Cpu => "CPU",
            Self::Memory => "Memory",
            Self::Disk => "Disk",
            Self::Network => "Network",
            Self::Gpu => "GPU",
            Self::Pressure => "Pressure",
            Self::Sensors => "Sensors",
        }
    }

    /// Section of a metric, following the metric name prefixes; swap sits with memory and the
    /// load average with the CPU since neither has a section of its own.
    pub const fn of(metric: ResourceMetric) -> Self {
        match metric {
            ResourceMetric::CpuTotalPct
            | ResourceMetric::CpuCorePct
            | ResourceMetric::CpuFrequencyMhz
            | ResourceMetric::LoadAverage1m => Self::Cpu,
            ResourceMetric::MemoryUsedBytes | ResourceMetric::SwapUsedBytes => Self::Memory,
            ResourceMetric::DiskUsedBytes
            | ResourceMetric::DiskReadBps
            | ResourceMetric::DiskWriteBps
            | ResourceMetric::DiskBusyPct => Self::Disk,
            ResourceMetric::NetRxBps
            | ResourceMetric::NetTxBps
            | ResourceMetric::NetworkUtilPct => Self::Network,
            ResourceMetric::GpuUtilPct | ResourceMetric::GpuMemoryUsedBytes => Self::Gpu,
            ResourceMetric::PressureCpuSomeAvg10
            | ResourceMetric::PressureMemorySomeAvg10
            | ResourceMetric::PressureIoSomeAvg10 => Self::Pressure,
            ResourceMetric::TemperatureCelsius => Self::Sensors,
        }
    }
}

/// Id of the per-core CPU subsection.
pub const CPU_CORES_SUBGROUP_ID: &str = "cpu.cores";

/// A collapsible block nested in a section; per-core CPU series only, closed by default.
#[derive(Debug, Clone, PartialEq)]
pub struct Subgroup {
    pub id: &'static str,
    pub title: &'static str,
    pub series: Vec<SeriesDescriptor>,
    pub default_open: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    pub id: GroupId,
    /// Series shown directly under the section.
    pub series: Vec<SeriesDescriptor>,
    pub subgroup: Option<Subgroup>,
}

/// True only for network receive and transmit rates, the series that follow the network rate
/// unit preference. Disk throughput shares the `bytes/s` unit but stays on binary scaling, and
/// link utilisation sits in the network section yet is already a percentage.
pub const fn is_network_rate_metric(metric: ResourceMetric) -> bool {
    matches!(metric, ResourceMetric::NetRxBps | ResourceMetric::NetTxBps)
}

/// Groups the series in display order, leaving out empty sections. Per-core CPU series move to
/// a collapsed subsection.
pub fn group_series(series: &[SeriesDescriptor]) -> Vec<Group> {
    GroupId::ORDER
        .into_iter()
        .filter_map(|id| {
            let members: Vec<SeriesDescriptor> = series
                .iter()
                .filter(|d| GroupId::of(d.key.metric) == id)
                .cloned()
                .collect();
            if members.is_empty() {
                return None;
            }
            if id != GroupId::Cpu {
                return Some(Group {
                    id,
                    series: members,
                    subgroup: None,
                });
            }
            let (cores, rest): (Vec<_>, Vec<_>) = members
                .into_iter()
                .partition(|d| d.key.metric == ResourceMetric::CpuCorePct);
            Some(Group {
                id,
                series: rest,
                subgroup: (!cores.is_empty()).then_some(Subgroup {
                    id: CPU_CORES_SUBGROUP_ID,
                    title: "Cores",
                    series: cores,
                    default_open: false,
                }),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use uplink_proto::resources::SeriesKey;

    use super::*;

    fn descriptor(metric: ResourceMetric, instance: Option<&str>) -> SeriesDescriptor {
        SeriesDescriptor {
            key: SeriesKey::new(metric, instance.map(str::to_owned)),
            unit: "percent".into(),
        }
    }

    fn metrics(series: &[SeriesDescriptor]) -> Vec<ResourceMetric> {
        series.iter().map(|d| d.key.metric).collect()
    }

    #[test]
    fn groups_follow_the_display_order() {
        let groups = group_series(&[
            descriptor(ResourceMetric::TemperatureCelsius, Some("cpu")),
            descriptor(ResourceMetric::PressureCpuSomeAvg10, None),
            descriptor(ResourceMetric::GpuUtilPct, Some("0")),
            descriptor(ResourceMetric::NetRxBps, Some("eth0")),
            descriptor(ResourceMetric::DiskUsedBytes, Some("sda")),
            descriptor(ResourceMetric::SwapUsedBytes, None),
            descriptor(ResourceMetric::MemoryUsedBytes, None),
            descriptor(ResourceMetric::LoadAverage1m, None),
            descriptor(ResourceMetric::CpuTotalPct, None),
        ]);
        let ids: Vec<_> = groups.iter().map(|g| g.id.key()).collect();
        assert_eq!(
            ids,
            ["cpu", "memory", "disk", "network", "gpu", "pressure", "sensors"]
        );

        let memory = groups.iter().find(|g| g.id == GroupId::Memory).unwrap();
        assert_eq!(
            metrics(&memory.series),
            [
                ResourceMetric::SwapUsedBytes,
                ResourceMetric::MemoryUsedBytes
            ]
        );
        let cpu = groups.iter().find(|g| g.id == GroupId::Cpu).unwrap();
        assert_eq!(
            metrics(&cpu.series),
            [ResourceMetric::LoadAverage1m, ResourceMetric::CpuTotalPct]
        );
    }

    #[test]
    fn empty_groups_are_left_out() {
        let groups = group_series(&[descriptor(ResourceMetric::CpuTotalPct, None)]);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].id, GroupId::Cpu);
    }

    #[test]
    fn per_core_series_form_a_collapsed_subgroup() {
        let groups = group_series(&[
            descriptor(ResourceMetric::CpuTotalPct, None),
            descriptor(ResourceMetric::CpuCorePct, Some("0")),
            descriptor(ResourceMetric::CpuCorePct, Some("1")),
        ]);
        let cpu = &groups[0];
        assert_eq!(metrics(&cpu.series), [ResourceMetric::CpuTotalPct]);
        let sub = cpu.subgroup.as_ref().unwrap();
        assert_eq!(sub.id, CPU_CORES_SUBGROUP_ID);
        assert!(!sub.default_open);
        assert_eq!(sub.series.len(), 2);
    }

    #[test]
    fn no_subgroup_without_per_core_series() {
        let groups = group_series(&[descriptor(ResourceMetric::CpuTotalPct, None)]);
        assert!(groups[0].subgroup.is_none());
    }

    #[test]
    fn network_rates_are_rx_and_tx_only() {
        assert!(is_network_rate_metric(ResourceMetric::NetRxBps));
        assert!(is_network_rate_metric(ResourceMetric::NetTxBps));
        assert!(!is_network_rate_metric(ResourceMetric::DiskReadBps));
        assert!(!is_network_rate_metric(ResourceMetric::DiskWriteBps));
        assert!(!is_network_rate_metric(ResourceMetric::NetworkUtilPct));
        assert!(!is_network_rate_metric(ResourceMetric::CpuTotalPct));
        assert!(!is_network_rate_metric(ResourceMetric::MemoryUsedBytes));
    }
}
