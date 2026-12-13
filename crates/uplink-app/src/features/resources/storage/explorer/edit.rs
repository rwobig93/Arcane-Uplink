//! Finding the nodes of a scan tree that an action touched, and applying what it did, without
//! scanning again.

use uplink_osops::scan::{DirId, NodeRef, ScanTree};

/// Path components for comparing paths: separators of both kinds are equal, empty parts are
/// dropped, and case is ignored where the file system ignores it.
fn components(path: &str, ignore_case: bool) -> Vec<String> {
    path.split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            if ignore_case {
                part.to_lowercase()
            } else {
                part.to_owned()
            }
        })
        .collect()
}

/// The folder or notable file at `path`, when the scan has it.
pub fn locate(tree: &ScanTree, path: &str, ignore_case: bool) -> Option<NodeRef> {
    let wanted = components(path, ignore_case);
    let (root, depth) = tree
        .root_ids()
        .into_iter()
        .filter_map(|root| {
            let own = components(&tree.path(root).to_string_lossy(), ignore_case);
            wanted.starts_with(&own).then_some((root, own.len()))
        })
        .max_by_key(|(_, depth)| *depth)?;
    let rest = &wanted[depth..];
    let mut current = root;
    for (index, part) in rest.iter().enumerate() {
        let found = tree.children(current).into_iter().find(|child| {
            let name = tree.display_name(*child);
            let name = if ignore_case {
                name.to_lowercase()
            } else {
                name
            };
            name == *part
        });
        match found {
            Some(child) => current = child,
            None if index + 1 == rest.len() => {
                return tree.files_in(current).into_iter().find_map(|file| {
                    let name = tree.file_display_name(file);
                    let name = if ignore_case {
                        name.to_lowercase()
                    } else {
                        name
                    };
                    (name == *part).then_some(NodeRef::File(file))
                });
            }
            None => return None,
        }
    }
    Some(NodeRef::Dir(current))
}

/// Whether `path` lies at or below `ancestor`.
pub fn is_within(path: &str, ancestor: &str, ignore_case: bool) -> bool {
    components(path, ignore_case).starts_with(&components(ancestor, ignore_case))
}

/// What a finished delete changed in the tree.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DeleteEffect {
    /// Nodes removed from the tree.
    pub removed: usize,
    /// Folders that were only partly deleted; their sizes are no longer known without a rescan.
    pub rescan: Vec<DirId>,
}

/// Removes the deleted `targets` from `tree`. A target with a failure below it was only partly
/// deleted: it stays and is reported for a rescan instead. Files too small to be kept by name
/// cannot be found and are left out of the count.
pub fn apply_delete(
    tree: &mut ScanTree,
    targets: &[String],
    failed: &[String],
    ignore_case: bool,
) -> DeleteEffect {
    let mut effect = DeleteEffect::default();
    for target in targets {
        let Some(node) = locate(tree, target, ignore_case) else {
            continue;
        };
        let partial = failed
            .iter()
            .any(|path| is_within(path, target, ignore_case));
        match (partial, node) {
            (true, NodeRef::Dir(id)) => effect.rescan.push(id),
            (true, NodeRef::File(_)) => {}
            (false, node) => {
                tree.subtract(node);
                effect.removed += 1;
            }
        }
    }
    effect
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use uplink_osops::scan::model::units_from_str;
    use uplink_osops::scan::{BuildLimits, DirFlags, FileFlags, ScanTreeBuilder};

    use super::*;

    /// C:\ { Users\me\cache (3 files, 300), Users\me\notes.txt (50), Temp (700) }
    fn tree() -> ScanTree {
        let mut builder = ScanTreeBuilder::new(BuildLimits {
            notable_file_min: 1,
            ..BuildLimits::default()
        });
        let root = builder.add_root(Path::new(r"C:\"), "v");
        let users = builder.add_dir(root, &units_from_str("Users"), DirFlags::empty());
        let me = builder.add_dir(users, &units_from_str("me"), DirFlags::empty());
        let cache = builder.add_dir(me, &units_from_str("cache"), DirFlags::empty());
        let temp = builder.add_dir(root, &units_from_str("Temp"), DirFlags::empty());
        for (dir, name, size) in [
            (cache, "a.bin", 100),
            (cache, "b.bin", 100),
            (cache, "c.bin", 100),
            (me, "notes.txt", 50),
            (temp, "big.tmp", 700),
        ] {
            builder.add_file(dir, &units_from_str(name), size, size, FileFlags::empty());
        }
        builder.finish()
    }

    #[test]
    fn a_path_finds_its_folder_or_file_whatever_the_case_and_separator() {
        let tree = tree();
        let dir = locate(&tree, r"c:/users\ME\Cache", true).unwrap();
        assert!(matches!(dir, NodeRef::Dir(id) if tree.display_name(id) == "cache"));
        let file = locate(&tree, r"C:\Users\me\notes.txt", true).unwrap();
        assert!(matches!(file, NodeRef::File(_)));
        assert!(locate(&tree, r"C:\Users\other", true).is_none());
        assert!(locate(&tree, r"D:\Users", true).is_none());
        assert!(locate(&tree, r"c:\users\me\CACHE", false).is_none());
    }

    #[test]
    fn deleting_a_folder_lowers_every_ancestor_and_the_total() {
        let mut tree = tree();
        let before = tree.totals().alloc;
        let effect = apply_delete(&mut tree, &[r"C:\Users\me\cache".into()], &[], true);
        assert_eq!(effect.removed, 1);
        assert_eq!(tree.totals().alloc, before - 300);
        let me = locate(&tree, r"C:\Users\me", true).unwrap();
        let NodeRef::Dir(me) = me else { panic!("dir") };
        assert_eq!(tree.node(me).alloc, 50);
        assert!(locate(&tree, r"C:\Users\me\cache", true).is_none());
    }

    #[test]
    fn a_partly_deleted_folder_stays_and_is_reported_for_a_rescan() {
        let mut tree = tree();
        let before = tree.totals().alloc;
        let effect = apply_delete(
            &mut tree,
            &[r"C:\Temp".into()],
            &[r"C:\Temp\big.tmp".into()],
            true,
        );
        assert_eq!(effect.removed, 0);
        assert_eq!(effect.rescan.len(), 1);
        assert_eq!(tree.totals().alloc, before);
    }

    #[test]
    fn deleting_a_file_lowers_its_folder() {
        let mut tree = tree();
        apply_delete(&mut tree, &[r"C:\Users\me\notes.txt".into()], &[], true);
        let NodeRef::Dir(me) = locate(&tree, r"C:\Users\me", true).unwrap() else {
            panic!("dir")
        };
        assert_eq!(tree.node(me).alloc, 300);
    }
}
