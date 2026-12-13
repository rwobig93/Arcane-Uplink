//! Which Linux package owns a path, from the package database any user may
//! read: dpkg `.list` files, pacman `files` lists, or `rpm -qf`. Only the
//! requested paths are kept, so memory follows the request, not the
//! database.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const RPM_BATCH: usize = 200;
const RPM_TIMEOUT: Duration = Duration::from_secs(10);
const MERGED_DIRS: &[&str] = &["bin", "sbin", "lib", "lib32", "lib64", "libx32"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageDb {
    Dpkg,
    Pacman,
    Rpm,
}

/// Top-level directories that are links into `/usr` on a merged-`/usr`
/// system, so `/bin/ls` in an old package list is `/usr/bin/ls`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsrMerge {
    aliases: Vec<(String, String)>,
}

impl UsrMerge {
    pub fn new<A: Into<String>, B: Into<String>>(
        aliases: impl IntoIterator<Item = (A, B)>,
    ) -> Self {
        Self {
            aliases: aliases
                .into_iter()
                .map(|(from, to)| (from.into(), to.into()))
                .collect(),
        }
    }

    /// Reads `/bin`, `/sbin` and `/lib*` under `root`.
    pub fn detect(root: &Path) -> Self {
        let mut aliases = Vec::new();
        for dir in MERGED_DIRS {
            let Ok(target) = std::fs::read_link(root.join(dir)) else {
                continue;
            };
            let target = target.to_string_lossy().replace('\\', "/");
            let target = target.trim_end_matches('/');
            let absolute = if target.starts_with('/') {
                target.to_string()
            } else {
                format!("/{target}")
            };
            aliases.push((format!("/{dir}"), absolute));
        }
        Self { aliases }
    }

    /// The path with a merged top-level directory replaced by its target.
    pub fn canonical(&self, path: &str) -> String {
        for (from, to) in &self.aliases {
            if path == from {
                return to.clone();
            }
            if let Some(rest) = path.strip_prefix(from.as_str()) {
                if rest.starts_with('/') {
                    return format!("{to}{rest}");
                }
            }
        }
        path.to_string()
    }
}

/// Owners found for the requested paths, and why there are none when the
/// database could not be read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OwnerLookup {
    pub owners: HashMap<String, String>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PackageOwners {
    root: PathBuf,
    db: Option<PackageDb>,
    merge: UsrMerge,
}

impl PackageOwners {
    /// The running system's database.
    pub fn system() -> Self {
        let root = PathBuf::from("/");
        Self {
            db: Self::detect_db(&root),
            merge: UsrMerge::detect(&root),
            root,
        }
    }

    /// A database under `root` (tests and fixtures).
    pub fn at(root: impl Into<PathBuf>, db: Option<PackageDb>, merge: UsrMerge) -> Self {
        Self {
            root: root.into(),
            db,
            merge,
        }
    }

    pub fn db(&self) -> Option<PackageDb> {
        self.db
    }

    fn detect_db(root: &Path) -> Option<PackageDb> {
        if root.join("var/lib/dpkg/info").is_dir() {
            Some(PackageDb::Dpkg)
        } else if root.join("var/lib/pacman/local").is_dir() {
            Some(PackageDb::Pacman)
        } else if root.join("var/lib/rpm").is_dir() || root.join("usr/lib/sysimage/rpm").is_dir() {
            Some(PackageDb::Rpm)
        } else {
            None
        }
    }

    /// Blocking. Maps each requested absolute path that a package lists to
    /// the package name.
    pub fn lookup(&self, paths: &[String]) -> OwnerLookup {
        let mut wanted: HashMap<String, Vec<&String>> = HashMap::new();
        for path in paths {
            wanted
                .entry(self.merge.canonical(path))
                .or_default()
                .push(path);
        }
        let mut lookup = OwnerLookup::default();
        if wanted.is_empty() {
            return lookup;
        }
        let found = match self.db {
            Some(PackageDb::Dpkg) => self.dpkg(&wanted),
            Some(PackageDb::Pacman) => self.pacman(&wanted),
            Some(PackageDb::Rpm) => self.rpm(paths),
            None => Err("No supported package database was found".to_string()),
        };
        match found {
            Ok(owners) => lookup.owners = owners,
            Err(reason) => lookup.reason = Some(reason),
        }
        lookup
    }

