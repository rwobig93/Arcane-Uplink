//! Resolution of the curated and user-configurable system-file watch list
//! (`uplink_proto::events::SystemFileWatch`) into what the watcher registers
//! and filters. Owned by the system-file watcher; the contract types it
//! works with are in [`super::source`].
//!
//! Everything here is pure path logic (no watcher backend), so it is the
//! same on every OS and testable without one.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use uplink_proto::events::{PathProblem, PathStyle, SystemFileWatch};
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
    /// User entries that are never armed as the file system is now (see
    /// [`UserPathGuard`]).
    pub refused: Vec<(PathBuf, Refusal)>,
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

/// Reads where a symbolic link or junction points, without following it.
pub trait LinkProbe {
    /// `Ok(None)` when `path` is not a link; an `io::ErrorKind::NotFound`
    /// error when it does not exist.
    fn link_target(&self, path: &Path) -> io::Result<Option<PathBuf>>;
}

/// [`LinkProbe`] over the real file system. `symlink_metadata` opens the
/// final component without following it, and [`UserPathGuard`] asks about
/// each prefix in order, so no unchecked link is ever traversed.
#[derive(Debug, Clone, Copy, Default)]
pub struct FsLinks;

impl LinkProbe for FsLinks {
    fn link_target(&self, path: &Path) -> io::Result<Option<PathBuf>> {
        // Windows reports symlinks and junctions (name-surrogate reparse
        // points) here; `read_link` fails for other surrogate kinds, which
        // the guard refuses.
        if std::fs::symlink_metadata(path)?.file_type().is_symlink() {
            std::fs::read_link(path).map(Some)
        } else {
            Ok(None)
        }
    }
}

/// Why a user watch path is not armed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The entry itself fails the settings rules ([`PathStyle::problem`]).
    Invalid(PathProblem),
    /// A link on the way to it points somewhere those rules refuse.
    LinkTarget(PathProblem),
    /// More than [`UserPathGuard::MAX_LINKS`] links to follow.
    TooManyLinks,
    /// A link (or a prefix of the path) could not be read.
    Unreadable,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::Invalid(problem) => write!(f, "the path {problem}"),
            Refusal::LinkTarget(problem) => {
                write!(f, "a link on the path leads to a path that {problem}")
            }
            Refusal::TooManyLinks => f.write_str("the path goes through too many links"),
            Refusal::Unreadable => f.write_str("a link on the path could not be read"),
        }
    }
}

/// Decides whether a user-supplied path may be opened by the privileged
/// watcher. The path must pass the same rules as `SetSettings`, and so must
/// every link or junction it goes through once resolved: a link to a UNC
/// share would otherwise make the agent authenticate to that host when it
/// arms the watch. Links are resolved one prefix at a time without being
/// followed; a target that is rooted but has no drive (possibly an NT path
/// such as `\Device\Mup\...`) is refused rather than guessed at.
///
/// The file system can change between this check and arming; that window
/// is bounded because only an elevated administrator can choose the paths.
pub struct UserPathGuard<'a, P: LinkProbe> {
    style: PathStyle,
    probe: &'a P,
}

impl<'a, P: LinkProbe> UserPathGuard<'a, P> {
    pub const MAX_LINKS: usize = 16;

    pub fn new(style: PathStyle, probe: &'a P) -> Self {
        Self { style, probe }
    }

    pub fn check(&self, path: &Path) -> Result<(), Refusal> {
        let text = path.to_string_lossy();
        if let Some(problem) = self.style.problem(&text) {
            return Err(Refusal::Invalid(problem));
        }
        let mut pending = self.split(&text);
        for _ in 0..Self::MAX_LINKS {
            let Some((index, target)) = self.first_link(&pending)? else {
                return Ok(());
            };
            pending = self.resolve(&pending, index, &target)?;
        }
        Err(Refusal::TooManyLinks)
    }

