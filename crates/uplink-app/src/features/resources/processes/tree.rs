//! Parent/child hierarchy of the process list.

use std::collections::{HashMap, HashSet};

use uplink_proto::resources::ProcessStats;

use crate::kit::table::TreeNode;

#[derive(Clone, Copy, PartialEq)]
enum Mark {
    Visiting,
    Done,
}

/// Pids where walking up the `ppid` chain first re-enters a pid already being walked. The parent
/// link of each is cut when building the tree, so bad or racy sampler data (a pid recycled
/// mid-walk) never drops a process or recurses forever.
fn cycle_entries(processes: &[ProcessStats]) -> HashSet<u32> {
    let by_pid: HashMap<u32, &ProcessStats> = processes.iter().map(|p| (p.pid, p)).collect();
    let mut marks: HashMap<u32, Mark> = HashMap::new();
    let mut entries = HashSet::new();

    for start in processes {
        let mut path = Vec::new();
        let mut pid = start.pid;
        loop {
            match marks.get(&pid) {
                Some(Mark::Done) => break,
                Some(Mark::Visiting) => {
                    entries.insert(pid);
                    break;
                }
                None => {}
            }
            marks.insert(pid, Mark::Visiting);
            path.push(pid);
            match by_pid.get(&pid).and_then(|p| p.ppid) {
                Some(parent) if parent != pid && by_pid.contains_key(&parent) => pid = parent,
                _ => break,
            }
        }
        for visited in path {
            marks.insert(visited, Mark::Done);
        }
    }
    entries
}

type Children<'a> = HashMap<u32, Vec<&'a ProcessStats>>;

fn build(process: &ProcessStats, children: &Children<'_>) -> TreeNode<ProcessStats> {
    let nested = children
        .get(&process.pid)
        .map(|list| list.iter().map(|child| build(child, children)).collect())
        .unwrap_or_default();
    TreeNode::branch(u64::from(process.pid), process.clone(), nested)
}

/// Builds the tree from `ppid`. A process whose parent is unknown, outside the list (exited, or
/// cut by the request limit) or itself becomes a root, so nothing is dropped. Siblings keep the
/// order of `processes`; node keys are pids.
pub fn build_process_tree(processes: &[ProcessStats]) -> Vec<TreeNode<ProcessStats>> {
    let pids: HashSet<u32> = processes.iter().map(|p| p.pid).collect();
    let cycles = cycle_entries(processes);
    let mut children: Children<'_> = HashMap::new();
    let mut roots: Vec<&ProcessStats> = Vec::new();

    for process in processes {
        match process.ppid {
            Some(parent)
                if parent != process.pid
                    && pids.contains(&parent)
                    && !cycles.contains(&process.pid) =>
            {
                children.entry(parent).or_default().push(process);
            }
            _ => roots.push(process),
        }
    }

    roots.into_iter().map(|p| build(p, &children)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::resources::processes::sort::tests::process;
    use crate::kit::table::{ExpandSet, TreeRows};

    fn proc(pid: u32, name: &str, ppid: Option<u32>) -> ProcessStats {
        ProcessStats {
            name: name.into(),
            ppid,
            ..process(pid)
        }
    }

    fn flat(tree: &[TreeNode<ProcessStats>]) -> Vec<(u32, u16)> {
        let mut open = ExpandSet::default();
        open.expand_all(tree);
        TreeRows::flatten(tree, &open)
            .iter()
            .map(|r| (r.value.pid, r.depth))
            .collect()
    }

    fn sorted_pids(tree: &[TreeNode<ProcessStats>]) -> Vec<u32> {
        let mut pids: Vec<u32> = flat(tree).iter().map(|r| r.0).collect();
        pids.sort_unstable();
        pids
    }

    #[test]
    fn nests_children_under_their_parent() {
        let tree = build_process_tree(&[
            proc(1, "init", None),
            proc(2, "shell", Some(1)),
            proc(3, "child", Some(2)),
        ]);
        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0].value.name, "init");
        assert_eq!(tree[0].children[0].value.name, "shell");
        assert_eq!(tree[0].children[0].children[0].value.name, "child");
        assert_eq!(flat(&tree), [(1, 0), (2, 1), (3, 2)]);
    }

    #[test]
    fn missing_parent_is_a_root() {
        let tree = build_process_tree(&[proc(1, "a", None)]);
        assert_eq!(tree.len(), 1);
    }

    #[test]
    fn orphan_whose_parent_is_outside_the_list_is_kept_as_root() {
        let tree = build_process_tree(&[proc(2, "orphan", Some(99))]);
        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0].value.name, "orphan");
    }

    #[test]
    fn own_parent_is_a_root() {
        let tree = build_process_tree(&[proc(5, "self", Some(5))]);
        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0].value.pid, 5);
    }

    #[test]
    fn two_node_cycle_shows_both_once() {
        let tree = build_process_tree(&[proc(1, "a", Some(2)), proc(2, "b", Some(1))]);
        assert_eq!(sorted_pids(&tree), [1, 2]);
    }

    #[test]
    fn three_node_cycle_shows_all_once() {
        let tree = build_process_tree(&[
            proc(1, "a", Some(3)),
            proc(2, "b", Some(1)),
            proc(3, "c", Some(2)),
        ]);
        assert_eq!(sorted_pids(&tree), [1, 2, 3]);
    }

    #[test]
    fn supports_several_roots() {
        let tree = build_process_tree(&[
            proc(1, "root-a", None),
            proc(2, "root-b", None),
            proc(3, "child-of-a", Some(1)),
        ]);
        assert_eq!(tree.len(), 2);
    }

    #[test]
    fn flattening_puts_parents_before_children() {
        let tree = build_process_tree(&[
            proc(1, "root", None),
            proc(2, "child", Some(1)),
            proc(3, "grandchild", Some(2)),
        ]);
        assert_eq!(flat(&tree), [(1, 0), (2, 1), (3, 2)]);
    }

    #[test]
    fn siblings_keep_input_order() {
        let tree = build_process_tree(&[
            proc(1, "root", None),
            proc(9, "late", Some(1)),
            proc(4, "early", Some(1)),
        ]);
        assert_eq!(flat(&tree), [(1, 0), (9, 1), (4, 1)]);
    }
}
