//! A bounded summary of one folder tree for callers that need a small,
//! self-contained answer (the agent's measure action), built on the
//! walker.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::model::{DirId, ScanTree};
use super::options::{CancelToken, ScanOptions, ScanRoot};
use super::progress::{no_progress, ScanReport};
use super::walker::{scan_detached, DirEnumerator, ScanError};

/// Limits for [`measure`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MeasureCaps {
    /// Folders in the answer, the root included.
    pub max_nodes: usize,
    pub threads: Option<usize>,
}

impl Default for MeasureCaps {
    fn default() -> Self {
        Self {
            max_nodes: 5_000,
            threads: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeasuredNode {
    /// Display name (the full path for the root).
    pub name: String,
    /// `None` when the path is not valid Unicode.
    pub path: Option<String>,
    pub alloc: u64,
    pub logical: u64,
    pub files: u64,
    pub dirs: u64,
    pub flags: u16,
    pub children: Vec<MeasuredNode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeasuredFile {
    pub path: Option<String>,
    pub display_path: String,
    pub alloc: u64,
    pub logical: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeasuredTree {
    pub root: MeasuredNode,
    pub top_files: Vec<MeasuredFile>,
    pub unreadable: u64,
    /// Folders were left out because of `depth` or `max_nodes`.
    pub truncated: bool,
    pub report: ScanReport,
}

/// Measures `path` with the platform walker. Blocking.
pub fn measure(
    path: &Path,
    depth: u8,
    top_files: u16,
    caps: MeasureCaps,
    cancel: &CancelToken,
) -> Result<MeasuredTree, ScanError> {
    measure_with(
        Arc::new(super::PlatformEnumerator::new()),
        path,
        depth,
        top_files,
        caps,
        cancel,
    )
}

pub fn measure_with<E: DirEnumerator>(
    enumerator: Arc<E>,
    path: &Path,
    depth: u8,
    top_files: u16,
    caps: MeasureCaps,
    cancel: &CancelToken,
) -> Result<MeasuredTree, ScanError> {
    let options = ScanOptions {
        threads: caps.threads,
        // Keep every file by name so the largest `top_files` are exact even
        // in folders whose files are all below the default notable size.
        notable_file_min: 0,
        ..ScanOptions::for_roots(vec![ScanRoot::new(path, "")])
    };
    let outcome = scan_detached(enumerator, options, cancel.clone(), no_progress())?;
    Ok(summarise(
        &outcome.tree,
        outcome.report,
        depth,
        top_files,
        caps.max_nodes.max(1),
    ))
}

fn summarise(
    tree: &ScanTree,
    report: ScanReport,
    depth: u8,
    top_files: u16,
    max_nodes: usize,
) -> MeasuredTree {
    let root = tree.root_ids()[0];
    let mut truncated = false;
    // Breadth first so the node budget goes to the shallow levels.
    let mut order: Vec<(DirId, usize, u8)> = vec![(root, usize::MAX, 0)];
    let mut queue = VecDeque::from([(root, 0usize, 0u8)]);
    while let Some((id, index, level)) = queue.pop_front() {
        let children = tree.children(id);
        if level >= depth {
            truncated |= !children.is_empty();
            continue;
        }
        for child in children {
            if order.len() >= max_nodes {
                truncated = true;
                break;
            }
            order.push((child, index, level + 1));
            queue.push_back((child, order.len() - 1, level + 1));
        }
    }
    let mut nodes: Vec<MeasuredNode> = order
        .iter()
        .map(|&(id, _, level)| {
            let node = tree.node(id);
            MeasuredNode {
                name: if level == 0 {
                    tree.path(id).display().to_string()
                } else {
                    tree.display_name(id)
                },
                path: tree.utf8_path(id),
                alloc: node.alloc,
                logical: node.logical,
                files: u64::from(node.files),
                dirs: u64::from(node.dirs),
                flags: node.flags.bits(),
                children: Vec::new(),
            }
        })
        .collect();
    // Children come after their parent, so attaching from the back keeps
    // every subtree complete before it moves.
    for index in (1..nodes.len()).rev() {
        let parent = order[index].1;
        let node = std::mem::replace(
            &mut nodes[index],
            MeasuredNode {
                name: String::new(),
                path: None,
                alloc: 0,
                logical: 0,
                files: 0,
                dirs: 0,
                flags: 0,
                children: Vec::new(),
            },
        );
        nodes[parent].children.push(node);
    }
    let mut root_node = nodes.swap_remove(0);
    sort_children(&mut root_node);
    let top_files = tree
        .largest_files(usize::from(top_files), None)
        .into_iter()
        .map(|id| {
            let file = tree.file(id);
            MeasuredFile {
                path: tree.utf8_file_path(id),
                display_path: tree.file_path(id).display().to_string(),
                alloc: file.alloc,
                logical: file.logical,
            }
        })
        .collect();
    let unreadable = tree.unreadable_count() as u64;
    MeasuredTree {
        root: root_node,
        top_files,
        unreadable,
        truncated,
        report,
    }
}

fn sort_children(node: &mut MeasuredNode) {
    node.children
        .sort_by(|a, b| b.alloc.cmp(&a.alloc).then_with(|| a.name.cmp(&b.name)));
    for child in &mut node.children {
        sort_children(child);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::walker::{FakeEnumerator, RawEntry};
    use std::path::PathBuf;

    fn fake() -> FakeEnumerator {
        let mut fake = FakeEnumerator::new();
        let r = PathBuf::from("r");
        fake.entry(&r, "a", RawEntry::dir())
            .entry(&r, "b", RawEntry::dir())
            .entry(r.join("a"), "deep", RawEntry::dir())
            .entry(
                r.join("a").join("deep"),
                "big.iso",
                RawEntry::file(5 << 20, 5 << 20),
            )
            .entry(r.join("b"), "small", RawEntry::file(4096, 100));
        fake
    }

    #[test]
    fn depth_limits_the_tree_and_sets_truncated() {
        let measured = measure_with(
            Arc::new(fake()),
            Path::new("r"),
            1,
            10,
            MeasureCaps {
                threads: Some(2),
                ..MeasureCaps::default()
            },
            &CancelToken::new(),
        )
        .unwrap();
        assert!(measured.truncated);
        assert_eq!(measured.root.alloc, (5 << 20) + 4096);
        let names: Vec<&str> = measured
            .root
            .children
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(names, ["a", "b"]);
        assert!(measured.root.children[0].children.is_empty());
        assert_eq!(measured.top_files.len(), 2);
        assert!(measured.top_files[0].display_path.ends_with("big.iso"));
    }

    #[test]
    fn top_files_include_files_below_the_default_notable_size() {
        let mut fake = FakeEnumerator::new();
        let r = PathBuf::from("r");
        fake.entry(&r, "big", RawEntry::file(64 * 1024, 64 * 1024))
            .entry(&r, "tiny", RawEntry::file(4096, 5));
        let measured = measure_with(
            Arc::new(fake),
            Path::new("r"),
            1,
            5,
            MeasureCaps {
                threads: Some(2),
                ..MeasureCaps::default()
            },
            &CancelToken::new(),
        )
        .unwrap();
        assert_eq!(measured.top_files.len(), 2);
        assert!(measured.top_files[0].display_path.ends_with("big"));
    }

    #[test]
    fn the_node_cap_bounds_the_answer() {
        let measured = measure_with(
            Arc::new(fake()),
            Path::new("r"),
            3,
            0,
            MeasureCaps {
                max_nodes: 2,
                threads: Some(2),
            },
            &CancelToken::new(),
        )
        .unwrap();
        assert!(measured.truncated);
        assert_eq!(measured.root.children.len(), 1);
        assert_eq!(measured.root.children[0].name, "a");
        assert!(measured.top_files.is_empty());
    }
}
