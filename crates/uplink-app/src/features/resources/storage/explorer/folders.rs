//! The Folders view: a drill-down tree of the scan. Only the rows of expanded folders exist; the
//! children of a folder are read, sorted and cached the first time it opens.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use uplink_osops::attribution::Safety;
use uplink_osops::scan::{DirFlags, DirId, ScanTree, SizeMode};

use super::rows::{
    attribution_cell, items_cell, name_cell, share_cell, size_cell, Marks, Row, RowKey, Tag,
};
use super::search::SearchOutcome;
use crate::features::resources::storage::attribution::{Attribution, Confidence, NodeAttribution};
use crate::features::resources::storage::model::METADATA_NOTE;
use crate::format::units::format_size;
use crate::kit::badge::Tone;
use crate::kit::table::{Column, ExpandSet, TreeInfo};

pub const NOT_ACCOUNTED_NOTE: &str = "Space this drive uses that the scan did not find: folders it could not read, the system's own files and other users' data";
pub const MEASURED_NOTE: &str = "measured as administrator";
pub const RESCANNED_NOTE: &str = "rescanned as you";

/// Children of folders, largest first, kept until the tree or the size mode changes.
#[derive(Debug, Default)]
pub struct OrderCache {
    orders: HashMap<DirId, Arc<[DirId]>>,
}

impl OrderCache {
    pub fn clear(&mut self) {
        self.orders.clear();
    }

    pub fn children(&mut self, tree: &ScanTree, id: DirId) -> Arc<[DirId]> {
        self.orders
            .entry(id)
            .or_insert_with(|| tree.children(id).into())
            .clone()
    }

    pub fn len(&self) -> usize {
        self.orders.len()
    }

    pub fn is_empty(&self) -> bool {
        self.orders.is_empty()
    }
}

/// What the rows are built from.
pub struct FolderSource<'a> {
    pub tree: &'a ScanTree,
    pub attribution: Option<&'a Attribution>,
    pub mode: SizeMode,
    /// Space the drive uses that the scan did not find, when that is meaningful.
    pub unaccounted: Option<u64>,
    /// Measuring with administrator rights can be offered.
    pub measure_allowed: bool,
    pub measured: &'a HashSet<DirId>,
    pub rescanned: &'a HashSet<DirId>,
    pub filter: Option<&'a SearchOutcome>,
}

impl FolderSource<'_> {
    fn visible_children(&self, orders: &mut OrderCache, id: DirId) -> Arc<[DirId]> {
        let all = orders.children(self.tree, id);
        match self.filter {
            Some(filter) if !filter.matched.contains(&id) => {
                all.iter().copied().filter(|c| filter.shows(*c)).collect()
            }
            _ => all,
        }
    }

    fn has_children(&self, orders: &mut OrderCache, id: DirId) -> bool {
        match self.filter {
            Some(filter) if !filter.matched.contains(&id) => {
                !self.visible_children(orders, id).is_empty()
            }
            _ => self.tree.node(id).dirs > 0,
        }
    }
}

/// The folders to open when a scan is first shown: the roots and the largest path two levels
/// down.
pub fn default_expanded(tree: &ScanTree) -> Vec<DirId> {
    let mut open = Vec::new();
    for root in tree.root_ids() {
        open.push(root);
        let mut current = root;
        for _ in 0..2 {
            match tree.children(current).first() {
                Some(child) => {
                    open.push(*child);
                    current = *child;
                }
                None => break,
            }
        }
    }
    open
}

/// The flat rows of the tree below `focus` (the roots when `None`).
pub fn rows(
    source: &FolderSource<'_>,
    focus: Option<DirId>,
    expanded: &ExpandSet,
    orders: &mut OrderCache,
) -> Vec<Row> {
    let mut out = Vec::new();
    let top: Vec<DirId> = match focus {
        Some(id) => source.visible_children(orders, id).to_vec(),
        None => source.tree.root_ids(),
    };
    let parent_size = match focus {
        Some(id) => source.tree.node(id).size(source.mode),
        None => top
            .iter()
            .map(|id| source.tree.node(*id).size(source.mode))
            .sum(),
    };
    for id in top {
        push_dir(source, id, 0, parent_size, expanded, orders, &mut out);
    }
    if focus.is_none() && source.filter.is_none() {
        if let Some(bytes) = source.unaccounted.filter(|bytes| *bytes > 0) {
            out.push(not_accounted_row(source, bytes));
        }
    }
    out
}

