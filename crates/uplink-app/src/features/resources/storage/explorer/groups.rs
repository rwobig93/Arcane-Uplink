//! The Apps, Services and Categories views: the roll-ups of the attribution, each group opening
//! onto the folders and files where its space starts.

use std::collections::HashSet;

use uplink_osops::attribution::Category;
use uplink_osops::scan::{DirFlags, DirId, NodeRef, ScanTree, SizeMode};

use super::rows::{detail_cell, items_cell, name_cell, share_cell, size_cell, Marks, Row, RowKey};
use crate::features::resources::storage::attribution::{Attribution, Confidence, Group, GroupKey};
use crate::features::resources::storage::cleanup_hint::safety_label;
use crate::format::units::format_size;
use crate::kit::table::{Column, ExpandSet, TreeInfo};

/// Places listed under one group; the rest are summarised in a "more" row.
pub const PLACES_LISTED: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupKind {
    Apps,
    Services,
    Categories,
}

pub struct GroupSource<'a> {
    pub kind: GroupKind,
    pub tree: &'a ScanTree,
    pub attribution: &'a Attribution,
    pub mode: SizeMode,
    pub windows: bool,
    /// Keeps the groups whose label contains this text.
    pub query: &'a str,
    pub category: Option<Category>,
    pub measured: &'a HashSet<DirId>,
    pub measure_allowed: bool,
}

impl GroupSource<'_> {
    fn groups(&self) -> &[Group] {
        match self.kind {
            GroupKind::Apps => self.attribution.by_app(),
            GroupKind::Services => self.attribution.by_service(),
            GroupKind::Categories => self.attribution.by_category(),
        }
    }

    pub fn total(&self) -> u64 {
        self.groups().iter().map(|group| group.bytes).sum()
    }
}

/// The key a group's expansion is kept under.
pub fn expand_key(key: GroupKey) -> u64 {
    match key {
        GroupKey::App(index) => u64::from(index),
        GroupKey::Service(index) => (1 << 32) | u64::from(index),
        GroupKey::Category(category) => (2 << 32) | category as u64,
        GroupKey::Unattributed => 3 << 32,
        GroupKey::Unreadable => 4 << 32,
    }
}

pub fn rows(source: &GroupSource<'_>, open: &ExpandSet) -> Vec<Row> {
    let total = source.total();
    let query = source.query.trim().to_lowercase();
    let mut out = Vec::new();
    for group in source.groups() {
        if !query.is_empty() && !group.label.to_lowercase().contains(&query) {
            continue;
        }
        if let (Some(wanted), GroupKey::Category(category)) = (source.category, group.key) {
            if wanted != category {
                continue;
            }
        } else if source.category.is_some() && source.kind == GroupKind::Categories {
            continue;
        }
        let expanded = open.contains(expand_key(group.key));
        let mut row = group_row(source, group, total);
        row.tree.expanded = expanded && row.tree.has_children;
        out.push(row);
        if row_open(&out) {
            push_places(source, group, &mut out);
        }
    }
    out
}

fn row_open(rows: &[Row]) -> bool {
    rows.last().is_some_and(|row| row.tree.expanded)
}

fn group_row(source: &GroupSource<'_>, group: &Group, total: u64) -> Row {
    let mut row = Row::new(RowKey::Group(group.key), group.label.clone());
    row.size = group.bytes;
    row.size_text = format_size(Some(group.bytes));
    row.share = if total == 0 {
        0.0
    } else {
        (group.bytes as f64 / total as f64).min(1.0) as f32
    };
    row.items = group.nodes.len().to_string();
    row.tree = TreeInfo {
        depth: 0,
        has_children: !group.nodes.is_empty(),
        expanded: false,
    };
    match group.key {
        GroupKey::Category(_) => {
            let known = group.nodes.iter().find_map(|node| match node {
                NodeRef::Dir(id) => source.attribution.for_dir(*id).known,
                NodeRef::File(id) => source.attribution.for_file(*id, source.tree).known,
            });
            if let Some(known) = known {
                row.detail = safety_label(known.safety, source.windows).to_owned();
            }
        }
        GroupKey::App(index) => {
            if let Some(app) = source.attribution.app(index) {
                if app.confidence == Confidence::Likely {
                    row.detail = "Likely".to_owned();
                }
            }
        }
        GroupKey::Unreadable => {
            row.marks = Marks {
                unreadable: true,
                ..Marks::default()
            };
            row.note = Some("Folders the scan could not read".to_owned());
        }
        GroupKey::Unattributed => {
            row.note = Some("Space that belongs to no known app, service or location".to_owned());
        }
        GroupKey::Service(_) => {}
    }
    row
}

