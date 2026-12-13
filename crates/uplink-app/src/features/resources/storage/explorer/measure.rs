//! Turns the answer of "Measure with administrator rights" into a small tree that replaces an
//! unreadable folder's node. Sizes only: the result is shown, flagged, and never written to the
//! saved scan.

use std::collections::HashMap;
use std::path::Path;

use uplink_osops::scan::model::units_from_str;
use uplink_osops::scan::{
    BuildLimits, DirFlags, DirId, FileFlags, ScanTree, ScanTreeBuilder, SizeMode,
};
use uplink_proto::actions::{MeasuredNode, MeasuredTree};

/// What a folder of the measured tree still has to count itself once its children and listed
/// files are taken out.
struct Remainder {
    dir: DirId,
    bytes: u64,
    files: u32,
}

/// The measured folders as a one-root tree whose totals equal the measurement. The agent reports
/// one size per folder; it fills both size columns.
pub fn tree_of(measured: &MeasuredTree, volume_id: &str, mode: SizeMode) -> ScanTree {
    let mut builder = ScanTreeBuilder::new(BuildLimits {
        notable_file_min: 1,
        size_mode: mode,
        ..BuildLimits::default()
    });
    let root = builder.add_root(Path::new(&measured.root.path), volume_id);
    let mut remainders = Vec::new();
    let mut by_path: HashMap<String, DirId> = HashMap::new();
    add_node(
        &mut builder,
        root,
        &measured.root,
        &mut remainders,
        &mut by_path,
    );

    for file in &measured.top_files {
        let Some(dir) = Path::new(&file.path)
            .parent()
            .and_then(|parent| by_path.get(parent.to_string_lossy().as_ref()).copied())
        else {
            continue;
        };
        let name = Path::new(&file.path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        builder.add_file(
            dir,
            &units_from_str(&name),
            file.bytes,
            file.bytes,
            FileFlags::empty(),
        );
        if let Some(remainder) = remainders.iter_mut().find(|r| r.dir == dir) {
            remainder.bytes = remainder.bytes.saturating_sub(file.bytes);
            remainder.files = remainder.files.saturating_sub(1);
        }
    }
    for remainder in remainders {
        builder.add_dir_totals(
            remainder.dir,
            remainder.bytes,
            remainder.bytes,
            remainder.files,
        );
    }
    builder.finish()
}

fn add_node(
    builder: &mut ScanTreeBuilder,
    id: DirId,
    node: &MeasuredNode,
    remainders: &mut Vec<Remainder>,
    by_path: &mut HashMap<String, DirId>,
) {
    by_path.insert(node.path.clone(), id);
    let mut bytes = node.bytes;
    let mut files = u32::try_from(node.files).unwrap_or(u32::MAX);
    for child in &node.children {
        bytes = bytes.saturating_sub(child.bytes);
        files = files.saturating_sub(u32::try_from(child.files).unwrap_or(u32::MAX));
    }
    remainders.push(Remainder {
        dir: id,
        bytes,
        files,
    });
    for child in &node.children {
        let child_id = builder.add_dir(id, &units_from_str(&child.name), DirFlags::empty());
        add_node(builder, child_id, child, remainders, by_path);
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::actions::MeasuredFile;

    use super::*;

    fn node(
        name: &str,
        path: &str,
        bytes: u64,
        files: u64,
        children: Vec<MeasuredNode>,
    ) -> MeasuredNode {
        MeasuredNode {
            name: name.into(),
            path: path.into(),
            bytes,
            files,
            children,
        }
    }

    fn measured() -> MeasuredTree {
        let sep = std::path::MAIN_SEPARATOR;
        let root_path = format!("{sep}vault");
        let child_path = format!("{root_path}{sep}docker");
        MeasuredTree {
            root: node(
                &root_path,
                &root_path,
                1000,
                10,
                vec![node("docker", &child_path, 700, 6, vec![])],
            ),
            top_files: vec![MeasuredFile {
                path: format!("{child_path}{sep}image.tar"),
                bytes: 500,
            }],
            unreadable: 0,
            truncated: false,
        }
    }

    #[test]
    fn the_merged_tree_keeps_the_measured_totals_and_lists_the_top_files() {
        let tree = tree_of(&measured(), "vol", SizeMode::Allocated);
        let totals = tree.totals();
        assert_eq!(totals.alloc, 1000);
        assert_eq!(totals.files, 10);
        assert_eq!(tree.largest_files(10, None).len(), 1);
    }

    #[test]
    fn the_result_replaces_an_unreadable_node_and_clears_its_flag() {
        let sep = std::path::MAIN_SEPARATOR;
        let mut builder = ScanTreeBuilder::new(BuildLimits::default());
        let root = builder.add_root(Path::new(&format!("{sep}")), "vol");
        let locked = builder.add_dir(root, &units_from_str("vault"), DirFlags::UNREADABLE);
        let mut whole = builder.finish();
        assert_eq!(whole.unreadable_count(), 1);

        let merged = tree_of(&measured(), "vol", SizeMode::Allocated);
        whole.replace_subtree(locked, merged).unwrap();
        assert_eq!(whole.unreadable_count(), 0);
        assert_eq!(whole.totals().alloc, 1000);
    }
}
