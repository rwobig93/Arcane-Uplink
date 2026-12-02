//! Resolution of the curated and user-configurable system-file watch list
//! (`uplink_proto::events::SystemFileWatch`) into what the watcher registers
//! and filters. Owned by the system-file watcher; the contract types it
//! works with are in [`super::source`].
//!
//! Everything here is pure path logic (no watcher backend), so it is the
//! same on every OS and testable without one.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use uplink_proto::events::SystemFileWatch;
use uplink_proto::host_changes::FileChangeKind;

/// What a watch entry points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    /// A single file, watched through its parent directory so an atomic
    /// replace (write temp, rename over) is still seen.
    File,
    /// A directory; every entry under it is of interest.
    Dir,
    /// A user path whose type is decided when it is armed: a directory is
    /// watched recursively, a file through its parent.
    Auto,
}

/// Narrows a directory entry to some of what happens under it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    Any,
    /// Only files with this extension (case-insensitive). With
    /// `membership_only`, only appearing and disappearing files count, not
    /// content changes.
    Extension {
        ext: &'static str,
        membership_only: bool,
    },
}

impl Filter {
    fn accepts(self, path: &Path, change: FileChangeKind) -> bool {
        match self {
            Filter::Any => true,
            Filter::Extension {
                ext,
                membership_only,
            } => {
                let matches = path
                    .extension()
                    .is_some_and(|found| found.to_string_lossy().eq_ignore_ascii_case(ext));
                matches && !(membership_only && change == FileChangeKind::Modified)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchEntry {
    pub path: PathBuf,
    pub kind: EntryKind,
    pub filter: Filter,
}

impl WatchEntry {
    pub fn file(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            kind: EntryKind::File,
            filter: Filter::Any,
        }
    }

    pub fn dir(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            kind: EntryKind::Dir,
            filter: Filter::Any,
        }
    }

    pub fn auto(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            kind: EntryKind::Auto,
            filter: Filter::Any,
        }
    }

    pub fn with_filter(mut self, filter: Filter) -> Self {
        self.filter = filter;
        self
    }
}

/// A directory the backend has to watch to cover the entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registration {
    pub path: PathBuf,
    pub recursive: bool,
}

/// What a [`WatchList`] needs from the file system right now.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Registrations {
    pub wanted: Vec<Registration>,
    /// Entries that cannot be armed yet because they (or their parent) do
    /// not exist.
    pub missing: Vec<PathBuf>,
}

/// Replaces `%NAME%` references using `lookup`; `None` if one is unknown.
pub fn expand_env(template: &str, lookup: impl Fn(&str) -> Option<String>) -> Option<String> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let end = after.find('%')?;
        out.push_str(&lookup(&after[..end])?);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Some(out)
}

/// The fixed Windows list. An entry whose environment variable is unset is
/// left out.
pub fn windows_curated(lookup: impl Fn(&str) -> Option<String>) -> Vec<WatchEntry> {
    let expand = |template: &str| expand_env(template, &lookup).map(PathBuf::from);
    let mut entries = Vec::new();
    if let Some(path) = expand(r"%SystemRoot%\System32\drivers\etc\hosts") {
        entries.push(WatchEntry::file(path));
    }
    if let Some(path) = expand(r"%SystemRoot%\System32\drivers") {
        entries.push(WatchEntry::dir(path).with_filter(Filter::Extension {
            ext: "sys",
            membership_only: true,
        }));
    }
    if let Some(path) = expand(r"%SystemRoot%\System32\Tasks") {
        entries.push(WatchEntry::dir(path));
    }
    if let Some(path) = expand(r"%ProgramData%\Microsoft\Windows\Start Menu\Programs\StartUp") {
        entries.push(WatchEntry::dir(path));
    }
    entries
}

/// The fixed Linux list.
pub fn linux_curated() -> Vec<WatchEntry> {
    let files = [
        "/etc/passwd",
        "/etc/shadow",
        "/etc/group",
        "/etc/sudoers",
        "/etc/hosts",
        "/etc/ssh/sshd_config",
        "/etc/crontab",
        "/etc/ld.so.preload",
    ];
    let dirs = ["/etc/sudoers.d", "/etc/systemd/system", "/etc/cron.d"];
    files
        .into_iter()
        .map(WatchEntry::file)
        .chain(dirs.into_iter().map(WatchEntry::dir))
        .collect()
}

