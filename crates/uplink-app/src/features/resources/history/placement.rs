//! Where the per-app charts sit: each one is placed beside the system chart it explains, so the
//! two always share a grid row.

use uplink_proto::resources::{ResourceMetric, UsageMetric};

use super::groups::CPU_CORES_SUBGROUP_ID;

/// A per-app chart and the system chart it sits beside.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Companion {
    Cpu,
    Memory,
    Disk,
    Network,
    Gpu,
}

impl Companion {
    pub const ALL: [Self; 5] = [
        Self::Cpu,
        Self::Memory,
        Self::Disk,
        Self::Network,
        Self::Gpu,
    ];

    pub const fn index(self) -> usize {
        match self {
            Self::Cpu => 0,
            Self::Memory => 1,
            Self::Disk => 2,
            Self::Network => 3,
            Self::Gpu => 4,
        }
    }

    /// The metric the chart asks for first; the GPU chart can switch to GPU memory.
    pub const fn metric(self) -> UsageMetric {
        match self {
            Self::Cpu => UsageMetric::Cpu,
            Self::Memory => UsageMetric::Memory,
            Self::Disk => UsageMetric::Io,
            Self::Network => UsageMetric::Network,
            Self::Gpu => UsageMetric::Gpu,
        }
    }

    /// The section whose grid holds the pair.
    const fn section_key(self) -> &'static str {
        match self {
            Self::Cpu => CPU_CORES_SUBGROUP_ID,
            Self::Memory => "memory",
            Self::Disk => "disk",
            Self::Network => "network",
            Self::Gpu => "gpu",
        }
    }

    /// The system chart the per-app chart explains.
    const fn anchor_metric(self) -> ResourceMetric {
        match self {
            Self::Cpu => ResourceMetric::CpuCorePct,
            Self::Memory => ResourceMetric::MemoryUsedBytes,
            Self::Disk => ResourceMetric::DiskBusyPct,
            Self::Network => ResourceMetric::NetRxBps,
            Self::Gpu => ResourceMetric::GpuUtilPct,
        }
    }

    /// Whether the per-app chart takes the left cell of the pair.
    const fn leads(self) -> bool {
        matches!(self, Self::Disk)
    }

    /// The companion of a section, and the chart it is paired with: the first chart showing the
    /// anchor metric, else (for the disk section, which lacks busy series on some systems) the
    /// section's first chart. `None` when the section has no companion or no chart to pair.
    pub fn in_section(
        section_key: &str,
        charts: &[usize],
        metric_of: impl Fn(usize) -> Option<ResourceMetric>,
    ) -> Option<(Self, usize)> {
        let companion = Self::ALL
            .into_iter()
            .find(|c| c.section_key() == section_key)?;
        let anchor = charts
            .iter()
            .copied()
            .find(|&i| metric_of(i) == Some(companion.anchor_metric()))
            .or_else(|| {
                (companion == Self::Disk)
                    .then(|| charts.first().copied())
                    .flatten()
            })?;
        Some((companion, anchor))
    }
}

/// One cell of a section grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    Chart(usize),
    Apps(Companion),
}

