//! winget/Chocolatey/Scoop source attribution: a label only, never a primary
//! inventory source (winget's internal
//! database format is unstable, so it is never parsed; this only shells out
//! to `winget list`, or lists Chocolatey/Scoop's own package directories).
//!
//! Matching a label to a registry-backed [`PackageRecord`] is name-based
//! (normalised, case-insensitive), not a [`PackageKey`] merge: those sources
//! rarely agree with the registry's `DisplayName` closely enough to share a
//! `name_publisher` key (winget's catalog name, Chocolatey/Scoop's package
//! id), so [`apply_labels`] is a small, private, OS-specific enrichment pass
//! run before diffing rather than a forked copy of
//! `common::InventoryDiff::merge`.

use std::collections::hash_map::DefaultHasher;
use std::ffi::OsStr;
use std::hash::{Hash, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use uplink_proto::installs::{PackageRecord, PackageSourceKind};

/// One row of `winget list` output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WingetEntry {
    pub name: String,
    pub id: String,
}

/// Parses `winget list`'s plain-text table. Best effort: any row that
/// doesn't line up with the header's column starts is skipped rather than
/// guessed at. Returns an empty list (not an error) for unrecognised output,
/// since winget's table formatting has changed across versions and this is
/// only ever a label, never load-bearing.
pub fn parse_winget_list(output: &str) -> Vec<WingetEntry> {
    let mut lines = output.lines();
    let Some(header) = lines
        .by_ref()
        .find(|line| line.contains("Name") && line.contains("Id") && line.contains("Version"))
    else {
        return Vec::new();
    };
    let name_start = header.find("Name").unwrap_or(0);
    let Some(id_start) = header.find("Id") else {
        return Vec::new();
    };
    let version_start = header.find("Version");

    // The header is followed by a `---...` separator row; skip it.
    match lines.next() {
        Some(sep) if sep.trim_start().starts_with('-') => {}
        _ => return Vec::new(),
    }

    lines
        .filter_map(|line| parse_data_row(line, name_start, id_start, version_start))
        .collect()
}

fn parse_data_row(
    line: &str,
    name_start: usize,
    id_start: usize,
    version_start: Option<usize>,
) -> Option<WingetEntry> {
    if line.trim().is_empty() || line.len() <= id_start {
        return None;
    }
    let id_end = version_start
        .filter(|&v| v > id_start)
        .unwrap_or(line.len());
    let name = line.get(name_start..id_start)?.trim().to_string();
    let id = line
        .get(id_start..id_end.min(line.len()))?
        .trim()
        .to_string();
    if name.is_empty() || id.is_empty() {
        return None;
    }
    Some(WingetEntry { name, id })
}

/// How long a `winget list` may run before it is killed.
pub const WINGET_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a `winget list` result is reused unless the installed set changes.
pub const WINGET_TTL: Duration = Duration::from_secs(45 * 60);

/// Runs the command that lists winget's packages and returns its stdout, or
/// `None` when it can't run, fails without output or times out.
pub trait WingetRunner: Send + Sync {
    fn list(&self) -> Option<String>;
}

/// Runs the real `winget list --disable-interactivity`.
pub struct ProcessWingetRunner {
    pub timeout: Duration,
    /// Whether this process runs as the service; see [`installed_winget`].
    pub privileged: bool,
}

impl WingetRunner for ProcessWingetRunner {
    fn list(&self) -> Option<String> {
        let program = installed_winget(self.privileged)?;
        run_with_timeout(program, &["list", "--disable-interactivity"], self.timeout)
    }
}

/// Runs `program` and returns its stdout when it succeeds or printed
/// something. The child is killed once `timeout` passes.
pub fn run_with_timeout(
    program: impl AsRef<OsStr>,
    args: &[&str],
    timeout: Duration,
) -> Option<String> {
    let mut child = std::process::Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => break None,
        }
    };
    let output = reader.join().unwrap_or_default();
    let status = status?;
    (status.success() || !output.is_empty()).then(|| String::from_utf8_lossy(&output).into_owned())
}

/// The first `winget.exe` in an absolute directory of `path` that `trusted`
/// accepts. Looks the file up without running it; `symlink_metadata` because
/// the app execution alias is a reparse point that `metadata` can't open.
pub fn winget_in_path(path: &OsStr, trusted: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute() && trusted(dir))
        .map(|dir| dir.join("winget.exe"))
        .find(|program| std::fs::symlink_metadata(program).is_ok())
}