fn not_accounted_row(source: &FolderSource<'_>, bytes: u64) -> Row {
    let scanned: u64 = source
        .tree
        .root_ids()
        .iter()
        .map(|id| source.tree.node(*id).size(source.mode))
        .sum();
    let mut row = Row::new(RowKey::NotAccounted, "Not accounted for");
    row.size = bytes;
    row.size_text = format_size(Some(bytes));
    row.share = share_of(bytes, scanned.saturating_add(bytes));
    row.note = Some(NOT_ACCOUNTED_NOTE.to_owned());
    row.marks.pseudo = true;
    row
}

fn share_of(part: u64, whole: u64) -> f32 {
    if whole == 0 {
        0.0
    } else {
        (part as f64 / whole as f64).min(1.0) as f32
    }
}

fn push_dir(
    source: &FolderSource<'_>,
    id: DirId,
    depth: u16,
    parent_size: u64,
    expanded: &ExpandSet,
    orders: &mut OrderCache,
    out: &mut Vec<Row>,
) {
    let has_children = source.has_children(orders, id);
    let open = has_children && expanded.contains(u64::from(id.0));
    let mut row = dir_row(source, id, parent_size);
    row.tree = TreeInfo {
        depth,
        has_children,
        expanded: open,
    };
    let size = source.tree.node(id).size(source.mode);
    out.push(row);
    if open {
        for child in source.visible_children(orders, id).iter() {
            push_dir(source, *child, depth + 1, size, expanded, orders, out);
        }
    }
}

/// One folder as a row; the tree position is left for the caller.
pub fn dir_row(source: &FolderSource<'_>, id: DirId, parent_size: u64) -> Row {
    let tree = source.tree;
    let node = tree.node(id);
    let size = node.size(source.mode);
    let mut row = Row::new(RowKey::Dir(id), tree.display_name(id));
    row.size = size;
    row.size_text = format_size(Some(size));
    row.share = share_of(size, parent_size);
    row.items = node.files.to_string();
    row.marks = Marks {
        dimmed: source
            .filter
            .is_some_and(|filter| !filter.matched.contains(&id)),
        ..Marks::default()
    };

    let measured = source.measured.contains(&id);
    let flags = node.flags;
    if flags.intersects(DirFlags::SYSTEM_METADATA | DirFlags::UNPLACED) {
        row.marks.pseudo = true;
        row.note = Some(METADATA_NOTE.to_owned());
    }
    row.suffix = suffix_for(flags, measured, source.rescanned.contains(&id));
    row.marks.measured = measured;
    if flags.contains(DirFlags::UNREADABLE) && !measured {
        row.marks.unreadable = true;
        row.can_measure = source.measure_allowed;
    }
    row.attribution = source
        .attribution
        .and_then(|attribution| tag_for(attribution.for_dir(id)));
    row
}

fn suffix_for(flags: DirFlags, measured: bool, rescanned: bool) -> Option<String> {
    let mut notes: Vec<&str> = Vec::new();
    if flags.contains(DirFlags::UNREADABLE) && !measured {
        notes.push("can't be read");
    }
    if measured {
        notes.push(MEASURED_NOTE);
    }
    if rescanned {
        notes.push(RESCANNED_NOTE);
    }
    if flags.contains(DirFlags::LINK_SKIPPED) {
        notes.push("link, not followed");
    }
    if flags.contains(DirFlags::CLOUD_SKIPPED) {
        notes.push("cloud folder, not scanned");
    }
    if flags.contains(DirFlags::MOUNT_SKIPPED) {
        notes.push("another drive, scanned on its own");
    }
    if flags.contains(DirFlags::SUBVOLUME) {
        notes.push("subvolume");
    }
    if flags.contains(DirFlags::ERROR) {
        notes.push("could not be listed");
    }
    if flags.contains(DirFlags::PARTIAL) {
        notes.push("partial");
    }
    (!notes.is_empty()).then(|| format!("({})", notes.join(", ")))
}

