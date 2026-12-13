//! Facts for attributing disk space: well-known locations (caches, temp,
//! logs, component stores) with a safety note, the folders services use,
//! and which Linux package owns a file. The join against a scan and the
//! installed-app inventory lives in the app.

pub mod known;
pub mod owners_linux;
pub mod runtime;
pub mod services;
#[cfg(target_os = "linux")]
mod services_linux;
#[cfg(windows)]
mod services_windows;

pub use known::{KnownLocation, KnownLocations, PathEnv};
pub use owners_linux::{PackageDb, PackageOwners, UsrMerge};
pub use runtime::{RunState, ServiceRuntime};
pub use services::{ServiceKind, ServiceLocation, ServiceLocations};

use std::collections::HashMap;

/// What a well-known location holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Category {
    Cache,
    BrowserCache,
    DeveloperCache,
    Temp,
    Logs,
    CrashDumps,
    Trash,
    UpdateCache,
    ComponentStore,
    SystemReserved,
    ContainersAndVms,
    Downloads,
    AppData,
    PackageCache,
}

impl Category {
    pub fn label(self) -> &'static str {
        match self {
            Category::Cache => "Caches",
            Category::BrowserCache => "Browser caches",
            Category::DeveloperCache => "Developer caches",
            Category::Temp => "Temporary files",
            Category::Logs => "Logs",
            Category::CrashDumps => "Crash dumps",
            Category::Trash => "Recycle Bin and Trash",
            Category::UpdateCache => "Update caches",
            Category::ComponentStore => "Windows component store",
            Category::SystemReserved => "Reserved by the system",
            Category::ContainersAndVms => "Containers and virtual machines",
            Category::Downloads => "Downloads",
            Category::AppData => "App data",
            Category::PackageCache => "Package caches",
        }
    }
}

/// Whether the contents can go, and how.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Safety {
    /// The owner recreates the contents; deleting is safe when nothing is
    /// using them.
    SafeToClear,
    /// Use the named tool rather than deleting files; `command` is the
    /// command line to suggest, when there is one.
    UseTool { command: Option<&'static str> },
    /// Owned by the operating system; never delete by hand.
    ManagedBySystem,
    /// The user's own files; only they can decide.
    Personal,
}

/// How paths split into segments and compare on this platform's rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathStyle {
    /// `\` or `/` separators, case-insensitive.
    Windows,
    /// `/` separators, case-sensitive.
    Unix,
}

impl PathStyle {
    pub const fn native() -> Self {
        if cfg!(windows) {
            PathStyle::Windows
        } else {
            PathStyle::Unix
        }
    }

    /// Non-empty segments; a Windows drive (`C:`) is the first segment and a
    /// `\\?\` prefix is dropped.
    pub fn segments(self, path: &str) -> Vec<String> {
        let path = match self {
            PathStyle::Windows => path.strip_prefix(r"\\?\").unwrap_or(path),
            PathStyle::Unix => path,
        };
        let split: Box<dyn Iterator<Item = &str>> = match self {
            PathStyle::Windows => Box::new(path.split(['\\', '/'])),
            PathStyle::Unix => Box::new(path.split('/')),
        };
        split
            .filter(|segment| !segment.is_empty() && *segment != ".")
            .map(|segment| self.fold(segment))
            .collect()
    }

    /// The form a segment is compared in.
    pub fn fold(self, segment: &str) -> String {
        match self {
            PathStyle::Windows => segment.to_lowercase(),
            PathStyle::Unix => segment.to_string(),
        }
    }
}

const WILDCARD: &str = "*";

/// Paths stored by segment, walked one segment at a time so a scan tree is
/// matched top-down with one lookup per folder. A `*` segment matches any one
/// segment.
#[derive(Debug, Clone)]
pub struct PathTrie<T> {
    style: PathStyle,
    edges: HashMap<(u32, String), u32>,
    wildcard: HashMap<u32, u32>,
    values: Vec<Option<T>>,
}

/// The trie nodes a path prefix has reached; empty once nothing can match.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrieCursor(Vec<u32>);

impl TrieCursor {
    pub fn is_dead(&self) -> bool {
        self.0.is_empty()
    }
}

impl<T> PathTrie<T> {
    pub fn new(style: PathStyle) -> Self {
        Self {
            style,
            edges: HashMap::new(),
            wildcard: HashMap::new(),
            values: vec![None],
        }
    }

