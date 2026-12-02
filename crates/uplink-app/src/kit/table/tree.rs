use std::collections::HashSet;

/// Parent/children input for [`TreeRows::flatten`].
#[derive(Debug, Clone)]
pub struct TreeNode<T> {
    pub key: u64,
    pub value: T,
    pub children: Vec<TreeNode<T>>,
}

impl<T> TreeNode<T> {
    pub fn leaf(key: u64, value: T) -> Self {
        Self {
            key,
            value,
            children: Vec::new(),
        }
    }

    pub fn branch(key: u64, value: T, children: Vec<TreeNode<T>>) -> Self {
        Self {
            key,
            value,
            children,
        }
    }
}

/// Keys of the expanded nodes.
#[derive(Debug, Clone, Default)]
pub struct ExpandSet(HashSet<u64>);

impl ExpandSet {
    pub fn contains(&self, key: u64) -> bool {
        self.0.contains(&key)
    }

    pub fn toggle(&mut self, key: u64) {
        if !self.0.remove(&key) {
            self.0.insert(key);
        }
    }

    pub fn set(&mut self, key: u64, expanded: bool) {
        if expanded {
            self.0.insert(key);
        } else {
            self.0.remove(&key);
        }
    }

    pub fn expand_all<T>(&mut self, roots: &[TreeNode<T>]) {
        for node in roots {
            if !node.children.is_empty() {
                self.0.insert(node.key);
                self.expand_all(&node.children);
            }
        }
    }
}

/// Indent and chevron state the table needs to draw a tree row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TreeInfo {
    pub depth: u16,
    pub has_children: bool,
    pub expanded: bool,
}

/// One visible row of a flattened tree.
#[derive(Debug)]
pub struct TreeRow<'a, T> {
    pub key: u64,
    pub value: &'a T,
    pub depth: u16,
    pub has_children: bool,
    pub expanded: bool,
}

impl<T> TreeRow<'_, T> {
    pub fn info(&self) -> TreeInfo {
        TreeInfo {
            depth: self.depth,
            has_children: self.has_children,
            expanded: self.expanded,
        }
    }
}

pub struct TreeRows;

impl TreeRows {
    /// Depth-first flatten in the order given; descendants of collapsed nodes are omitted.
    /// Sort siblings before flattening - sorting the flat list would break the hierarchy.
    pub fn flatten<'a, T>(roots: &'a [TreeNode<T>], expanded: &ExpandSet) -> Vec<TreeRow<'a, T>> {
        let mut out = Vec::new();
        Self::walk(roots, 0, expanded, &mut out);
        out
    }

    fn walk<'a, T>(
        nodes: &'a [TreeNode<T>],
        depth: u16,
        expanded: &ExpandSet,
        out: &mut Vec<TreeRow<'a, T>>,
    ) {
        for node in nodes {
            let has_children = !node.children.is_empty();
            let open = has_children && expanded.contains(node.key);
            out.push(TreeRow {
                key: node.key,
                value: &node.value,
                depth,
                has_children,
                expanded: open,
            });
            if open {
                Self::walk(&node.children, depth + 1, expanded, out);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<TreeNode<&'static str>> {
        vec![
            TreeNode::branch(
                1,
                "a",
                vec![
                    TreeNode::branch(2, "a1", vec![TreeNode::leaf(3, "a1x")]),
                    TreeNode::leaf(4, "a2"),
                ],
            ),
            TreeNode::leaf(5, "b"),
        ]
    }

    fn names(rows: &[TreeRow<'_, &'static str>]) -> Vec<&'static str> {
        rows.iter().map(|r| *r.value).collect()
    }

    #[test]
    fn collapsed_parents_hide_descendants() {
        let tree = sample();
        let rows = TreeRows::flatten(&tree, &ExpandSet::default());
        assert_eq!(names(&rows), ["a", "b"]);
        assert!(rows[0].has_children && !rows[0].expanded);
    }

    #[test]
    fn expanded_parents_show_children_with_depth() {
        let tree = sample();
        let mut open = ExpandSet::default();
        open.toggle(1);
        let rows = TreeRows::flatten(&tree, &open);
        assert_eq!(names(&rows), ["a", "a1", "a2", "b"]);
        assert_eq!(rows[1].depth, 1);

        open.toggle(2);
        let rows = TreeRows::flatten(&tree, &open);
        assert_eq!(names(&rows), ["a", "a1", "a1x", "a2", "b"]);
        assert_eq!(rows[2].depth, 2);
    }

    #[test]
    fn collapsing_ancestor_hides_expanded_descendants() {
        let tree = sample();
        let mut open = ExpandSet::default();
        open.expand_all(&tree);
        open.set(1, false);
        let rows = TreeRows::flatten(&tree, &open);
        assert_eq!(names(&rows), ["a", "b"]);
    }
}