/// The most specific owner of a place: an app, else a service, else a well-known location. A
/// guess reads muted with "likely".
pub fn tag_for(attribution: NodeAttribution<'_>) -> Option<Tag> {
    if let Some(app) = attribution.app {
        return Some(match app.confidence {
            Confidence::Exact => Tag::new(app.name.clone(), Tone::Info),
            Confidence::Likely => Tag::new(format!("{} (likely)", app.name), Tone::Info).muted(),
        });
    }
    if let Some(service) = attribution.service {
        let name = if service.display_name.is_empty() {
            &service.name
        } else {
            &service.display_name
        };
        return Some(Tag::new(format!("{name} (service)"), Tone::Neutral));
    }
    attribution.known.map(|known| {
        let tone = match known.safety {
            Safety::SafeToClear => Tone::Success,
            Safety::UseTool { .. } => Tone::Warning,
            Safety::ManagedBySystem | Safety::Personal => Tone::Neutral,
        };
        Tag::new(known.label, tone)
    })
}

pub fn columns() -> Vec<Column<Row, super::super::Message>> {
    vec![
        Column::new_with("name", "Name", name_cell).fill(4),
        Column::new_with("size", "Size", size_cell).fixed(100.0),
        Column::new_with("share", "Share of parent", share_cell).fixed(190.0),
        Column::new_with("items", "Items", items_cell).fixed(90.0),
        Column::new_with("owner", "Used by", attribution_cell).fill(2),
    ]
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use uplink_osops::scan::model::units_from_str;
    use uplink_osops::scan::{BuildLimits, FileFlags, ScanTreeBuilder};

    use super::*;

    /// root/{big/{inner 600}, small 100, locked (unreadable)}
    fn tree() -> ScanTree {
        let mut builder = ScanTreeBuilder::new(BuildLimits::default());
        let root = builder.add_root(Path::new("/data"), "v");
        let big = builder.add_dir(root, &units_from_str("big"), DirFlags::empty());
        let inner = builder.add_dir(big, &units_from_str("inner"), DirFlags::empty());
        builder.add_file(
            inner,
            &units_from_str("a.bin"),
            600,
            500,
            FileFlags::empty(),
        );
        let small = builder.add_dir(root, &units_from_str("small"), DirFlags::empty());
        builder.add_file(
            small,
            &units_from_str("b.bin"),
            100,
            900,
            FileFlags::empty(),
        );
        builder.add_dir(root, &units_from_str("locked"), DirFlags::UNREADABLE);
        builder.finish()
    }

    fn source<'a>(
        tree: &'a ScanTree,
        mode: SizeMode,
        sets: &'a (HashSet<DirId>, HashSet<DirId>),
    ) -> FolderSource<'a> {
        FolderSource {
            tree,
            attribution: None,
            mode,
            unaccounted: None,
            measure_allowed: true,
            measured: &sets.0,
            rescanned: &sets.1,
            filter: None,
        }
    }

    fn names(rows: &[Row]) -> Vec<&str> {
        rows.iter().map(|row| row.name.as_str()).collect()
    }

    #[test]
    fn opening_a_folder_shows_its_children_largest_first() {
        let tree = tree();
        let sets = Default::default();
        let source = source(&tree, SizeMode::Allocated, &sets);
        let mut orders = OrderCache::default();
        let mut open = ExpandSet::default();
        let root = tree.root_ids()[0];
        open.set(u64::from(root.0), true);
        let rows = rows(&source, None, &open, &mut orders);
        assert_eq!(names(&rows), ["/data", "big", "small", "locked"]);
        assert_eq!(rows[1].tree.depth, 1);
        assert!(rows[1].tree.has_children && !rows[1].tree.expanded);
    }

    #[test]
    fn switching_the_size_mode_changes_the_order() {
        let mut tree = tree();
        let sets = Default::default();
        let mut open = ExpandSet::default();
        let root = tree.root_ids()[0];
        open.set(u64::from(root.0), true);
        let mut orders = OrderCache::default();
        let allocated = rows(
            &source(&tree, SizeMode::Allocated, &sets),
            None,
            &open,
            &mut orders,
        );
        assert_eq!(names(&allocated)[1], "big");
        tree.set_size_mode(SizeMode::Logical);
        orders.clear();
        let logical = rows(
            &source(&tree, SizeMode::Logical, &sets),
            None,
            &open,
            &mut orders,
        );
        assert_eq!(names(&logical)[1], "small");
    }

    #[test]
    fn an_unreadable_folder_offers_measuring_only_when_allowed() {
        let tree = tree();
        let sets = Default::default();
        let mut open = ExpandSet::default();
        open.set(u64::from(tree.root_ids()[0].0), true);
        let mut orders = OrderCache::default();
        let mut allowed = source(&tree, SizeMode::Allocated, &sets);
        let locked = |rows: Vec<Row>| rows.into_iter().find(|row| row.name == "locked").unwrap();
        let row = locked(rows(&allowed, None, &open, &mut orders));
        assert!(row.marks.unreadable && row.can_measure);
        allowed.measure_allowed = false;
        let row = locked(rows(&allowed, None, &open, &mut orders));
        assert!(row.marks.unreadable && !row.can_measure);
    }

    #[test]
    fn a_measured_folder_is_flagged_and_no_longer_unreadable() {
        let tree = tree();
        let locked = tree
            .root_ids()
            .iter()
            .flat_map(|root| tree.children(*root))
            .find(|id| tree.display_name(*id) == "locked")
            .unwrap();
        let sets = (HashSet::from([locked]), HashSet::new());
        let source = source(&tree, SizeMode::Allocated, &sets);
        let row = dir_row(&source, locked, 100);
        assert!(row.marks.measured && !row.marks.unreadable && !row.can_measure);
        assert!(row.suffix.unwrap().contains(MEASURED_NOTE));
    }

    #[test]
    fn the_not_accounted_row_closes_the_root_level() {
        let tree = tree();
        let sets = Default::default();
        let mut source = source(&tree, SizeMode::Allocated, &sets);
        source.unaccounted = Some(4096);
        let rows = rows(
            &source,
            None,
            &ExpandSet::default(),
            &mut OrderCache::default(),
        );
        let last = rows.last().unwrap();
        assert_eq!(last.key, RowKey::NotAccounted);
        assert!(last.note.as_deref().unwrap().contains("did not find"));
    }

    #[test]
    fn pseudo_folders_are_marked_and_explained() {
        let mut builder = ScanTreeBuilder::new(BuildLimits::default());
        let root = builder.add_root(Path::new("/data"), "v");
        builder.add_dir(
            root,
            &units_from_str("NTFS metadata"),
            DirFlags::SYSTEM_METADATA,
        );
        let tree = builder.finish();
        let sets = Default::default();
        let source = source(&tree, SizeMode::Allocated, &sets);
        let child = tree.children(tree.root_ids()[0])[0];
        let row = dir_row(&source, child, 0);
        assert!(row.marks.pseudo);
        assert!(row.note.unwrap().contains("NTFS metadata"));
        assert!(!row.can_measure);
    }

    #[test]
    fn the_default_view_opens_the_largest_path_two_levels_down() {
        let tree = tree();
        let open = default_expanded(&tree);
        let names: Vec<String> = open.iter().map(|id| tree.display_name(*id)).collect();
        assert_eq!(names, ["/data", "big", "inner"]);
    }

    #[test]
    fn a_filter_shows_matches_and_dims_their_ancestors() {
        let tree = tree();
        let root = tree.root_ids()[0];
        let big = tree.children(root)[0];
        let inner = tree.children(big)[0];
        let filter = SearchOutcome {
            matched: HashSet::from([inner]),
            ancestors: HashSet::from([root, big]),
            ..SearchOutcome::default()
        };
        let sets = Default::default();
        let mut source = source(&tree, SizeMode::Allocated, &sets);
        source.filter = Some(&filter);
        let mut open = ExpandSet::default();
        open.set(u64::from(root.0), true);
        open.set(u64::from(big.0), true);
        let rows = rows(&source, None, &open, &mut OrderCache::default());
        assert_eq!(names(&rows), ["/data", "big", "inner"]);
        assert!(rows[0].marks.dimmed && rows[1].marks.dimmed && !rows[2].marks.dimmed);
    }
}