/// Orders a section's charts into grid cells with the pair first, so it starts the first row;
/// the other charts keep their order after it.
pub fn arrange(
    section_key: &str,
    charts: &[usize],
    metric_of: impl Fn(usize) -> Option<ResourceMetric>,
) -> Vec<Slot> {
    let Some((companion, anchor)) = Companion::in_section(section_key, charts, metric_of) else {
        return charts.iter().map(|&i| Slot::Chart(i)).collect();
    };
    let pair = if companion.leads() {
        [Slot::Apps(companion), Slot::Chart(anchor)]
    } else {
        [Slot::Chart(anchor), Slot::Apps(companion)]
    };
    pair.into_iter()
        .chain(
            charts
                .iter()
                .copied()
                .filter(|&i| i != anchor)
                .map(Slot::Chart),
        )
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metrics(list: &[ResourceMetric]) -> impl Fn(usize) -> Option<ResourceMetric> + '_ {
        move |i| list.get(i).copied()
    }

    #[test]
    fn the_cores_chart_is_followed_by_its_companion() {
        let list = [ResourceMetric::CpuCorePct];
        assert_eq!(
            arrange(CPU_CORES_SUBGROUP_ID, &[0], metrics(&list)),
            [Slot::Chart(0), Slot::Apps(Companion::Cpu)]
        );
    }

    #[test]
    fn memory_pairs_first_and_swap_follows() {
        let list = [
            ResourceMetric::SwapUsedBytes,
            ResourceMetric::MemoryUsedBytes,
        ];
        assert_eq!(
            arrange("memory", &[0, 1], metrics(&list)),
            [
                Slot::Chart(1),
                Slot::Apps(Companion::Memory),
                Slot::Chart(0)
            ]
        );
    }

    #[test]
    fn disk_activity_leads_the_first_busy_chart() {
        let list = [
            ResourceMetric::DiskUsedBytes,
            ResourceMetric::DiskReadBps,
            ResourceMetric::DiskBusyPct,
            ResourceMetric::DiskBusyPct,
        ];
        assert_eq!(
            arrange("disk", &[0, 1, 2, 3], metrics(&list)),
            [
                Slot::Apps(Companion::Disk),
                Slot::Chart(2),
                Slot::Chart(0),
                Slot::Chart(1),
                Slot::Chart(3)
            ]
        );
    }

    #[test]
    fn a_section_without_charts_gets_no_companion() {
        let list: [ResourceMetric; 0] = [];
        assert_eq!(arrange("disk", &[], metrics(&list)), []);
        assert_eq!(arrange("memory", &[], metrics(&list)), []);
        assert_eq!(Companion::in_section("cpu", &[0], metrics(&list)), None);
    }

    #[test]
    fn disk_without_busy_series_pairs_with_its_first_chart() {
        let list = [ResourceMetric::DiskUsedBytes, ResourceMetric::DiskReadBps];
        assert_eq!(
            arrange("disk", &[0, 1], metrics(&list)),
            [Slot::Apps(Companion::Disk), Slot::Chart(0), Slot::Chart(1)]
        );
    }

    #[test]
    fn network_by_app_follows_the_receive_chart() {
        let list = [ResourceMetric::NetTxBps, ResourceMetric::NetRxBps];
        assert_eq!(
            arrange("network", &[0, 1], metrics(&list)),
            [
                Slot::Chart(1),
                Slot::Apps(Companion::Network),
                Slot::Chart(0)
            ]
        );
        assert_eq!(Companion::Network.metric(), UsageMetric::Network);
    }

    #[test]
    fn network_without_a_receive_chart_gets_no_companion() {
        let list = [ResourceMetric::NetTxBps];
        assert_eq!(arrange("network", &[0], metrics(&list)), [Slot::Chart(0)]);
    }

    #[test]
    fn gpu_by_app_follows_the_utilisation_chart() {
        let list = [
            ResourceMetric::GpuMemoryUsedBytes,
            ResourceMetric::GpuUtilPct,
        ];
        assert_eq!(
            arrange("gpu", &[0, 1], metrics(&list)),
            [Slot::Chart(1), Slot::Apps(Companion::Gpu), Slot::Chart(0)]
        );
        assert_eq!(Companion::Gpu.metric(), UsageMetric::Gpu);
    }

    #[test]
    fn gpu_without_a_utilisation_chart_gets_no_companion() {
        let list = [ResourceMetric::GpuMemoryUsedBytes];
        assert_eq!(arrange("gpu", &[0], metrics(&list)), [Slot::Chart(0)]);
    }

    #[test]
    fn the_five_companions_keep_their_order() {
        assert_eq!(
            Companion::ALL,
            [
                Companion::Cpu,
                Companion::Memory,
                Companion::Disk,
                Companion::Network,
                Companion::Gpu
            ]
        );
    }

    #[test]
    fn companion_indexes_follow_the_order_of_all() {
        for (i, companion) in Companion::ALL.into_iter().enumerate() {
            assert_eq!(companion.index(), i);
        }
    }

    #[test]
    fn sections_without_a_companion_keep_their_charts_alone() {
        let list = [ResourceMetric::NetRxBps, ResourceMetric::NetTxBps];
        assert_eq!(
            arrange("pressure", &[0, 1], metrics(&list)),
            [Slot::Chart(0), Slot::Chart(1)]
        );
    }
}