    fn dpkg(
        &self,
        wanted: &HashMap<String, Vec<&String>>,
    ) -> Result<HashMap<String, String>, String> {
        let dir = self.root.join("var/lib/dpkg/info");
        let entries =
            std::fs::read_dir(&dir).map_err(|e| format!("dpkg database unreadable: {e}"))?;
        let mut owners = HashMap::new();
        for entry in entries.flatten() {
            let file_name = entry.file_name().to_string_lossy().into_owned();
            let Some(package) = dpkg_package(&file_name) else {
                continue;
            };
            let Ok(file) = std::fs::File::open(entry.path()) else {
                continue;
            };
            self.scan_list(
                file,
                &package,
                |line| Some(line.to_string()),
                wanted,
                &mut owners,
            );
            if owners.len() == wanted.values().map(Vec::len).sum::<usize>() {
                break;
            }
        }
        Ok(owners)
    }

    fn pacman(
        &self,
        wanted: &HashMap<String, Vec<&String>>,
    ) -> Result<HashMap<String, String>, String> {
        let dir = self.root.join("var/lib/pacman/local");
        let entries =
            std::fs::read_dir(&dir).map_err(|e| format!("pacman database unreadable: {e}"))?;
        let mut owners = HashMap::new();
        for entry in entries.flatten() {
            let Ok(file) = std::fs::File::open(entry.path().join("files")) else {
                continue;
            };
            let package = pacman_name(&entry.path())
                .unwrap_or_else(|| strip_version(&entry.file_name().to_string_lossy()));
            let mut in_files = false;
            self.scan_list(
                file,
                &package,
                |line| {
                    if line.starts_with('%') {
                        in_files = line == "%FILES%";
                        return None;
                    }
                    (in_files && !line.is_empty())
                        .then(|| format!("/{}", line.trim_end_matches('/')))
                },
                wanted,
                &mut owners,
            );
        }
        Ok(owners)
    }

    fn scan_list(
        &self,
        file: impl Read,
        package: &str,
        mut path_of: impl FnMut(&str) -> Option<String>,
        wanted: &HashMap<String, Vec<&String>>,
        owners: &mut HashMap<String, String>,
    ) {
        for line in BufReader::new(file).lines() {
            let Ok(line) = line else { break };
            let Some(path) = path_of(&line) else {
                continue;
            };
            if let Some(requests) = wanted.get(&self.merge.canonical(&path)) {
                for request in requests {
                    owners
                        .entry((*request).clone())
                        .or_insert_with(|| package.to_string());
                }
            }
        }
    }

    fn rpm(&self, paths: &[String]) -> Result<HashMap<String, String>, String> {
        if self.root != Path::new("/") {
            return Err("rpm is only queried on the running system".into());
        }
        let mut owners = HashMap::new();
        for batch in paths.chunks(RPM_BATCH) {
            let output = run_with_timeout(
                Command::new("rpm")
                    .args(["-qf", "--queryformat", "%{NAME}\n"])
                    .args(batch),
                RPM_TIMEOUT,
            )?;
            let lines: Vec<&str> = output.lines().collect();
            // A file owned by two packages prints two lines, which breaks the
            // pairing; such a batch is skipped rather than guessed.
            if lines.len() != batch.len() {
                continue;
            }
            for (path, line) in batch.iter().zip(lines) {
                if !line.contains(' ') && !line.is_empty() {
                    owners.insert(path.clone(), line.to_string());
                }
            }
        }
        Ok(owners)
    }
}

/// `libc6:amd64.list` to `libc6`.
fn dpkg_package(file_name: &str) -> Option<String> {
    let stem = file_name.strip_suffix(".list")?;
    Some(stem.split(':').next().unwrap_or(stem).to_string())
}