    /// Splits an already validated path into its root (the drive, `C:`, or
    /// `""` for Unix) and its non-empty components.
    fn split(&self, text: &str) -> SplitPath {
        let windows = self.style == PathStyle::Windows;
        let root = if windows { &text[..2] } else { "" };
        let parts = text
            .split(|c: char| c == '/' || (windows && c == '\\'))
            .skip(usize::from(windows))
            .filter(|part| !part.is_empty())
            .map(str::to_owned)
            .collect();
        SplitPath {
            root: root.to_owned(),
            parts,
        }
    }

    fn join(&self, root: &str, parts: &[String]) -> String {
        let separator = if self.style == PathStyle::Windows {
            "\\"
        } else {
            "/"
        };
        format!("{root}{separator}{}", parts.join(separator))
    }

    /// The first prefix of `path` that is a link, as `(component index,
    /// target)`. A prefix that does not exist ends the walk: there is
    /// nothing further to traverse and arming reports the path as missing.
    fn first_link(&self, path: &SplitPath) -> Result<Option<(usize, String)>, Refusal> {
        for index in 0..path.parts.len() {
            let prefix = self.join(&path.root, &path.parts[..=index]);
            match self.probe.link_target(Path::new(&prefix)) {
                Ok(None) => {}
                Ok(Some(target)) => {
                    return Ok(Some((index, target.to_string_lossy().into_owned())))
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(_) => return Err(Refusal::Unreadable),
            }
        }
        Ok(None)
    }

    /// `path` with the link at `index` replaced by `target`, checked against
    /// the settings rules.
    fn resolve(&self, path: &SplitPath, index: usize, target: &str) -> Result<SplitPath, Refusal> {
        let windows = self.style == PathStyle::Windows;
        let target = match target.strip_prefix(r"\\?\") {
            Some(local) if windows && self.style.is_absolute(local) => local,
            _ => target,
        };
        let is_separator = |c: char| c == '/' || (windows && c == '\\');
        let rest = &path.parts[index + 1..];
        let mut resolved = if self.style.is_absolute(target) {
            self.split(target)
        } else if target.starts_with(is_separator) || (windows && target.contains(':')) {
            // Rooted without a drive, drive-relative or a namespace path.
            let problem = self
                .style
                .problem(target)
                .unwrap_or(PathProblem::NotAbsolute);
            return Err(Refusal::LinkTarget(problem));
        } else {
            // Relative to the link's directory, which this walk has already
            // found free of links, so leading `..` can be applied lexically.
            let mut parts: Vec<String> = path.parts[..index].to_vec();
            let mut pieces = target
                .split(is_separator)
                .filter(|piece| !piece.is_empty())
                .peekable();
            while let Some(piece) = pieces.peek() {
                match *piece {
                    "." => {}
                    ".." => {
                        parts.pop();
                    }
                    _ => break,
                }
                pieces.next();
            }
            parts.extend(pieces.map(str::to_owned));
            SplitPath {
                root: path.root.clone(),
                parts,
            }
        };
        resolved.parts.extend(rest.iter().cloned());
        match self
            .style
            .problem(&self.join(&resolved.root, &resolved.parts))
        {
            Some(problem) => Err(Refusal::LinkTarget(problem)),
            None => Ok(resolved),
        }
    }
}

struct SplitPath {
    root: String,
    parts: Vec<String>,
}

/// The curated entries plus the user's. The user's ignores apply only to
/// the user's entries: the curated list is what tamper detection rests on,
/// so it cannot be silenced from settings.
#[derive(Debug, Clone)]
pub struct WatchList {
    key: PathKey,
    style: PathStyle,
    /// Curated entries first, then the user's.
    entries: Vec<WatchEntry>,
    curated: usize,
    ignores: IgnoreRules,
}

impl WatchList {
    /// User entries that fail the settings rules (saved before the rules
    /// existed, or written to the store directly) are left out and logged.
    /// Windows paths compare case-insensitively.
    pub fn new(curated: Vec<WatchEntry>, settings: &SystemFileWatch, style: PathStyle) -> Self {
        let case_insensitive = style == PathStyle::Windows;
        let key = PathKey { case_insensitive };
        let curated_len = curated.len();
        let mut entries = curated;
        let accepted = |list: &str, entry: &String| match style.problem(entry) {
            None => true,
            Some(problem) => {
                tracing::warn!(list, path = %entry, %problem, "system file watch entry refused");
                false
            }
        };
        for extra in &settings.extra_paths {
            if !accepted("extra_paths", extra) {
                continue;
            }
            let entry = WatchEntry::auto(extra);
            if !entries.iter().any(|known| known.path == entry.path) {
                entries.push(entry);
            }
        }
        let ignores: Vec<String> = settings
            .ignore_paths
            .iter()
            .filter(|entry| accepted("ignore_paths", entry))
            .cloned()
            .collect();
        Self {
            key,
            style,
            entries,
            curated: curated_len,
            ignores: IgnoreRules::new(&ignores, case_insensitive),
        }
    }

