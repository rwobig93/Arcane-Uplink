//! The Largest files view: a flat list of the biggest files the scan kept by name.

use uplink_osops::scan::{FileId, ScanTree, SizeMode};

use super::folders::tag_for;
use super::rows::{
    attribution_cell, by_name, by_size, detail_cell, kind_cell, name_cell, size_cell, Row, RowKey,
};
use crate::features::resources::storage::attribution::Attribution;
use crate::format::units::format_size;
use crate::kit::table::Column;

/// "Only files of 1 MiB or larger are listed", from the scan's own threshold.
pub fn threshold_note(tree: &ScanTree) -> String {
    format!(
        "Only files of {} or larger are listed",
        format_size(Some(tree.notable_min()))
    )
}

/// The rows for `files`, in the order given (largest first).
pub fn rows(
    tree: &ScanTree,
    attribution: Option<&Attribution>,
    mode: SizeMode,
    files: &[FileId],
    total: u64,
) -> Vec<Row> {
    files
        .iter()
        .map(|id| file_row(tree, attribution, mode, *id, total))
        .collect()
}

pub fn file_row(
    tree: &ScanTree,
    attribution: Option<&Attribution>,
    mode: SizeMode,
    id: FileId,
    total: u64,
) -> Row {
    let node = tree.file(id);
    let size = node.size(mode);
    let mut row = Row::new(RowKey::File(id), tree.file_display_name(id));
    row.detail = tree.path(node.dir()).to_string_lossy().into_owned();
    row.size = size;
    row.size_text = format_size(Some(size));
    row.share = if total == 0 {
        0.0
    } else {
        (size as f64 / total as f64).min(1.0) as f32
    };
    let ext = tree.file_ext(id);
    row.kind = if ext.is_empty() {
        "No extension".to_owned()
    } else {
        format!(".{ext}")
    };
    row.attribution = attribution.and_then(|a| tag_for(a.for_file(id, tree)));
    row
}

pub fn columns() -> Vec<Column<Row, super::super::Message>> {
    vec![
        Column::new_with("name", "Name", name_cell)
            .fill(2)
            .sortable(by_name),
        Column::new_with("folder", "Folder", detail_cell).fill(4),
        Column::new_with("size", "Size", size_cell)
            .fixed(100.0)
            .sortable(by_size),
        Column::new_with("kind", "Type", kind_cell).fixed(110.0),
        Column::new_with("owner", "Used by", attribution_cell).fill(2),
    ]
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use uplink_osops::scan::model::units_from_str;
    use uplink_osops::scan::{BuildLimits, DirFlags, FileFlags, ScanTreeBuilder};

    use super::*;

    #[test]
    fn rows_name_the_folder_type_and_size_of_each_file() {
        let mut builder = ScanTreeBuilder::new(BuildLimits::default());
        let root = builder.add_root(Path::new("/data"), "v");
        let dir = builder.add_dir(root, &units_from_str("videos"), DirFlags::empty());
        builder.add_file(
            dir,
            &units_from_str("Movie.MKV"),
            8 << 20,
            8 << 20,
            FileFlags::empty(),
        );
        let tree = builder.finish();
        let files = tree.largest_files(10, None);
        let rows = rows(&tree, None, SizeMode::Allocated, &files, 16 << 20);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "Movie.MKV");
        assert!(rows[0].detail.ends_with("videos"));
        assert_eq!(rows[0].kind, ".mkv");
        assert!((rows[0].share - 0.5).abs() < 0.001);
    }

    #[test]
    fn the_threshold_note_uses_the_scans_own_limit() {
        let mut builder = ScanTreeBuilder::new(BuildLimits::default());
        builder.add_root(Path::new("/data"), "v");
        let tree = builder.finish();
        assert!(threshold_note(&tree).starts_with("Only files of "));
    }
}