/// The `winget.exe` this process may run, by absolute path. Any program may
/// add a directory to `PATH`, and some of those can be written by every user,
/// so the service (`privileged`) takes only the copy Windows keeps in its
/// protected package folder, and goes without winget otherwise.
pub fn installed_winget(privileged: bool) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    if !privileged {
        return winget_in_path(&path, |_| true);
    }
    let packages = package_folder()?;
    winget_in_path(&path, |dir| is_app_installer(dir, &packages))
}

/// The folder of installed Store packages, which only Windows itself can
/// write to. Read from the registry, since the environment can be changed.
fn package_folder() -> Option<PathBuf> {
    let program_files = windows_registry::LOCAL_MACHINE
        .open(r"SOFTWARE\Microsoft\Windows\CurrentVersion")
        .and_then(|key| key.get_string("ProgramFilesDir"))
        .ok()?;
    Some(Path::new(&program_files).join("WindowsApps"))
}

/// Whether `dir` is the package of winget's publisher directly in `packages`.
fn is_app_installer(dir: &Path, packages: &Path) -> bool {
    let lower = |path: &Path| path.to_string_lossy().to_lowercase();
    let package = dir
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    dir.parent()
        .is_some_and(|parent| lower(parent) == lower(packages))
        && package.starts_with("microsoft.desktopappinstaller_")
        && package.ends_with("__8wekyb3d8bbwe")
}

struct CachedWinget {
    fetched: Instant,
    installed: u64,
    entries: Vec<WingetEntry>,
}

/// `winget list` result reused for the TTL and refreshed early when the
/// installed set (see [`installed_fingerprint`]) changed. A failed or
/// timed-out run keeps the previous entries.
pub struct WingetCache {
    runner: Arc<dyn WingetRunner>,
    ttl: Duration,
    state: Mutex<Option<CachedWinget>>,
}

impl WingetCache {
    pub fn new(runner: Arc<dyn WingetRunner>, ttl: Duration) -> Self {
        Self {
            runner,
            ttl,
            state: Mutex::new(None),
        }
    }

    /// Blocks while winget runs, so call from a blocking context.
    pub fn entries(&self, installed: u64) -> Vec<WingetEntry> {
        let mut state = self.state.lock();
        if let Some(cached) = state.as_ref() {
            if cached.installed == installed && cached.fetched.elapsed() < self.ttl {
                return cached.entries.clone();
            }
        }
        let fresh = self.runner.list().map(|out| parse_winget_list(&out));
        let entries = fresh
            .or_else(|| state.take().map(|cached| cached.entries))
            .unwrap_or_default();
        *state = Some(CachedWinget {
            fetched: Instant::now(),
            installed,
            entries: entries.clone(),
        });
        entries
    }
}

/// Hash of the names and versions in `records`, independent of order.
pub fn installed_fingerprint(records: &[PackageRecord]) -> u64 {
    let mut rows: Vec<(&str, Option<&str>)> = records
        .iter()
        .map(|r| (r.name.as_str(), r.version.as_deref()))
        .collect();
    rows.sort_unstable();
    let mut hasher = DefaultHasher::new();
    rows.hash(&mut hasher);
    hasher.finish()
}

/// Chocolatey's package directory (`%ChocolateyInstall%\lib`, defaulting to
/// `C:\ProgramData\chocolatey\lib`); each subdirectory name is an installed
/// package id.
pub fn default_chocolatey_lib_dir() -> PathBuf {
    std::env::var_os("ChocolateyInstall")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData\chocolatey"))
        .join("lib")
}

/// Scoop's app directory (`%USERPROFILE%\scoop\apps`, or `%SCOOP%\apps` when
/// set); each subdirectory name is an installed app name.
pub fn default_scoop_apps_dir() -> Option<PathBuf> {
    let root = std::env::var_os("SCOOP").map(PathBuf::from).or_else(|| {
        std::env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join("scoop"))
    })?;
    Some(root.join("apps"))
}

/// Lists immediate subdirectory names of `dir` (one per installed package),
/// or an empty list when `dir` doesn't exist (Chocolatey/Scoop not
/// installed).
pub fn subdirectory_names(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect()
}