fn pacman_name(entry: &Path) -> Option<String> {
    let desc = std::fs::read_to_string(entry.join("desc")).ok()?;
    let mut lines = desc.lines();
    while let Some(line) = lines.next() {
        if line == "%NAME%" {
            return lines.next().map(str::to_string);
        }
    }
    None
}

/// `name-version-release` to `name`.
fn strip_version(dir: &str) -> String {
    let mut parts: Vec<&str> = dir.rsplitn(3, '-').collect();
    if parts.len() == 3 {
        parts.pop().unwrap_or(dir).to_string()
    } else {
        dir.to_string()
    }
}

fn run_with_timeout(command: &mut Command, timeout: Duration) -> Result<String, String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("rpm could not run: {e}"))?;
    let mut stdout = child.stdout.take().ok_or("rpm could not run")?;
    let (sender, receiver) = crossbeam_channel::bounded(1);
    std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        let _ = sender.send(text);
    });
    match receiver.recv_timeout(timeout) {
        Ok(text) => {
            let _ = child.wait();
            Ok(text)
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            Err("rpm took too long to answer".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name)
    }

    fn merged() -> UsrMerge {
        UsrMerge::new([
            ("/bin", "/usr/bin"),
            ("/sbin", "/usr/sbin"),
            ("/lib", "/usr/lib"),
        ])
    }

    #[test]
    fn dpkg_lists_resolve_through_merged_usr() {
        let owners = PackageOwners::at(fixture("dpkg"), Some(PackageDb::Dpkg), merged());
        let lookup = owners.lookup(&[
            "/usr/bin/ls".to_string(),
            "/usr/lib/x86_64-linux-gnu/libc.so.6".to_string(),
            "/opt/unowned".to_string(),
        ]);
        assert_eq!(lookup.reason, None);
        assert_eq!(
            lookup.owners.get("/usr/bin/ls").map(String::as_str),
            Some("coreutils")
        );
        assert_eq!(
            lookup
                .owners
                .get("/usr/lib/x86_64-linux-gnu/libc.so.6")
                .map(String::as_str),
            Some("libc6")
        );
        assert!(!lookup.owners.contains_key("/opt/unowned"));
    }

    #[test]
    fn without_the_merge_old_paths_do_not_match() {
        let owners = PackageOwners::at(fixture("dpkg"), Some(PackageDb::Dpkg), UsrMerge::default());
        assert!(owners
            .lookup(&["/usr/bin/ls".to_string()])
            .owners
            .is_empty());
    }

    #[test]
    fn pacman_file_lists_are_relative() {
        let owners = PackageOwners::at(fixture("pacman"), Some(PackageDb::Pacman), merged());
        let lookup = owners.lookup(&["/usr/bin/ls".to_string(), "/usr/share/doc/x".to_string()]);
        assert_eq!(
            lookup.owners.get("/usr/bin/ls").map(String::as_str),
            Some("coreutils")
        );
        assert_eq!(lookup.owners.len(), 1);
    }

    #[test]
    fn a_missing_database_gives_a_reason() {
        let owners = PackageOwners::at(fixture("none"), None, UsrMerge::default());
        let lookup = owners.lookup(&["/usr/bin/ls".to_string()]);
        assert!(lookup.owners.is_empty());
        assert!(lookup.reason.is_some());
    }

    #[test]
    fn version_suffixes_are_stripped() {
        assert_eq!(dpkg_package("libc6:amd64.list").as_deref(), Some("libc6"));
        assert_eq!(dpkg_package("libc6.md5sums"), None);
        assert_eq!(strip_version("lib32-glibc-2.39-1"), "lib32-glibc");
        assert_eq!(strip_version("plain"), "plain");
    }

    #[cfg(unix)]
    #[test]
    fn merged_usr_is_detected_from_links() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../temp/osops-tests/usrmerge");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("usr/bin")).unwrap();
        std::os::unix::fs::symlink("usr/bin", root.join("bin")).unwrap();
        assert_eq!(UsrMerge::detect(&root).canonical("/bin/ls"), "/usr/bin/ls");
        let _ = std::fs::remove_dir_all(&root);
    }
}
