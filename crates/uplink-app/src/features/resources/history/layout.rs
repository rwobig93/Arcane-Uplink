//! Which History sections exist, which chart sits in which, and which sections are open.

use std::collections::HashMap;

use super::combined::ChartSpec;
use super::groups::{Group, GroupId, CPU_CORES_SUBGROUP_ID};
use crate::config::keys::RESOURCES_HISTORY_SECTION_PREFIX;
use uplink_proto::resources::{ResourceMetric, SeriesDescriptor};

/// Subsections whose series share one chart. Every other series keeps a chart of its own.
const COMBINED_SUBGROUPS: [&str; 1] = [CPU_CORES_SUBGROUP_ID];

/// The `full` series that shares a chart with a `some` series.
const fn full_counterpart(metric: ResourceMetric) -> Option<ResourceMetric> {
    match metric {
        ResourceMetric::PressureMemorySomeAvg10 => Some(ResourceMetric::PressureMemoryFullAvg10),
        ResourceMetric::PressureIoSomeAvg10 => Some(ResourceMetric::PressureIoFullAvg10),
        _ => None,
    }
}

fn is_full_metric(metric: ResourceMetric) -> bool {
    matches!(
        metric,
        ResourceMetric::PressureMemoryFullAvg10 | ResourceMetric::PressureIoFullAvg10
    )
}

/// Charts of the Waiting section: a `full` series joins its `some` series in one chart when
/// both exist; every other series keeps a chart of its own.
fn pressure_specs(series: &[SeriesDescriptor]) -> Vec<ChartSpec> {
    let partner = |some: &SeriesDescriptor| {
        let full = full_counterpart(some.key.metric)?;
        series
            .iter()
            .find(|d| d.key.metric == full && d.key.instance == some.key.instance)
    };
    series
        .iter()
        .filter_map(|descriptor| {
            let metric = descriptor.key.metric;
            if is_full_metric(metric)
                && series
                    .iter()
                    .any(|some| partner(some).is_some_and(|full| full.key == descriptor.key))
            {
                return None;
            }
            Some(match partner(descriptor) {
                Some(full) => ChartSpec::combined(vec![descriptor.clone(), full.clone()]),
                None => ChartSpec::single(descriptor.clone()),
            })
        })
        .collect()
}

/// Key under which a section's open state is persisted.
pub fn section_state_key(section: &str) -> String {
    format!("{RESOURCES_HISTORY_SECTION_PREFIX}{section}")
}

/// A collapsible block holding indices into the tab's chart list.
#[derive(Debug, Clone, PartialEq)]
pub struct Section {
    pub key: &'static str,
    pub title: &'static str,
    pub default_open: bool,
    pub series: Vec<usize>,
}

/// A top-level section and its optional nested one.
#[derive(Debug, Clone, PartialEq)]
pub struct GroupSections {
    pub section: Section,
    pub nested: Option<Section>,
}

#[derive(Debug, Default)]
pub struct Layout {
    groups: Vec<GroupSections>,
    /// Sections the user opened or closed, kept across reloads of the series list.
    open: HashMap<&'static str, bool>,
}

impl Layout {
    #[cfg(test)]
    pub fn groups(&self) -> &[GroupSections] {
        &self.groups
    }

    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    /// Adopts new groups and returns their charts in chart-index order. `stored` supplies the
    /// persisted open state of a section by its state key; in-memory choices win over it.
    pub fn replace(
        &mut self,
        groups: &[Group],
        stored: impl Fn(&str) -> Option<bool>,
    ) -> Vec<ChartSpec> {
        let mut flat = Vec::new();
        self.groups = groups
            .iter()
            .map(|group| {
                let specs: Vec<ChartSpec> = if group.id == GroupId::Pressure {
                    pressure_specs(&group.series)
                } else {
                    group
                        .series
                        .iter()
                        .map(|descriptor| ChartSpec::single(descriptor.clone()))
                        .collect()
                };
                let top: Vec<usize> = specs
                    .into_iter()
                    .map(|spec| {
                        flat.push(spec);
                        flat.len() - 1
                    })
                    .collect();
                let nested = group.subgroup.as_ref().map(|sub| {
                    let series = if COMBINED_SUBGROUPS.contains(&sub.id) {
                        flat.push(ChartSpec::combined(sub.series.clone()));
                        vec![flat.len() - 1]
                    } else {
                        sub.series
                            .iter()
                            .map(|descriptor| {
                                flat.push(ChartSpec::single(descriptor.clone()));
                                flat.len() - 1
                            })
                            .collect()
                    };
                    Section {
                        key: sub.id,
                        title: sub.title,
                        default_open: sub.default_open,
                        series,
                    }
                });
                GroupSections {
                    section: Section {
                        key: group.id.key(),
                        title: group.id.title(),
                        default_open: true,
                        series: top,
                    },
                    nested,
                }
            })
            .collect();
        for group in &self.groups {
            for section in std::iter::once(&group.section).chain(group.nested.as_ref()) {
                if let Some(open) = stored(&section_state_key(section.key)) {
                    self.open.entry(section.key).or_insert(open);
                }
            }
        }
        flat
    }

