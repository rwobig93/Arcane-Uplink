//! The filter above the explorer: a text query over folder paths and notable file names, plus a
//! category and a "files over 1 GB" chip. Pure and blocking; the explorer runs it on a blocking
//! task and ignores answers for a tree that has changed since.

use std::collections::HashSet;

use uplink_osops::attribution::Category;
use uplink_osops::scan::model::units_display;
use uplink_osops::scan::{DirFlags, DirId, FileId, ScanTree};

use super::super::attribution::Attribution;

/// Most matching folders kept; more are cut and the explorer says so.
pub const MAX_MATCHES: usize = 5_000;
/// Most files listed in the Largest files view.
pub const FILE_LIMIT: usize = 500;
/// The "Files over 1 GB" chip.
pub const LARGE_FILE: u64 = 1 << 30;

pub const CAP_NOTE: &str = "Showing the first 5,000 matches";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SearchRequest {
    pub query: String,
    pub category: Option<Category>,
    pub large_only: bool,
    /// Lowercase extension; empty means files without one.
    pub ext: Option<String>,
    /// Files are looked for below this folder (the whole scan when `None`).
    pub focus: Option<DirId>,
}

impl SearchRequest {
    pub fn is_active(&self) -> bool {
        !self.query.trim().is_empty()
            || self.category.is_some()
            || self.large_only
            || self.ext.is_some()
    }

    /// Whether the folder filter is active (the file type applies to files only).
    pub fn filters_folders(&self) -> bool {
        !self.query.trim().is_empty() || self.category.is_some() || self.large_only
    }

