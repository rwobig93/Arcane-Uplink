//! Which History sections exist, which chart sits in which, and which sections are open.

use std::collections::HashMap;

use uplink_proto::resources::SeriesDescriptor;

use super::groups::Group;
use crate::kit::search_field::matches;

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

    /// Adopts new groups and returns their series in chart-index order.
    pub fn replace(&mut self, groups: &[Group]) -> Vec<SeriesDescriptor> {
        let mut flat = Vec::new();
        let mut place = |series: &[SeriesDescriptor]| -> Vec<usize> {
            series
                .iter()
                .map(|descriptor| {
                    flat.push(descriptor.clone());
                    flat.len() - 1
                })
                .collect()
        };
        self.groups = groups
            .iter()
            .map(|group| GroupSections {
                section: Section {
                    key: group.id.key(),
                    title: group.id.title(),
                    default_open: true,
                    series: place(&group.series),
                },
                nested: group.subgroup.as_ref().map(|sub| Section {
                    key: sub.id,
                    title: sub.title,
                    default_open: sub.default_open,
                    series: place(&sub.series),
                }),
            })
            .collect();
        flat
    }

    pub fn is_open(&self, section: &Section) -> bool {
        self.open
            .get(section.key)
            .copied()
            .unwrap_or(section.default_open)
    }

    pub fn toggle(&mut self, key: &'static str, default_open: bool) {
        let open = self.open.get(key).copied().unwrap_or(default_open);
        self.open.insert(key, !open);
    }

    /// Opens or closes every section, nested ones included.
    pub fn set_all(&mut self, open: bool) {
        for group in &self.groups {
            self.open.insert(group.section.key, open);
            if let Some(nested) = &group.nested {
                self.open.insert(nested.key, open);
            }
        }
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

    /// The groups left by a filter query. A chart stays when the query matches its section title
    /// together with its own title; sections left without charts disappear. An empty query keeps
    /// everything.
    pub fn matching(
        &self,
        query: &str,
        chart_title: impl Fn(usize) -> String,
    ) -> Vec<GroupSections> {
        if query.trim().is_empty() {
            return self.groups.clone();
        }
        let keep = |section: &Section| -> Option<Section> {
            let series: Vec<usize> = section
                .series
                .iter()
                .copied()
                .filter(|&i| matches(query, &format!("{} {}", section.title, chart_title(i))))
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
    use uplink_proto::resources::{ResourceMetric, SeriesKey};

    use super::*;
    use crate::features::resources::history::groups::group_series;

    fn descriptor(metric: ResourceMetric, instance: Option<&str>) -> SeriesDescriptor {
        SeriesDescriptor {
            key: SeriesKey::new(metric, instance.map(str::to_owned)),
            unit: "%".into(),
        }
    }

    fn layout() -> (Layout, Vec<SeriesDescriptor>) {
        let groups = group_series(&[
            descriptor(ResourceMetric::CpuTotalPct, None),
            descriptor(ResourceMetric::CpuCorePct, Some("0")),
            descriptor(ResourceMetric::CpuCorePct, Some("1")),
            descriptor(ResourceMetric::MemoryUsedBytes, None),
        ]);
        let mut layout = Layout::default();
        let flat = layout.replace(&groups);
        (layout, flat)
    }

    #[test]
    fn indices_follow_the_flat_order() {
        let (layout, flat) = layout();
        assert_eq!(flat.len(), 4);
        assert_eq!(layout.groups()[0].section.series, [0]);
        assert_eq!(layout.groups()[0].nested.as_ref().unwrap().series, [1, 2]);
        assert_eq!(layout.groups()[1].section.series, [3]);
        assert_eq!(flat[3].key.metric, ResourceMetric::MemoryUsedBytes);
    }

    #[test]
    fn collapsed_core_charts_are_not_loaded() {
        let (mut layout, _) = layout();
        assert_eq!(layout.open_charts(), [0, 3]);
        layout.toggle("cpu.cores", false);
        assert_eq!(layout.open_charts(), [0, 1, 2, 3]);
    }

    #[test]
    fn closing_a_group_hides_its_nested_section_too() {
        let (mut layout, _) = layout();
        layout.toggle("cpu.cores", false);
        layout.toggle("cpu", true);
        assert_eq!(layout.open_charts(), [3]);
    }

    #[test]
    fn set_all_opens_and_closes_every_section() {
        let (mut layout, _) = layout();
        layout.set_all(true);
        assert_eq!(layout.open_charts(), [0, 1, 2, 3]);
        layout.set_all(false);
        assert!(layout.open_charts().is_empty());
    }

    fn titles(flat: &[SeriesDescriptor]) -> impl Fn(usize) -> String + '_ {
        move |i| format!("{:?}", flat[i].key.metric)
    }

    #[test]
    fn filter_keeps_matching_charts_and_opens_collapsed_sections() {
        let (layout, flat) = layout();
        let groups = layout.matching("memory", titles(&flat));
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].section.series, [3]);
        let groups = layout.matching("core", titles(&flat));
        assert_eq!(groups.len(), 1);
        assert!(groups[0].section.series.is_empty());
        assert_eq!(groups[0].nested.as_ref().unwrap().series, [1, 2]);
        // The cores section is closed by default but a filter match counts as open.
        assert!(layout.open_charts_in(&groups, false).is_empty());
        assert_eq!(layout.open_charts_in(&groups, true), [1, 2]);
    }

    #[test]
    fn filter_without_matches_is_empty_and_blank_keeps_all() {
        let (layout, flat) = layout();
        assert!(layout.matching("zzz", titles(&flat)).is_empty());
        assert_eq!(layout.matching("  ", titles(&flat)).len(), 2);
    }

    #[test]
    fn open_state_survives_a_replace() {
        let (mut layout, _) = layout();
        layout.toggle("memory", true);
        let groups = group_series(&[descriptor(ResourceMetric::MemoryUsedBytes, None)]);
        layout.replace(&groups);
        assert!(layout.open_charts().is_empty());
    }
}