    pub fn entries(&self) -> &[WatchEntry] {
        &self.entries
    }

    /// The directories to watch for the entries as the file system is now.
    pub fn registrations(&self) -> Registrations {
        self.registrations_with(&FsLinks)
    }

    /// [`Self::registrations`] with user entries checked through `links`.
    pub fn registrations_with(&self, links: &impl LinkProbe) -> Registrations {
        let guard = UserPathGuard::new(self.style, links);
        let mut wanted: BTreeMap<PathBuf, bool> = BTreeMap::new();
        let mut missing = Vec::new();
        let mut refused = Vec::new();
        let mut want = |path: PathBuf, recursive: bool| {
            let slot = wanted.entry(path).or_insert(false);
            *slot |= recursive;
        };
        for (index, entry) in self.entries.iter().enumerate() {
            if index >= self.curated {
                if let Err(refusal) = guard.check(&entry.path) {
                    refused.push((entry.path.clone(), refusal));
                    continue;
                }
            }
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
            refused,
        }
    }

    /// Whether a change to `path` is one the list is interested in. Curated
    /// entries are checked first and are not subject to the ignores.
    pub fn accepts(&self, path: &Path, change: FileChangeKind) -> bool {
        let target = self.key.of(path);
        let hit = |entry: &WatchEntry| {
            let entry_key = self.key.of(&entry.path);
            let hit = match entry.kind {
                EntryKind::File => target == entry_key,
                EntryKind::Dir => is_within(&entry_key, &target),
                EntryKind::Auto => target == entry_key || is_within(&entry_key, &target),
            };
            hit && entry.filter.accepts(path, change)
        };
        let (curated, user) = self.entries.split_at(self.curated);
        curated.iter().any(hit) || (!self.ignores.matches(path) && user.iter().any(hit))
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
        let list = WatchList::new(
            windows_curated(env),
            &SystemFileWatch::default(),
            PathStyle::Windows,
        );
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
        let list = WatchList::new(
            linux_curated(),
            &SystemFileWatch::default(),
            PathStyle::Unix,
        );
        assert!(list.accepts(Path::new("/etc/passwd"), FileChangeKind::Modified));
        assert!(!list.accepts(Path::new("/etc/passwd-"), FileChangeKind::Modified));
        assert!(!list.accepts(Path::new("/etc/motd"), FileChangeKind::Modified));
        assert!(list.accepts(Path::new("/etc/cron.d/job"), FileChangeKind::Created));
        assert!(!list.accepts(Path::new("/etc/cron.d"), FileChangeKind::Modified));
        assert!(!list.accepts(Path::new("/etc/PASSWD"), FileChangeKind::Modified));
    }

