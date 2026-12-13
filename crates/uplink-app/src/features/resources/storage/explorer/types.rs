//! The Types view: space by file type.

use uplink_osops::scan::{DirId, ExtStat, ScanTree, SizeMode};

use super::rows::{items_cell, name_cell, share_cell, size_cell, Row, RowKey};
use crate::format::units::format_size;
use crate::kit::table::Column;

/// Types listed one by one; the rest share the "Other" row.
pub const LISTED: usize = 200;
pub const NO_EXTENSION: &str = "No extension";

fn size_of(stat: &ExtStat, mode: SizeMode) -> u64 {
    match mode {
        SizeMode::Allocated => stat.alloc,
        SizeMode::Logical => stat.logical,
    }
}

/// The type rows below `under` (the whole scan when `None`), largest first. `query` keeps the
/// types whose name contains it.
pub fn rows(tree: &ScanTree, mode: SizeMode, under: Option<DirId>, query: &str) -> Vec<Row> {
    let stats = tree.ext_stats(under);
    let total: u64 = stats.iter().map(|stat| size_of(stat, mode)).sum();
    let query = query.trim().to_lowercase();
    let wanted = |stat: &&ExtStat| {
        query.is_empty()
            || stat.ext.contains(query.trim_start_matches('.'))
            || (stat.ext.is_empty() && NO_EXTENSION.to_lowercase().contains(&query))
    };
    let kept: Vec<&ExtStat> = stats.iter().filter(wanted).collect();
    let mut rows: Vec<Row> = kept
        .iter()
        .take(LISTED)
        .map(|stat| type_row(stat, mode, total))
        .collect();
    if kept.len() > LISTED {
        let rest = &kept[LISTED..];
        let size: u64 = rest.iter().map(|stat| size_of(stat, mode)).sum();
        let count: u64 = rest.iter().map(|stat| stat.count).sum();
        let mut row = Row::new(RowKey::OtherTypes, "Other");
        row.size = size;
        row.size_text = format_size(Some(size));
        row.items = count.to_string();
        row.share = share(size, total);
        row.note = Some(format!("{} more file types", rest.len()));
        rows.push(row);
    }
    rows
}

fn share(part: u64, whole: u64) -> f32 {
    if whole == 0 {
        0.0
    } else {
        (part as f64 / whole as f64).min(1.0) as f32
    }
}

fn type_row(stat: &ExtStat, mode: SizeMode, total: u64) -> Row {
    let name = if stat.ext.is_empty() {
        NO_EXTENSION.to_owned()
    } else {
        format!(".{}", stat.ext)
    };
    let size = size_of(stat, mode);
    let mut row = Row::new(RowKey::Ext(stat.ext.clone()), name);
    row.size = size;
    row.size_text = format_size(Some(size));
    row.items = stat.count.to_string();
    row.share = share(size, total);
    row
}

pub fn columns() -> Vec<Column<Row, super::super::Message>> {
    vec![
        Column::new_with("name", "Type", name_cell).fill(3),
        Column::new_with("items", "Files", items_cell).fixed(110.0),
        Column::new_with("size", "Size", size_cell).fixed(110.0),
        Column::new_with("share", "Share", share_cell).fixed(190.0),
    ]
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use uplink_osops::scan::model::units_from_str;
    use uplink_osops::scan::{BuildLimits, DirFlags, FileFlags, ScanTreeBuilder};

    use super::*;

    fn tree(names: &[(&str, u64)]) -> ScanTree {
        let mut builder = ScanTreeBuilder::new(BuildLimits::default());
        let root = builder.add_root(Path::new("/data"), "v");
        let dir = builder.add_dir(root, &units_from_str("d"), DirFlags::empty());
        for (name, size) in names {
            builder.add_file(dir, &units_from_str(name), *size, *size, FileFlags::empty());
        }
        builder.finish()
    }

    #[test]
    fn types_list_largest_first_with_a_no_extension_bucket() {
        let tree = tree(&[
            ("a.zip", 300),
            ("b.txt", 100),
            ("README", 50),
            ("c.zip", 100),
        ]);
        let rows = rows(&tree, SizeMode::Allocated, None, "");
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, [".zip", ".txt", NO_EXTENSION]);
        assert_eq!(rows[0].items, "2");
        assert_eq!(rows.iter().map(|r| r.size).sum::<u64>(), 550);
    }

    #[test]
    fn the_query_filters_types_and_the_rest_fold_into_other() {
        let files: Vec<(String, u64)> = (0..LISTED + 5)
            .map(|index| (format!("f.t{index}"), 10 + index as u64))
            .collect();
        let borrowed: Vec<(&str, u64)> = files.iter().map(|(n, s)| (n.as_str(), *s)).collect();
        let tree = tree(&borrowed);
        let all = rows(&tree, SizeMode::Allocated, None, "");
        assert_eq!(all.len(), LISTED + 1);
        assert_eq!(all.last().unwrap().key, RowKey::OtherTypes);
        let only = rows(&tree, SizeMode::Allocated, None, ".t7");
        assert!(only.iter().all(|row| row.name.contains("t7")));
    }
}