fn push_places(source: &GroupSource<'_>, group: &Group, out: &mut Vec<Row>) {
    let tree = source.tree;
    let mut places: Vec<(NodeRef, u64)> = group
        .nodes
        .iter()
        .filter_map(|node| match node {
            NodeRef::Dir(id) if tree.contains(*id) => {
                Some((*node, tree.node(*id).size(source.mode)))
            }
            NodeRef::File(id) => Some((*node, tree.file(*id).size(source.mode))),
            NodeRef::Dir(_) => None,
        })
        .collect();
    places.sort_by_key(|place| std::cmp::Reverse(place.1));
    let hidden = places.len().saturating_sub(PLACES_LISTED);
    places.truncate(PLACES_LISTED);
    for (node, size) in places {
        let mut row = match node {
            NodeRef::Dir(id) => {
                let mut row = Row::new(
                    RowKey::GroupNode(group.key, node),
                    tree.path(id).to_string_lossy().into_owned(),
                );
                let flags = tree.node(id).flags;
                let measured = source.measured.contains(&id);
                row.marks.unreadable = flags.contains(DirFlags::UNREADABLE) && !measured;
                row.marks.measured = measured;
                row.can_measure = row.marks.unreadable && source.measure_allowed;
                row.items = tree.node(id).files.to_string();
                row
            }
            NodeRef::File(id) => Row::new(
                RowKey::GroupNode(group.key, node),
                tree.file_path(id).to_string_lossy().into_owned(),
            ),
        };
        row.size = size;
        row.size_text = format_size(Some(size));
        row.share = if group.bytes == 0 {
            0.0
        } else {
            (size as f64 / group.bytes as f64).min(1.0) as f32
        };
        row.tree.depth = 1;
        out.push(row);
    }
    if hidden > 0 {
        let mut row = Row::new(RowKey::More(group.key), format!("{hidden} more places"));
        row.tree.depth = 1;
        row.marks.dimmed = true;
        out.push(row);
    }
}

