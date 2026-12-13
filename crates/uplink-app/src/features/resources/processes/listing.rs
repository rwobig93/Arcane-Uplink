//! What the process table shows: the fetched list narrowed by the filter and arranged flat or
//! as a tree.

use uplink_proto::resources::{ProcessSort, ProcessStats};

use super::columns::ProcessRow;
use super::sort::{filter_processes, sort_processes};
use super::tree::build_process_tree;
use crate::kit::table::{ExpandSet, TreeRows};

#[derive(Debug, Clone)]
pub struct Listing {
    pub all: Vec<ProcessStats>,
    pub search: String,
    pub sort: ProcessSort,
    pub tree_view: bool,
    pub expanded: ExpandSet,
}

impl Default for Listing {
    fn default() -> Self {
        Self {
            all: Vec::new(),
            search: String::new(),
            sort: ProcessSort::Cpu,
            tree_view: false,
            expanded: ExpandSet::default(),
        }
    }
}

impl Listing {
    /// The tree only makes sense for the whole list: a filter flattens it.
    pub fn tree_mode(&self) -> bool {
        self.tree_view && self.search.trim().is_empty()
    }

    /// Opens every branch of the current list.
    pub fn expand_all(&mut self) {
        let sorted = sort_processes(&self.all, self.sort);
        self.expanded.expand_all(&build_process_tree(&sorted));
    }

    pub fn rows(&self) -> Vec<ProcessRow> {
        if self.tree_mode() {
            let sorted = sort_processes(&self.all, self.sort);
            let tree = build_process_tree(&sorted);
            return TreeRows::flatten(&tree, &self.expanded)
                .into_iter()
                .map(|row| ProcessRow {
                    tree: row.info(),
                    stats: row.value.clone(),
                })
                .collect();
        }
        let filtered = filter_processes(&self.all, &self.search);
        sort_processes(&filtered, self.sort)
            .into_iter()
            .map(ProcessRow::flat)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::resources::processes::sort::tests::process;

    fn listing() -> Listing {
        Listing {
            all: vec![
                ProcessStats {
                    name: "init".into(),
                    cpu_pct: 1.0,
                    ..process(1)
                },
                ProcessStats {
                    name: "shell".into(),
                    cpu_pct: 5.0,
                    ppid: Some(1),
                    cpu_total_pct: None,
                    service: None,
                    ..process(2)
                },
                ProcessStats {
                    name: "editor".into(),
                    cpu_pct: 9.0,
                    ppid: Some(1),
                    cpu_total_pct: None,
                    service: None,
                    ..process(3)
                },
            ],
            ..Listing::default()
        }
    }

    fn pids(rows: &[ProcessRow]) -> Vec<u32> {
        rows.iter().map(|r| r.stats.pid).collect()
    }

    #[test]
    fn flat_rows_follow_the_selected_sort() {
        assert_eq!(pids(&listing().rows()), [3, 2, 1]);
    }

    #[test]
    fn flat_rows_are_filtered() {
        let mut l = listing();
        l.search = "shell".into();
        assert_eq!(pids(&l.rows()), [2]);
    }

    #[test]
    fn tree_rows_hide_collapsed_children() {
        let mut l = listing();
        l.tree_view = true;
        let rows = l.rows();
        assert_eq!(pids(&rows), [1]);
        assert!(rows[0].tree.has_children && !rows[0].tree.expanded);
    }

    #[test]
    fn expanded_tree_orders_siblings_by_the_sort() {
        let mut l = listing();
        l.tree_view = true;
        l.expand_all();
        let rows = l.rows();
        assert_eq!(pids(&rows), [1, 3, 2]);
        assert_eq!(rows[1].tree.depth, 1);
    }

    #[test]
    fn a_filter_leaves_tree_mode() {
        let mut l = listing();
        l.tree_view = true;
        l.search = "e".into();
        assert!(!l.tree_mode());
        assert!(l.rows().iter().all(|r| r.tree.depth == 0));
    }
}