    pub fn style(&self) -> PathStyle {
        self.style
    }

    pub fn is_empty(&self) -> bool {
        self.values.iter().all(Option::is_none)
    }

    /// Stores `value` at `path`, replacing an earlier value for the same path.
    pub fn insert(&mut self, path: &str, value: T) {
        let mut node = 0u32;
        for segment in self.style.segments(path) {
            let next = self.values.len() as u32;
            let child = if segment == WILDCARD {
                *self.wildcard.entry(node).or_insert(next)
            } else {
                *self.edges.entry((node, segment)).or_insert(next)
            };
            if child == next {
                self.values.push(None);
            }
            node = child;
        }
        self.values[node as usize] = Some(value);
    }

    pub fn root(&self) -> TrieCursor {
        TrieCursor(vec![0])
    }

    /// Moves every live node across one segment (`folded` with
    /// [`PathStyle::fold`]).
    pub fn step(&self, cursor: &TrieCursor, folded: &str) -> TrieCursor {
        let mut next = Vec::new();
        for &node in &cursor.0 {
            if let Some(&child) = self.edges.get(&(node, folded.to_string())) {
                next.push(child);
            }
            if let Some(&child) = self.wildcard.get(&node) {
                next.push(child);
            }
        }
        TrieCursor(next)
    }

    /// Walks a whole path from the root.
    pub fn walk(&self, path: &str) -> TrieCursor {
        let mut cursor = self.root();
        for segment in self.style.segments(path) {
            if cursor.is_dead() {
                break;
            }
            cursor = self.step(&cursor, &segment);
        }
        cursor
    }

    /// The value stored exactly where the cursor stands; with several (from
    /// wildcards) the first inserted path wins.
    pub fn value(&self, cursor: &TrieCursor) -> Option<&T> {
        cursor
            .0
            .iter()
            .filter_map(|&node| {
                self.values[node as usize]
                    .as_ref()
                    .map(|value| (node, value))
            })
            .min_by_key(|(node, _)| *node)
            .map(|(_, value)| value)
    }

    /// The value of the longest stored prefix of `path`.
    pub fn longest_prefix(&self, path: &str) -> Option<&T> {
        let mut cursor = self.root();
        let mut best = self.value(&cursor);
        for segment in self.style.segments(path) {
            cursor = self.step(&cursor, &segment);
            if cursor.is_dead() {
                break;
            }
            if let Some(value) = self.value(&cursor) {
                best = Some(value);
            }
        }
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_paths_fold_case_and_drop_the_verbatim_prefix() {
        let style = PathStyle::Windows;
        assert_eq!(
            style.segments(r"\\?\C:\Program Files\App"),
            ["c:", "program files", "app"]
        );
        assert_eq!(PathStyle::Unix.segments("/var/Log/"), ["var", "Log"]);
    }

    #[test]
    fn longest_prefix_wins_and_wildcards_match_one_segment() {
        let mut trie = PathTrie::new(PathStyle::Windows);
        trie.insert(r"C:\Program Files", "pf");
        trie.insert(r"C:\Program Files\App", "app");
        trie.insert(r"C:\Users\*\AppData", "appdata");
        assert_eq!(
            trie.longest_prefix(r"c:\program files\APP\bin"),
            Some(&"app")
        );
        assert_eq!(trie.longest_prefix(r"C:\Program Files\Other"), Some(&"pf"));
        assert_eq!(
            trie.longest_prefix(r"C:\Users\me\AppData\x"),
            Some(&"appdata")
        );
        assert_eq!(trie.longest_prefix(r"C:\Users\me\deep\AppData"), None);
        assert_eq!(trie.longest_prefix(r"D:\"), None);
    }

    #[test]
    fn unix_paths_are_case_sensitive() {
        let mut trie = PathTrie::new(PathStyle::Unix);
        trie.insert("/var/log", 1);
        assert_eq!(trie.longest_prefix("/var/log/journal"), Some(&1));
        assert_eq!(trie.longest_prefix("/var/Log/journal"), None);
    }
}