    fn terms(&self) -> Vec<String> {
        self.query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchOutcome {
    /// Folders that match (the topmost one where a whole subtree would).
    pub matched: HashSet<DirId>,
    /// Folders above a match, shown dimmed so the match has its place.
    pub ancestors: HashSet<DirId>,
    /// More folders matched than [`MAX_MATCHES`].
    pub capped: bool,
    /// The largest matching files, largest first.
    pub files: Vec<FileId>,
}

impl SearchOutcome {
    /// Whether a folder is on the way to, or is, a match.
    pub fn shows(&self, id: DirId) -> bool {
        self.matched.contains(&id) || self.ancestors.contains(&id)
    }
}

/// Runs the search over the whole tree. Blocking.
pub fn run(
    tree: &ScanTree,
    attribution: Option<&Attribution>,
    request: &SearchRequest,
) -> SearchOutcome {
    let mut outcome = SearchOutcome::default();
    if !request.is_active() {
        return outcome;
    }
    if request.filters_folders() {
        match_folders(tree, attribution, request, &mut outcome);
    }
    outcome.files = match_files(tree, attribution, request);
    outcome
}

struct Frame {
    id: DirId,
    /// Length of the path before this folder's name was added.
    path_len: usize,
    parent_matched: bool,
}

fn contains_all(haystack: &str, terms: &[String]) -> bool {
    terms.iter().all(|term| haystack.contains(term))
}

fn match_folders(
    tree: &ScanTree,
    attribution: Option<&Attribution>,
    request: &SearchRequest,
    outcome: &mut SearchOutcome,
) {
    let terms = request.terms();
    let sep = std::path::MAIN_SEPARATOR;
    let mut path = String::new();
    let mut stack: Vec<Frame> = tree
        .root_ids()
        .into_iter()
        .rev()
        .map(|id| Frame {
            id,
            path_len: 0,
            parent_matched: false,
        })
        .collect();
    // Frames pop in depth-first order, so truncating to the frame's own start restores its
    // parent's path before the name is appended.
    while let Some(frame) = stack.pop() {
        let node = tree.node(frame.id);
        if node.flags.contains(DirFlags::REMOVED) {
            continue;
        }
        path.truncate(frame.path_len);
        if !path.is_empty() && !path.ends_with(sep) {
            path.push(sep);
        }
        path.push_str(&units_display(tree.name(frame.id)).to_lowercase());

        let mut matched = false;
        if !node
            .flags
            .intersects(DirFlags::SYSTEM_METADATA | DirFlags::UNPLACED)
        {
            matched = folder_matches(tree, attribution, request, &terms, frame.id, &path);
            if matched && !frame.parent_matched {
                if outcome.matched.len() >= MAX_MATCHES {
                    outcome.capped = true;
                    return;
                }
                outcome.matched.insert(frame.id);
                let mut above = node.parent();
                while let Some(parent) = above {
                    if !outcome.ancestors.insert(parent) {
                        break;
                    }
                    above = tree.node(parent).parent();
                }
            }
        }
        let carried = matched && (!terms.is_empty() || request.category.is_some());
        let len = path.len();
        for child in tree.children(frame.id).into_iter().rev() {
            stack.push(Frame {
                id: child,
                path_len: len,
                parent_matched: frame.parent_matched || carried,
            });
        }
    }
    // A match is shown, not dimmed.
    for id in &outcome.matched {
        outcome.ancestors.remove(id);
    }
}

fn folder_matches(
    tree: &ScanTree,
    attribution: Option<&Attribution>,
    request: &SearchRequest,
    terms: &[String],
    id: DirId,
    path: &str,
) -> bool {
    if request.large_only
        && !tree
            .files_in(id)
            .first()
            .is_some_and(|file| tree.file(*file).size(tree.size_mode()) >= LARGE_FILE)
    {
        return false;
    }
    if let Some(category) = request.category {
        let known = attribution.and_then(|a| a.for_dir(id).known);
        if known.map(|k| k.category) != Some(category) {
            return false;
        }
    }
    if terms.is_empty() || contains_all(path, terms) {
        return true;
    }
    // Notable file names count too: a folder holding a matching file is a match.
    let sep = std::path::MAIN_SEPARATOR;
    tree.files_in(id).into_iter().any(|file| {
        let name = units_display(tree.file_name(file)).to_lowercase();
        contains_all(&format!("{path}{sep}{name}"), terms)
    })
}

fn match_files(
    tree: &ScanTree,
    attribution: Option<&Attribution>,
    request: &SearchRequest,
) -> Vec<FileId> {
    let terms = request.terms();
    let mode = tree.size_mode();
    let mut found = Vec::new();
    for id in tree.largest_files(tree.file_count(), request.focus) {
        if found.len() >= FILE_LIMIT {
            break;
        }
        if request.large_only && tree.file(id).size(mode) < LARGE_FILE {
            continue;
        }
        if request
            .ext
            .as_deref()
            .is_some_and(|ext| tree.file_ext(id) != ext)
        {
            continue;
        }
        if let Some(category) = request.category {
            let known = attribution.and_then(|a| a.for_file(id, tree).known);
            if known.map(|k| k.category) != Some(category) {
                continue;
            }
        }
        if !terms.is_empty() {
            let path = tree.file_path(id).to_string_lossy().to_lowercase();
            if !contains_all(&path, &terms) {
                continue;
            }
        }
        found.push(id);
    }
    found
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use uplink_osops::scan::model::units_from_str;
    use uplink_osops::scan::{BuildLimits, FileFlags, ScanTreeBuilder};

    use super::*;

    fn add(builder: &mut ScanTreeBuilder, parent: DirId, name: &str) -> DirId {
        builder.add_dir(parent, &units_from_str(name), DirFlags::empty())
    }

    /// root/Google/Chrome/User Data/Default/Cache/{f_0 (3 GiB)}, root/Other/cache.
    fn chrome() -> (ScanTree, DirId, DirId) {
        let mut builder = ScanTreeBuilder::new(BuildLimits::default());
        let root = builder.add_root(Path::new("/data"), "v");
        let google = add(&mut builder, root, "Google");
        let chrome = add(&mut builder, google, "Chrome");
        let data = add(&mut builder, chrome, "User Data");
        let default = add(&mut builder, data, "Default");
        let cache = add(&mut builder, default, "Cache");
        builder.add_file(
            cache,
            &units_from_str("f_0"),
            3 << 30,
            3 << 30,
            FileFlags::empty(),
        );
        let other = add(&mut builder, root, "Other");
        add(&mut builder, other, "cache");
        (builder.finish(), cache, default)
    }

    fn request(query: &str) -> SearchRequest {
        SearchRequest {
            query: query.into(),
            ..SearchRequest::default()
        }
    }

    #[test]
    fn every_term_must_appear_in_the_path_and_ancestors_are_kept() {
        let (tree, cache, default) = chrome();
        let outcome = run(&tree, None, &request("cache chrome"));
        assert_eq!(outcome.matched, HashSet::from([cache]));
        assert!(outcome.ancestors.contains(&default));
        assert!(outcome.ancestors.contains(&tree.root_ids()[0]));
        assert!(!outcome.capped);
    }

    #[test]
    fn a_matching_subtree_is_listed_by_its_top_folder_only() {
        let (tree, _, _) = chrome();
        let outcome = run(&tree, None, &request("chrome"));
        assert_eq!(outcome.matched.len(), 1);
        let top = *outcome.matched.iter().next().unwrap();
        assert_eq!(tree.display_name(top), "Chrome");
    }

    #[test]
    fn a_notable_file_name_matches_its_folder() {
        let (tree, cache, _) = chrome();
        let outcome = run(&tree, None, &request("f_0"));
        assert_eq!(outcome.matched, HashSet::from([cache]));
        assert_eq!(outcome.files.len(), 1);
    }

    #[test]
    fn the_large_file_chip_keeps_folders_and_files_over_one_gib() {
        let (tree, cache, _) = chrome();
        let outcome = run(
            &tree,
            None,
            &SearchRequest {
                large_only: true,
                ..SearchRequest::default()
            },
        );
        assert_eq!(outcome.matched, HashSet::from([cache]));
        assert_eq!(outcome.files.len(), 1);
    }

    #[test]
    fn an_inactive_request_matches_nothing() {
        let (tree, _, _) = chrome();
        assert_eq!(run(&tree, None, &request("  ")), SearchOutcome::default());
    }

    #[test]
    fn matches_stop_at_the_cap_and_say_so() {
        let mut builder = ScanTreeBuilder::new(BuildLimits::default());
        let root = builder.add_root(Path::new("/data"), "v");
        for index in 0..MAX_MATCHES + 10 {
            add(&mut builder, root, &format!("hit{index}"));
        }
        let tree = builder.finish();
        let outcome = run(&tree, None, &request("hit"));
        assert_eq!(outcome.matched.len(), MAX_MATCHES);
        assert!(outcome.capped);
    }
}