fn normalise(value: &str) -> String {
    value
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Adds a matching source's [`PackageSourceKind`] to
/// [`PackageRecord::attributions`] for every record whose (normalised) name
/// matches a winget entry's name/id, or a Chocolatey/Scoop package
/// directory name. Records with no match are left untouched. Pure aside from
/// the mutation, so it is unit-testable without a live system.
pub fn apply_labels(
    records: &mut [PackageRecord],
    winget: &[WingetEntry],
    chocolatey: &[String],
    scoop: &[String],
) {
    let winget_keys: Vec<String> = winget
        .iter()
        .flat_map(|e| [normalise(&e.name), normalise(&e.id)])
        .collect();
    let choco_keys: Vec<String> = chocolatey.iter().map(|n| normalise(n)).collect();
    let scoop_keys: Vec<String> = scoop.iter().map(|n| normalise(n)).collect();

    for record in records.iter_mut() {
        let normalised = normalise(&record.name);
        if winget_keys.iter().any(|k| matches(k, &normalised)) {
            push_attribution(record, PackageSourceKind::Winget);
        }
        if choco_keys.iter().any(|k| matches(k, &normalised)) {
            push_attribution(record, PackageSourceKind::Chocolatey);
        }
        if scoop_keys.iter().any(|k| matches(k, &normalised)) {
            push_attribution(record, PackageSourceKind::Scoop);
        }
    }
}

/// A label key matches a normalised registry name if either fully contains
/// the other - winget/Chocolatey/Scoop names rarely match a registry
/// `DisplayName` exactly (e.g. Chocolatey id `7zip` vs. `DisplayName`
/// `7-Zip 23.01`). Keys shorter than 3 characters are excluded from
/// substring matching (only exact equality counts) to avoid over-matching
/// short, generic ids.
fn matches(key: &str, normalised: &str) -> bool {
    if key.is_empty() || normalised.is_empty() {
        return false;
    }
    if key == normalised {
        return true;
    }
    key.len() >= 3
        && normalised.len() >= 3
        && (normalised.contains(key) || key.contains(normalised))
}

fn push_attribution(record: &mut PackageRecord, source: PackageSourceKind) {
    if record.source != source && !record.attributions.contains(&source) {
        record.attributions.push(source);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_proto::installs::PackageKey;

    const SAMPLE_WINGET_OUTPUT: &str = "\
Name                 Id                        Version      Available Source
-------------------------------------------------------------------------------
My App               Vendor.MyApp              1.2.3                   winget
7-Zip 23.01          7zip.7zip                 23.01                   winget
";

    fn record(name: &str) -> PackageRecord {
        PackageRecord::new(
            PackageKey::name_publisher(name, None),
            name,
            PackageSourceKind::WindowsRegistry,
        )
    }

    #[test]
    fn parses_winget_table_rows() {
        let entries = parse_winget_list(SAMPLE_WINGET_OUTPUT);
        assert_eq!(
            entries,
            vec![
                WingetEntry {
                    name: "My App".into(),
                    id: "Vendor.MyApp".into()
                },
                WingetEntry {
                    name: "7-Zip 23.01".into(),
                    id: "7zip.7zip".into()
                },
            ]
        );
    }

    #[test]
    fn unrecognised_output_yields_no_entries() {
        assert!(parse_winget_list("not a table\njust text").is_empty());
        assert!(parse_winget_list("").is_empty());
    }

    #[test]
    fn applies_winget_and_chocolatey_and_scoop_labels_by_normalised_name() {
        let mut records = vec![record("My App"), record("Unrelated Tool")];
        let winget = vec![WingetEntry {
            name: "my-app".into(),
            id: "Vendor.MyApp".into(),
        }];
        apply_labels(&mut records, &winget, &["unrelatedtool".into()], &[]);
        assert_eq!(records[0].attributions, vec![PackageSourceKind::Winget]);
        assert_eq!(records[1].attributions, vec![PackageSourceKind::Chocolatey]);
    }

    #[test]
    fn does_not_duplicate_or_self_attribute() {
        let mut records = vec![record("My App")];
        let winget = vec![WingetEntry {
            name: "My App".into(),
            id: "x".into(),
        }];
        apply_labels(&mut records, &winget, &[], &[]);
        apply_labels(&mut records, &winget, &[], &[]);
        assert_eq!(records[0].attributions, vec![PackageSourceKind::Winget]);
    }

    struct CountingRunner {
        calls: std::sync::atomic::AtomicUsize,
        output: Mutex<Option<String>>,
    }

    impl CountingRunner {
        fn new(output: Option<&str>) -> Arc<Self> {
            Arc::new(Self {
                calls: Default::default(),
                output: Mutex::new(output.map(str::to_string)),
            })
        }
        fn calls(&self) -> usize {
            self.calls.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl WingetRunner for CountingRunner {
        fn list(&self) -> Option<String> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.output.lock().clone()
        }
    }

    #[test]
    fn a_second_lookup_inside_the_ttl_reuses_the_cache() {
        let runner = CountingRunner::new(Some(SAMPLE_WINGET_OUTPUT));
        let cache = WingetCache::new(runner.clone(), WINGET_TTL);
        assert_eq!(cache.entries(1).len(), 2);
        assert_eq!(cache.entries(1).len(), 2);
        assert_eq!(runner.calls(), 1);
    }

    #[test]
    fn a_changed_installed_set_or_expired_ttl_refreshes() {
        let runner = CountingRunner::new(Some(SAMPLE_WINGET_OUTPUT));
        let cache = WingetCache::new(runner.clone(), WINGET_TTL);
        cache.entries(1);
        cache.entries(2);
        assert_eq!(runner.calls(), 2);

        let runner = CountingRunner::new(Some(SAMPLE_WINGET_OUTPUT));
        let cache = WingetCache::new(runner.clone(), Duration::ZERO);
        cache.entries(1);
        cache.entries(1);
        assert_eq!(runner.calls(), 2);
    }

    #[test]
    fn a_failed_refresh_keeps_the_previous_entries() {
        let runner = CountingRunner::new(Some(SAMPLE_WINGET_OUTPUT));
        let cache = WingetCache::new(runner.clone(), WINGET_TTL);
        assert_eq!(cache.entries(1).len(), 2);
        *runner.output.lock() = None;
        assert_eq!(cache.entries(2).len(), 2);
        assert_eq!(cache.entries(2).len(), 2);
        assert_eq!(runner.calls(), 2);
    }

    #[test]
    fn a_hung_command_is_killed_at_the_timeout() {
        let started = Instant::now();
        let out = run_with_timeout(
            "ping",
            &["-n", "30", "127.0.0.1"],
            Duration::from_millis(300),
        );
        assert!(out.is_none());
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_finished_command_returns_its_output() {
        let out = run_with_timeout("cmd", &["/C", "echo hello"], Duration::from_secs(10));
        assert_eq!(out.unwrap().trim(), "hello");
    }

    #[test]
    fn winget_is_found_by_path_lookup_without_running_it() {
        let dir = std::env::temp_dir().join(format!("uplink-winget-path-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = std::env::join_paths([&dir]).unwrap();
        assert_eq!(winget_in_path(&path, |_| true), None);
        std::fs::write(dir.join("winget.exe"), b"").unwrap();
        assert_eq!(
            winget_in_path(&path, |_| true),
            Some(dir.join("winget.exe"))
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Every user can write to some directories on the machine's `PATH`.
    #[test]
    fn the_service_ignores_a_winget_planted_on_the_path() {
        let root = std::env::temp_dir().join(format!("uplink-winget-trust-{}", std::process::id()));
        let packages = root.join("WindowsApps");
        let genuine = packages.join("Microsoft.DesktopAppInstaller_1.2.3.0_x64__8wekyb3d8bbwe");
        let planted = [
            root.join("tools"),
            packages.join("Other.Package_1.0.0.0_x64__abcdefghjkmnp"),
            root.join("Microsoft.DesktopAppInstaller_1.2.3.0_x64__8wekyb3d8bbwe"),
            genuine.join("..").join("..").join("tools"),
        ];
        for dir in planted.iter().chain([&genuine]) {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("winget.exe"), b"").unwrap();
        }
        let trusted = |dir: &Path| is_app_installer(dir, &packages);

        let path = std::env::join_paths(&planted).unwrap();
        let found = winget_in_path(&path, trusted);
        let path = std::env::join_paths(planted.iter().chain([&genuine])).unwrap();
        let found_with_genuine = winget_in_path(&path, trusted);
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(found, None);
        assert_eq!(found_with_genuine, Some(genuine.join("winget.exe")));
    }

    /// A relative entry would mean the directory the process was started in.
    #[test]
    fn a_relative_path_entry_is_not_searched() {
        let asked = Mutex::new(Vec::new());
        let found = winget_in_path(OsStr::new(r"tools;.;C:\tools"), |dir| {
            asked.lock().push(dir.to_path_buf());
            false
        });
        assert_eq!(found, None);
        assert_eq!(asked.into_inner(), [PathBuf::from(r"C:\tools")]);
    }

    #[test]
    fn the_fingerprint_follows_names_and_versions_not_order() {
        let mut a = record("A");
        a.version = Some("1".into());
        let b = record("B");
        let same = installed_fingerprint(&[a.clone(), b.clone()]);
        assert_eq!(same, installed_fingerprint(&[b.clone(), a.clone()]));
        a.version = Some("2".into());
        assert_ne!(same, installed_fingerprint(&[a, b]));
    }
}