/// The fixed list of the OS this build runs on.
pub fn curated() -> Vec<WatchEntry> {
    if cfg!(windows) {
        windows_curated(|name| std::env::var(name).ok())
    } else {
        linux_curated()
    }
}

/// Whether paths compare case-insensitively on this OS.
pub fn native_case_insensitive() -> bool {
    cfg!(windows)
}

/// Compares paths as normalised strings: `/` separators, no trailing
/// separator, lowercase when the file system is case-insensitive.
#[derive(Debug, Clone, Copy)]
struct PathKey {
    case_insensitive: bool,
}

impl PathKey {
    fn of(self, path: &Path) -> String {
        self.normalise(&path.to_string_lossy())
    }

    fn normalise(self, text: &str) -> String {
        if !self.case_insensitive {
            return text.trim_end_matches('/').to_owned();
        }
        let text = text.replace('\\', "/");
        let text = text.strip_prefix("//?/").unwrap_or(&text);
        text.trim_end_matches('/').to_lowercase()
    }
}

/// `child` is strictly below `parent` (both already normalised).
fn is_within(parent: &str, child: &str) -> bool {
    child.len() > parent.len()
        && child.starts_with(parent)
        && child[parent.len()..].starts_with('/')
}

/// `*` matches any run of characters (separators included), `?` one
/// character.
fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0, 0);
    let mut backtrack: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            backtrack = Some((p, t));
            p += 1;
        } else if let Some((star, matched)) = backtrack {
            p = star + 1;
            t = matched + 1;
            backtrack = Some((star, matched + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

/// User ignore entries: a path (matches itself and everything under it) or
/// a `*`/`?` glob (matches the path or any parent of it).
#[derive(Debug, Clone)]
pub struct IgnoreRules {
    key: PathKey,
    exact: Vec<String>,
    globs: Vec<String>,
}

impl IgnoreRules {
    pub fn new(entries: &[String], case_insensitive: bool) -> Self {
        let key = PathKey { case_insensitive };
        let (globs, exact): (Vec<_>, Vec<_>) = entries
            .iter()
            .map(|entry| key.normalise(entry))
            .filter(|entry| !entry.is_empty())
            .partition(|entry| entry.contains(['*', '?']));
        Self { key, exact, globs }
    }

    pub fn matches(&self, path: &Path) -> bool {
        if self.exact.is_empty() && self.globs.is_empty() {
            return false;
        }
        let mut candidate = self.key.of(path);
        loop {
            if self.exact.contains(&candidate)
                || self.globs.iter().any(|glob| glob_match(glob, &candidate))
            {
                return true;
            }
            match candidate.rfind('/') {
                Some(cut) if cut > 0 => candidate.truncate(cut),
                _ => return false,
            }
        }
    }
}

/// The curated entries plus the user's, with the user's ignores applied to
/// both.
#[derive(Debug, Clone)]
pub struct WatchList {
    key: PathKey,
    entries: Vec<WatchEntry>,
    ignores: IgnoreRules,
}

impl WatchList {
    pub fn new(
        curated: Vec<WatchEntry>,
        settings: &SystemFileWatch,
        case_insensitive: bool,
    ) -> Self {
        let key = PathKey { case_insensitive };
        let mut entries = curated;
        for extra in &settings.extra_paths {
            let entry = WatchEntry::auto(extra);
            if !entries.iter().any(|known| known.path == entry.path) {
                entries.push(entry);
            }
        }
        Self {
            key,
            entries,
            ignores: IgnoreRules::new(&settings.ignore_paths, case_insensitive),
        }
    }

    pub fn entries(&self) -> &[WatchEntry] {
        &self.entries
    }

    /// The directories to watch for the entries as the file system is now.
    pub fn registrations(&self) -> Registrations {
        let mut wanted: BTreeMap<PathBuf, bool> = BTreeMap::new();
        let mut missing = Vec::new();
        let mut want = |path: PathBuf, recursive: bool| {
            let slot = wanted.entry(path).or_insert(false);
            *slot |= recursive;
        };
        for entry in &self.entries {
            let kind = match entry.kind {
                EntryKind::Auto => match std::fs::metadata(&entry.path) {
                    Ok(meta) if meta.is_dir() => EntryKind::Dir,
                    Ok(_) => EntryKind::File,
                    Err(_) => {
                        missing.push(entry.path.clone());
                        continue;
                    }
                },
                known => known,
            };
            match kind {
                EntryKind::Dir => {
                    if entry.path.is_dir() {
                        want(entry.path.clone(), entry.kind == EntryKind::Auto);
                    } else {
                        missing.push(entry.path.clone());
                    }
                }
                EntryKind::File | EntryKind::Auto => {
                    match entry.path.parent().filter(|parent| parent.is_dir()) {
                        Some(parent) => want(parent.to_path_buf(), false),
                        None => missing.push(entry.path.clone()),
                    }
                }
            }
        }
        Registrations {
            wanted: wanted
                .into_iter()
                .map(|(path, recursive)| Registration { path, recursive })
                .collect(),
            missing,
        }
    }

    /// Whether a change to `path` is one the list is interested in.
    pub fn accepts(&self, path: &Path, change: FileChangeKind) -> bool {
        if self.ignores.matches(path) {
            return false;
        }
        let target = self.key.of(path);
        self.entries.iter().any(|entry| {
            let entry_key = self.key.of(&entry.path);
            let hit = match entry.kind {
                EntryKind::File => target == entry_key,
                EntryKind::Dir => is_within(&entry_key, &target),
                EntryKind::Auto => target == entry_key || is_within(&entry_key, &target),
            };
            hit && entry.filter.accepts(path, change)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(extra: &[&str], ignore: &[&str]) -> SystemFileWatch {
        SystemFileWatch {
            extra_paths: extra.iter().map(|path| (*path).to_owned()).collect(),
            ignore_paths: ignore.iter().map(|path| (*path).to_owned()).collect(),
        }
    }

    fn env(name: &str) -> Option<String> {
        match name {
            "SystemRoot" => Some(r"C:\Windows".into()),
            "ProgramData" => Some(r"C:\ProgramData".into()),
            _ => None,
        }
    }

    #[test]
    fn env_references_are_expanded() {
        assert_eq!(
            expand_env(r"%SystemRoot%\System32\%SystemRoot%", env).as_deref(),
            Some(r"C:\Windows\System32\C:\Windows")
        );
        assert_eq!(expand_env("plain", env).as_deref(), Some("plain"));
        assert_eq!(expand_env(r"%Unknown%\x", env), None);
        assert_eq!(expand_env(r"%Unterminated", env), None);
    }

    #[test]
    fn the_windows_list_expands_and_skips_unset_variables() {
        let entries = windows_curated(env);
        assert_eq!(entries.len(), 4);
        assert_eq!(
            entries[0].path,
            PathBuf::from(r"C:\Windows\System32\drivers\etc\hosts")
        );
        assert!(
            windows_curated(|name| (name == "SystemRoot").then(|| r"C:\Windows".to_owned()))
                .iter()
                .all(|entry| entry.path.to_string_lossy().starts_with(r"C:\Windows"))
        );
    }

    #[test]
    fn windows_drivers_count_only_when_they_appear_or_disappear() {
        let list = WatchList::new(windows_curated(env), &SystemFileWatch::default(), true);
        let sys = Path::new(r"C:\Windows\System32\drivers\EVIL.SYS");
        assert!(list.accepts(sys, FileChangeKind::Created));
        assert!(list.accepts(sys, FileChangeKind::Removed));
        assert!(!list.accepts(sys, FileChangeKind::Modified));
        assert!(!list.accepts(
            Path::new(r"C:\Windows\System32\drivers\readme.txt"),
            FileChangeKind::Created
        ));
        assert!(list.accepts(
            Path::new(r"c:\windows\system32\drivers\etc\hosts"),
            FileChangeKind::Modified
        ));
        assert!(list.accepts(
            Path::new(r"C:\Windows\System32\Tasks\Microsoft\job"),
            FileChangeKind::Modified
        ));
    }

    #[test]
    fn the_linux_list_matches_files_exactly_and_dirs_by_content() {
        let list = WatchList::new(linux_curated(), &SystemFileWatch::default(), false);
        assert!(list.accepts(Path::new("/etc/passwd"), FileChangeKind::Modified));
        assert!(!list.accepts(Path::new("/etc/passwd-"), FileChangeKind::Modified));
        assert!(!list.accepts(Path::new("/etc/motd"), FileChangeKind::Modified));
        assert!(list.accepts(Path::new("/etc/cron.d/job"), FileChangeKind::Created));
        assert!(!list.accepts(Path::new("/etc/cron.d"), FileChangeKind::Modified));
        assert!(!list.accepts(Path::new("/etc/PASSWD"), FileChangeKind::Modified));
    }

    #[test]
    fn extra_paths_are_watched_and_ignores_apply_to_every_entry() {
        let list = WatchList::new(
            linux_curated(),
            &settings(&["/opt/app"], &["/etc/cron.d/skip", "/opt/app/cache"]),
            false,
        );
        assert!(list.accepts(Path::new("/opt/app/conf/a.toml"), FileChangeKind::Modified));
        assert!(list.accepts(Path::new("/opt/app"), FileChangeKind::Modified));
        assert!(!list.accepts(Path::new("/opt/app/cache/x"), FileChangeKind::Created));
        assert!(!list.accepts(Path::new("/opt/app/cache"), FileChangeKind::Created));
        assert!(list.accepts(Path::new("/opt/app/cached"), FileChangeKind::Created));
        assert!(!list.accepts(Path::new("/etc/cron.d/skip"), FileChangeKind::Created));
        assert!(list.accepts(Path::new("/etc/cron.d/keep"), FileChangeKind::Created));
    }

    #[test]
    fn ignore_globs_match_the_path_or_a_parent() {
        let rules = IgnoreRules::new(
            &[
                "/etc/*.bak".into(),
                "/var/log/app-?".into(),
                "/x/*/tmp".into(),
            ],
            false,
        );
        assert!(rules.matches(Path::new("/etc/hosts.bak")));
        assert!(rules.matches(Path::new("/etc/hosts.bak/inner")));
        assert!(!rules.matches(Path::new("/etc/hosts")));
        assert!(rules.matches(Path::new("/var/log/app-1")));
        assert!(!rules.matches(Path::new("/var/log/app-12")));
        assert!(rules.matches(Path::new("/x/a/b/tmp/file")));
    }

    #[test]
    fn windows_ignores_are_case_and_separator_insensitive() {
        let rules = IgnoreRules::new(&[r"C:\Windows\System32\Tasks\Noisy".into()], true);
        assert!(rules.matches(Path::new(r"c:\windows\system32\tasks\noisy\job")));
        assert!(rules.matches(Path::new("C:/Windows/System32/Tasks/NOISY")));
        assert!(!rules.matches(Path::new(r"C:\Windows\System32\Tasks\Noisy2")));
        let glob = IgnoreRules::new(&[r"C:\Users\*\AppData".into()], true);
        assert!(glob.matches(Path::new(r"c:\users\bob\appdata\x")));
    }

    #[test]
    fn registrations_cover_parents_of_files_and_report_missing_paths() {
        let root = std::env::temp_dir().join(format!("uplink-watch-list-{}", std::process::id()));
        let dir = root.join("dir");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("file");
        std::fs::write(&file, "x").unwrap();
        let absent_dir = root.join("absent");

        let list = WatchList::new(
            vec![
                WatchEntry::file(&file),
                WatchEntry::file(dir.join("not-yet")),
                WatchEntry::dir(&absent_dir),
            ],
            &SystemFileWatch {
                extra_paths: vec![
                    dir.to_string_lossy().into_owned(),
                    root.join("nowhere").to_string_lossy().into_owned(),
                ],
                ignore_paths: Vec::new(),
            },
            false,
        );
        let registrations = list.registrations();
        assert_eq!(
            registrations.wanted,
            vec![Registration {
                path: dir.clone(),
                recursive: true
            }]
        );
        assert_eq!(
            registrations.missing,
            vec![absent_dir, root.join("nowhere")]
        );
        std::fs::remove_dir_all(&root).unwrap();
    }
}