    #[test]
    fn extra_paths_are_watched_and_ignores_apply_only_to_user_entries() {
        let list = WatchList::new(
            linux_curated(),
            &settings(
                &["/opt/app"],
                &["/etc/cron.d/skip", "/opt/app/cache", "/etc/*"],
            ),
            PathStyle::Unix,
        );
        assert!(list.accepts(Path::new("/opt/app/conf/a.toml"), FileChangeKind::Modified));
        assert!(list.accepts(Path::new("/opt/app"), FileChangeKind::Modified));
        assert!(!list.accepts(Path::new("/opt/app/cache/x"), FileChangeKind::Created));
        assert!(!list.accepts(Path::new("/opt/app/cache"), FileChangeKind::Created));
        assert!(list.accepts(Path::new("/opt/app/cached"), FileChangeKind::Created));
        // Curated entries cannot be silenced from settings.
        assert!(list.accepts(Path::new("/etc/cron.d/skip"), FileChangeKind::Created));
        assert!(list.accepts(Path::new("/etc/cron.d/keep"), FileChangeKind::Created));
        assert!(list.accepts(Path::new("/etc/passwd"), FileChangeKind::Modified));
    }

    #[test]
    fn windows_curated_entries_ignore_the_user_ignores() {
        let list = WatchList::new(
            windows_curated(env),
            &settings(&[r"C:\Data"], &[r"C:\*", r"C:\Windows"]),
            PathStyle::Windows,
        );
        assert!(list.accepts(
            Path::new(r"C:\Windows\System32\drivers\etc\hosts"),
            FileChangeKind::Modified
        ));
        assert!(list.accepts(
            Path::new(r"C:\Windows\System32\drivers\evil.sys"),
            FileChangeKind::Created
        ));
        assert!(list.accepts(
            Path::new(r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\StartUp\x.lnk"),
            FileChangeKind::Created
        ));
        assert!(!list.accepts(Path::new(r"C:\Data\x"), FileChangeKind::Created));
    }

    #[test]
    fn invalid_user_entries_are_left_out() {
        let list = WatchList::new(
            windows_curated(env),
            &settings(
                &[
                    r"\\attacker@80\x",
                    r"\\?\C:\Data",
                    r"C:\Data\..\Users",
                    r"C:\Keep",
                ],
                &[r"\\server\share"],
            ),
            PathStyle::Windows,
        );
        let user: Vec<_> = list.entries()[4..].iter().map(|e| e.path.clone()).collect();
        assert_eq!(user, vec![PathBuf::from(r"C:\Keep")]);

        let list = WatchList::new(
            linux_curated(),
            &settings(&["/proc/1", "relative", "/opt/ok"], &[]),
            PathStyle::Unix,
        );
        let curated = linux_curated().len();
        let user: Vec<_> = list.entries()[curated..]
            .iter()
            .map(|e| e.path.clone())
            .collect();
        assert_eq!(user, vec![PathBuf::from("/opt/ok")]);
    }

    /// A fake file system: `links` maps a path to its link target, `absent`
    /// paths do not exist and `broken` ones cannot be read.
    #[derive(Default)]
    struct FakeLinks {
        links: BTreeMap<String, String>,
        absent: Vec<String>,
        broken: Vec<String>,
    }

    impl FakeLinks {
        fn link(mut self, from: &str, to: &str) -> Self {
            self.links.insert(from.into(), to.into());
            self
        }
    }

    impl LinkProbe for FakeLinks {
        fn link_target(&self, path: &Path) -> io::Result<Option<PathBuf>> {
            let key = path.to_string_lossy().into_owned();
            if self.absent.contains(&key) {
                return Err(io::ErrorKind::NotFound.into());
            }
            if self.broken.contains(&key) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok(self.links.get(&key).map(PathBuf::from))
        }
    }

    #[test]
    fn windows_links_to_remote_or_device_targets_are_refused() {
        let check = |links: &FakeLinks, path: &str| {
            UserPathGuard::new(PathStyle::Windows, links).check(Path::new(path))
        };
        let links = FakeLinks::default()
            .link(r"C:\Users\me\share", r"\\?\UNC\attacker\x")
            .link(r"C:\Users\me\dav", r"\\attacker@80\x")
            .link(r"C:\Users\me\nt", r"\Device\Mup\attacker\x")
            .link(r"C:\Users\me\pipe", r"\\.\pipe\x")
            .link(r"C:\Users\me\junction", r"\\?\C:\Windows")
            .link(r"C:\Users\me\relative", r"..\other")
            .link(r"C:\Users\me\hop", r"C:\Users\me\share")
            .link(r"C:\Users\me\drive", r"D:relative")
            .link(r"C:\Users\me\loop", r"C:\Users\me\loop")
            .link(r"C:\Users\me\volume", r"\\?\Volume{1234}\x");
        for path in [
            r"C:\Users\me\share",
            r"C:\Users\me\share\deeper",
            r"C:\Users\me\dav",
            r"C:\Users\me\pipe",
            r"C:\Users\me\hop\x",
            r"C:\Users\me\volume",
        ] {
            assert_eq!(
                check(&links, path),
                Err(Refusal::LinkTarget(PathProblem::NotLocal)),
                "{path}"
            );
        }
        assert_eq!(
            check(&links, r"C:\Users\me\nt"),
            Err(Refusal::LinkTarget(PathProblem::NotAbsolute)),
            "a rooted target without a drive may be an NT path"
        );
        assert_eq!(
            check(&links, r"C:\Users\me\drive"),
            Err(Refusal::LinkTarget(PathProblem::NotAbsolute))
        );
        assert_eq!(
            check(&links, r"C:\Users\me\loop"),
            Err(Refusal::TooManyLinks)
        );
        assert_eq!(check(&links, r"C:\Users\me\junction\System32"), Ok(()));
        assert_eq!(check(&links, r"C:\Users\me\relative\x"), Ok(()));
        assert_eq!(check(&links, r"C:\plain\path"), Ok(()));
        assert_eq!(
            check(&links, r"\\attacker\x"),
            Err(Refusal::Invalid(PathProblem::NotLocal))
        );

        let broken = FakeLinks {
            broken: vec![r"C:\odd".into()],
            ..FakeLinks::default()
        };
        assert_eq!(check(&broken, r"C:\odd\x"), Err(Refusal::Unreadable));
        let absent = FakeLinks {
            absent: vec![r"C:\later".into()],
            ..FakeLinks::default()
        };
        assert_eq!(
            check(&absent, r"C:\later\x"),
            Ok(()),
            "a path that does not exist yet is reported missing when armed, not refused"
        );
    }

    #[test]
    fn unix_links_into_pseudo_file_systems_are_refused() {
        let links = FakeLinks::default()
            .link("/home/u/env", "/proc/1/environ")
            .link("/home/u/up", "../../sys/kernel")
            .link("/home/u/inner", "a/../../x")
            .link("/home/u/ok", "../shared")
            .link("/home/u/dot", "./here");
        let check = |path: &str| UserPathGuard::new(PathStyle::Unix, &links).check(Path::new(path));
        assert_eq!(
            check("/home/u/env"),
            Err(Refusal::LinkTarget(PathProblem::PseudoFileSystem))
        );
        assert_eq!(
            check("/home/u/up"),
            Err(Refusal::LinkTarget(PathProblem::PseudoFileSystem))
        );
        assert_eq!(
            check("/home/u/inner"),
            Err(Refusal::LinkTarget(PathProblem::DotComponent)),
            "a .. after a name is not resolved lexically"
        );
        assert_eq!(check("/home/u/ok/file"), Ok(()));
        assert_eq!(check("/home/u/dot"), Ok(()));
    }

    #[test]
    fn refused_user_entries_are_reported_and_not_armed() {
        let list = WatchList::new(Vec::new(), &settings(&["/srv/share"], &[]), PathStyle::Unix);
        let links = FakeLinks::default().link("/srv/share", "/dev/sda");
        let registrations = list.registrations_with(&links);
        assert!(registrations.wanted.is_empty());
        assert!(registrations.missing.is_empty());
        assert_eq!(
            registrations.refused,
            vec![(
                PathBuf::from("/srv/share"),
                Refusal::LinkTarget(PathProblem::PseudoFileSystem)
            )]
        );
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
            PathStyle::native(),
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
        assert!(
            registrations.refused.is_empty(),
            "{:?}",
            registrations.refused
        );
        std::fs::remove_dir_all(&root).unwrap();
    }
}