    pub fn is_open(&self, section: &Section) -> bool {
        self.open
            .get(section.key)
            .copied()
            .unwrap_or(section.default_open)
    }

    /// Flips a section and returns its new state.
    pub fn toggle(&mut self, key: &'static str, default_open: bool) -> bool {
        let open = !self.open.get(key).copied().unwrap_or(default_open);
        self.open.insert(key, open);
        open
    }

    /// Opens or closes every section, nested ones included; returns each section's key and
    /// default state so the caller can persist them.
    pub fn set_all(&mut self, open: bool) -> Vec<(&'static str, bool)> {
        let mut written = Vec::new();
        for group in &self.groups {
            for section in std::iter::once(&group.section).chain(group.nested.as_ref()) {
                self.open.insert(section.key, open);
                written.push((section.key, section.default_open));
            }
        }
        written
    }

    /// Charts whose section, and every section above it, is open.
    #[cfg(test)]
    pub fn open_charts(&self) -> Vec<usize> {
        self.open_charts_in(&self.groups, false)
    }

    /// Like `open_charts` over a subset of the groups; `force_open` treats every section as open.
    pub fn open_charts_in(&self, groups: &[GroupSections], force_open: bool) -> Vec<usize> {
        let open = |section: &Section| force_open || self.is_open(section);
        let mut charts = Vec::new();
        for group in groups {
            if !open(&group.section) {
                continue;
            }
            charts.extend(&group.section.series);
            if let Some(nested) = group.nested.as_ref().filter(|n| open(n)) {
                charts.extend(&nested.series);
            }
        }
        charts
    }