pub fn columns() -> Vec<Column<Row, super::super::Message>> {
    vec![
        Column::new_with("name", "Name", name_cell).fill(4),
        Column::new_with("size", "Size", size_cell).fixed(110.0),
        Column::new_with("share", "Share", share_cell).fixed(190.0),
        Column::new_with("items", "Places", items_cell).fixed(90.0),
        Column::new_with("detail", "Note", detail_cell).fill(2),
    ]
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::Path;

    use uplink_osops::attribution::PathStyle;
    use uplink_osops::attribution::{KnownLocations, PathEnv};
    use uplink_osops::scan::model::units_from_str;
    use uplink_osops::scan::{BuildLimits, FileFlags, ScanTreeBuilder};
    use uplink_proto::installs::{PackageKey, PackageRecord, PackageSourceKind};

    use super::*;
    use crate::features::resources::storage::attribution::{Attributor, UNATTRIBUTED, UNREADABLE};

    /// C:\{Program Files\App (400), Windows\WinSxS (5000), Locked (unreadable), notes.txt 70}
    fn setup() -> (ScanTree, Attribution) {
        let mut builder = ScanTreeBuilder::new(BuildLimits {
            notable_file_min: 1,
            ..BuildLimits::default()
        });
        let root = builder.add_root(Path::new(r"C:\"), "vol");
        let pf = builder.add_dir(root, &units_from_str("Program Files"), DirFlags::empty());
        let app = builder.add_dir(pf, &units_from_str("App"), DirFlags::empty());
        let windows = builder.add_dir(root, &units_from_str("Windows"), DirFlags::empty());
        let winsxs = builder.add_dir(windows, &units_from_str("WinSxS"), DirFlags::empty());
        builder.add_dir(root, &units_from_str("Locked"), DirFlags::UNREADABLE);
        for (dir, name, size) in [
            (app, "app.exe", 400),
            (winsxs, "big.cab", 5000),
            (root, "notes.txt", 70),
        ] {
            builder.add_file(dir, &units_from_str(name), size, size, FileFlags::empty());
        }
        let tree = builder.finish();
        let mut record = PackageRecord::new(
            PackageKey("reg:app".into()),
            "App",
            PackageSourceKind::WindowsRegistry,
        );
        record.install_location = Some(r"C:\Program Files\App".into());
        let attributor = Attributor::with(
            PathStyle::Windows,
            Some(r"C:\Windows".into()),
            None,
            Some(r"C:\Users\me".into()),
        );
        let known = KnownLocations::for_env(&PathEnv::new(
            PathStyle::Windows,
            [("SystemRoot", r"C:\Windows"), ("SystemDrive", "C:")],
        ));
        let attribution = attributor.build(&tree, &[record], &[], &known, &HashMap::new());
        (tree, attribution)
    }

    fn source<'a>(
        kind: GroupKind,
        tree: &'a ScanTree,
        attribution: &'a Attribution,
        measured: &'a HashSet<DirId>,
    ) -> GroupSource<'a> {
        GroupSource {
            kind,
            tree,
            attribution,
            mode: SizeMode::Allocated,
            windows: true,
            query: "",
            category: None,
            measured,
            measure_allowed: true,
        }
    }

    #[test]
    fn each_grouped_view_adds_up_to_the_scan_total_and_ends_with_the_rest() {
        let (tree, attribution) = setup();
        let measured = HashSet::new();
        for kind in [GroupKind::Apps, GroupKind::Services, GroupKind::Categories] {
            let source = source(kind, &tree, &attribution, &measured);
            let rows = rows(&source, &ExpandSet::default());
            assert_eq!(
                rows.iter().map(|row| row.size).sum::<u64>(),
                tree.totals().alloc,
                "{kind:?}"
            );
            let tail: Vec<&str> = rows
                .iter()
                .rev()
                .take(2)
                .map(|row| row.name.as_str())
                .collect();
            assert!(
                tail.contains(&UNATTRIBUTED) || tail.contains(&UNREADABLE),
                "{kind:?}"
            );
        }
    }

    #[test]
    fn a_category_shows_its_safety_label() {
        let (tree, attribution) = setup();
        let measured = HashSet::new();
        let source = source(GroupKind::Categories, &tree, &attribution, &measured);
        let rows = rows(&source, &ExpandSet::default());
        let store = rows
            .iter()
            .find(|row| row.name == Category::ComponentStore.label())
            .unwrap();
        assert_eq!(store.detail, "Use a tool");
    }

    #[test]
    fn opening_the_unreadable_group_offers_measuring_its_folders() {
        let (tree, attribution) = setup();
        let measured = HashSet::new();
        let source = source(GroupKind::Apps, &tree, &attribution, &measured);
        let mut open = ExpandSet::default();
        open.set(expand_key(GroupKey::Unreadable), true);
        let rows = rows(&source, &open);
        let locked = rows
            .iter()
            .find(|row| matches!(row.key, RowKey::GroupNode(GroupKey::Unreadable, _)))
            .unwrap();
        assert!(locked.name.ends_with("Locked"));
        assert!(locked.can_measure && locked.marks.unreadable);
        assert_eq!(locked.tree.depth, 1);
    }

    #[test]
    fn the_category_chip_keeps_only_that_category() {
        let (tree, attribution) = setup();
        let measured = HashSet::new();
        let mut source = source(GroupKind::Categories, &tree, &attribution, &measured);
        source.category = Some(Category::ComponentStore);
        let rows = rows(&source, &ExpandSet::default());
        assert_eq!(rows.len(), 1);
    }
}
