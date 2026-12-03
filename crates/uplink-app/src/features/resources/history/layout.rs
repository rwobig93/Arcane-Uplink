//! Which History sections exist, which chart sits in which, and which sections are open.

use std::collections::HashMap;

use uplink_proto::resources::SeriesDescriptor;

use super::groups::Group;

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
    pub fn open_charts(&self) -> Vec<usize> {
        let mut charts = Vec::new();
        for group in &self.groups {
            if !self.is_open(&group.section) {
                continue;
            }
            charts.extend(&group.section.series);
            if let Some(nested) = group.nested.as_ref().filter(|n| self.is_open(n)) {
                charts.extend(&nested.series);
            }
        }
        charts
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

    #[test]
    fn open_state_survives_a_replace() {
        let (mut layout, _) = layout();
        layout.toggle("memory", true);
        let groups = group_series(&[descriptor(ResourceMetric::MemoryUsedBytes, None)]);
        layout.replace(&groups);
        assert!(layout.open_charts().is_empty());
    }
}