    /// The groups left by a filter query. A chart stays when every query term appears in its
    /// section title or its own search text (lowercase, from `chart_text`); sections left without
    /// charts disappear. An empty query keeps everything.
    pub fn matching<'a>(
        &self,
        query: &str,
        chart_text: impl Fn(usize) -> &'a str,
    ) -> Vec<GroupSections> {
        let terms: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        if terms.is_empty() {
            return self.groups.clone();
        }
        let keep = |section: &Section| -> Option<Section> {
            let title = section.title.to_lowercase();
            let series: Vec<usize> = section
                .series
                .iter()
                .copied()
                .filter(|&i| {
                    let text = chart_text(i);
                    terms
                        .iter()
                        .all(|term| title.contains(term.as_str()) || text.contains(term.as_str()))
                })
                .collect();
            (!series.is_empty()).then(|| Section {
                series,
                ..section.clone()
            })
        };
        self.groups
            .iter()
            .filter_map(|group| {
                let top = keep(&group.section);
                let nested = group.nested.as_ref().and_then(keep);
                if top.is_none() && nested.is_none() {
                    return None;
                }
                Some(GroupSections {
                    section: top.unwrap_or_else(|| Section {
                        series: Vec::new(),
                        ..group.section.clone()
                    }),
                    nested,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::resources::{ResourceMetric, SeriesDescriptor, SeriesKey};

    use super::*;
    use crate::config::UiConfig;
    use crate::features::resources::history::groups::{group_series, GroupId};

    fn descriptor(metric: ResourceMetric, instance: Option<&str>) -> SeriesDescriptor {
        SeriesDescriptor {
            key: SeriesKey::new(metric, instance.map(str::to_owned)),
            unit: "%".into(),
        }
    }

    fn series() -> Vec<SeriesDescriptor> {
        vec![
            descriptor(ResourceMetric::CpuTotalPct, None),
            descriptor(ResourceMetric::CpuCorePct, Some("0")),
            descriptor(ResourceMetric::CpuCorePct, Some("1")),
            descriptor(ResourceMetric::MemoryUsedBytes, None),
        ]
    }

    fn layout() -> (Layout, Vec<ChartSpec>) {
        let groups = group_series(&series());
        let mut layout = Layout::default();
        let flat = layout.replace(&groups, |_| None);
        (layout, flat)
    }

    /// Search text as the charts would report it: lowercase, one entry per chart.
    fn texts(flat: &[ChartSpec]) -> Vec<String> {
        flat.iter()
            .map(|spec| {
                let mut text = String::new();
                for d in &spec.members {
                    text.push_str(&format!("{:?} ", d.key.metric));
                    if let Some(instance) = &d.key.instance {
                        text.push_str(&format!("core {instance} "));
                    }
                }
                text.to_lowercase()
            })
            .collect()
    }

    #[test]
    fn cores_become_one_chart_and_the_rest_keep_their_own() {
        let (layout, flat) = layout();
        assert_eq!(flat.len(), 3);
        assert_eq!(layout.groups()[0].section.series, [0]);
        assert_eq!(layout.groups()[0].nested.as_ref().unwrap().series, [1]);
        assert_eq!(layout.groups()[1].section.series, [2]);
        assert!(!flat[0].combined);
        assert!(flat[1].combined);
        assert_eq!(flat[1].members.len(), 2);
        assert_eq!(
            flat[2].members[0].key.metric,
            ResourceMetric::MemoryUsedBytes
        );
    }

    #[test]
    fn disk_network_gpu_and_temperature_series_stay_individual() {
        let groups = group_series(&[
            descriptor(ResourceMetric::DiskReadBps, Some("sda")),
            descriptor(ResourceMetric::DiskReadBps, Some("sdb")),
            descriptor(ResourceMetric::NetRxBps, Some("eth0")),
            descriptor(ResourceMetric::NetRxBps, Some("eth1")),
            descriptor(ResourceMetric::GpuUtilPct, Some("0")),
            descriptor(ResourceMetric::GpuUtilPct, Some("1")),
            descriptor(ResourceMetric::TemperatureCelsius, Some("cpu")),
            descriptor(ResourceMetric::TemperatureCelsius, Some("gpu")),
        ]);
        let mut layout = Layout::default();
        let flat = layout.replace(&groups, |_| None);
        assert_eq!(flat.len(), 8);
        assert!(flat
            .iter()
            .all(|spec| !spec.combined && spec.members.len() == 1));
    }

    #[test]
    fn temperature_sensors_get_a_section_with_one_chart_each_and_the_filter_finds_it() {
        let groups = group_series(&[
            descriptor(ResourceMetric::MemoryUsedBytes, None),
            descriptor(
                ResourceMetric::TemperatureCelsius,
                Some("Thermal zone (board)"),
            ),
            descriptor(ResourceMetric::TemperatureCelsius, Some("GPU 0")),
        ]);
        let mut layout = Layout::default();
        let flat = layout.replace(&groups, |_| None);
        let sensors = layout
            .groups()
            .iter()
            .find(|g| g.section.key == GroupId::Sensors.key())
            .expect("temperatures section");
        assert_eq!(sensors.section.title, "Temperatures");
        assert_eq!(sensors.section.series.len(), 2);
        assert!(sensors.section.series.iter().all(|&i| !flat[i].combined));

        let kept = layout.matching("temp", |_| "");
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].section.key, GroupId::Sensors.key());
        assert_eq!(kept[0].section.series.len(), 2);
    }

    #[test]
    fn waiting_charts_combine_some_and_full_when_both_exist() {
        let groups = group_series(&[
            descriptor(ResourceMetric::PressureCpuSomeAvg10, None),
            descriptor(ResourceMetric::PressureMemorySomeAvg10, None),
            descriptor(ResourceMetric::PressureMemoryFullAvg10, None),
            descriptor(ResourceMetric::PressureIoSomeAvg10, None),
        ]);
        let mut layout = Layout::default();
        let flat = layout.replace(&groups, |_| None);
        assert_eq!(flat.len(), 3);
        assert!(!flat[0].combined);
        assert!(flat[1].combined);
        assert_eq!(
            flat[1]
                .members
                .iter()
                .map(|d| d.key.metric)
                .collect::<Vec<_>>(),
            [
                ResourceMetric::PressureMemorySomeAvg10,
                ResourceMetric::PressureMemoryFullAvg10
            ]
        );
        assert!(!flat[2].combined);
    }

    #[test]
    fn collapsed_core_chart_is_not_loaded() {
        let (mut layout, _) = layout();
        assert_eq!(layout.open_charts(), [0, 2]);
        layout.toggle("cpu.cores", false);
        assert_eq!(layout.open_charts(), [0, 1, 2]);
    }

    #[test]
    fn closing_a_group_hides_its_nested_section_too() {
        let (mut layout, _) = layout();
        layout.toggle("cpu.cores", false);
        layout.toggle("cpu", true);
        assert_eq!(layout.open_charts(), [2]);
    }

    #[test]
    fn set_all_opens_and_closes_every_section() {
        let (mut layout, _) = layout();
        layout.set_all(true);
        assert_eq!(layout.open_charts(), [0, 1, 2]);
        layout.set_all(false);
        assert!(layout.open_charts().is_empty());
    }

    #[test]
    fn filter_keeps_matching_charts_and_opens_collapsed_sections() {
        let (layout, flat) = layout();
        let texts = texts(&flat);
        let text = |i: usize| texts[i].as_str();
        let groups = layout.matching("memory", text);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].section.series, [2]);
        let groups = layout.matching("core", text);
        assert_eq!(groups.len(), 1);
        assert!(groups[0].section.series.is_empty());
        assert_eq!(groups[0].nested.as_ref().unwrap().series, [1]);
        // The cores section is closed by default but a filter match counts as open.
        assert!(layout.open_charts_in(&groups, false).is_empty());
        assert_eq!(layout.open_charts_in(&groups, true), [1]);
    }

    #[test]
    fn filter_matches_a_combined_chart_by_a_member_label() {
        let (layout, flat) = layout();
        let texts = texts(&flat);
        let groups = layout.matching("core 1", |i| texts[i].as_str());
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].nested.as_ref().unwrap().series, [1]);
    }

    #[test]
    fn filter_without_matches_is_empty_and_blank_keeps_all() {
        let (layout, flat) = layout();
        let texts = texts(&flat);
        assert!(layout.matching("zzz", |i| texts[i].as_str()).is_empty());
        assert_eq!(layout.matching("  ", |i| texts[i].as_str()).len(), 2);
    }

    #[test]
    fn open_state_survives_a_replace() {
        let (mut layout, _) = layout();
        layout.toggle("memory", true);
        let groups = group_series(&[descriptor(ResourceMetric::MemoryUsedBytes, None)]);
        layout.replace(&groups, |_| None);
        assert!(layout.open_charts().is_empty());
    }

    #[test]
    fn section_state_round_trips_through_ui_state() {
        let mut ui = UiConfig::default();
        let (mut layout, _) = layout();
        let open = layout.toggle("cpu.cores", false);
        ui.set_ui_state_bool(&section_state_key("cpu.cores"), open, false);
        let closed = layout.toggle("memory", true);
        ui.set_ui_state_bool(&section_state_key("memory"), closed, true);

        let mut restored = Layout::default();
        restored.replace(&group_series(&series()), |key| ui.ui_state::<bool>(key));
        assert_eq!(restored.open_charts(), [0, 1]);
    }

    #[test]
    fn collapse_all_reports_every_section_key() {
        let (mut layout, _) = layout();
        let written = layout.set_all(false);
        assert_eq!(
            written,
            [("cpu", true), ("cpu.cores", false), ("memory", true)]
        );
        let mut ui = UiConfig::default();
        for (key, default) in written {
            ui.set_ui_state_bool(&section_state_key(key), false, default);
        }
        assert_eq!(
            ui.ui_state::<bool>("resources.history.section.cpu"),
            Some(false)
        );
        assert_eq!(
            ui.ui_state::<bool>("resources.history.section.memory"),
            Some(false)
        );
        // A closed cores section is its default, so no value is stored for it.
        assert_eq!(
            ui.ui_state::<bool>("resources.history.section.cpu.cores"),
            None
        );
    }
}
