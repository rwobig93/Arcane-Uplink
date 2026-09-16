//! cgroup id -> cgroup path -> systemd unit (adapted from spike 0-4
//! `netspike/src/cgroup.rs`).
//!
//! cgroup v2 only: a cgroup id is the inode of its cgroupfs directory, so
//! resolving an id is a find-by-inode walk under `/sys/fs/cgroup`. The agent
//! must share the host cgroup namespace; ids from other namespaces stay
//! unresolved (spike finding).

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Negative lookups are retried after this long (new cgroups appear).
const NEGATIVE_TTL: Duration = Duration::from_secs(30);
const MAX_WALK_DEPTH: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CgroupInfo {
    /// Path relative to the cgroupfs root, starting with `/`.
    pub path: String,
    /// Innermost `.service`/`.scope` unit owning the cgroup.
    pub unit: Option<String>,
    /// A container runtime cgroup (`docker-*`, `libpod-*`, `kubepods*` ...).
    /// Not exclusive with `unit`: Docker's systemd driver creates a scope.
    pub containerized: bool,
}

impl CgroupInfo {
    pub fn from_path(path: &str) -> Self {
        Self {
            path: path.to_string(),
            unit: unit_from_path(path),
            containerized: looks_containerized(path),
        }
    }
}

/// Innermost `.service` or `.scope` component (slices group units but never
/// own processes, so they are skipped).
pub fn unit_from_path(path: &str) -> Option<String> {
    path.rsplit('/')
        .find(|c| c.ends_with(".service") || c.ends_with(".scope"))
        .map(str::to_string)
}

pub fn looks_containerized(path: &str) -> bool {
    path.split('/').any(|c| {
        c.starts_with("docker-")
            || c == "docker"
            || c.starts_with("kubepods")
            || c.starts_with("libpod-")
            || c.starts_with("crio-")
            || c.starts_with("cri-containerd-")
            || c == "lxc.payload"
            || c.starts_with("lxc.payload.")
    })
}

/// Unit name used for `AppIdentity::id` derivation. Transient scopes carry
/// per-launch suffixes (`app-gnome-firefox-4242.scope`,
/// `docker-<hex>.scope`, `session-3.scope`, `run-r<hex>.scope`) that would
/// give the same app a new id on every launch, so they are normalized or
/// dropped. Services are stable and kept as-is.
pub fn identity_unit(unit: &str) -> Option<String> {
    if unit.ends_with(".service") {
        return Some(unit.to_string());
    }
    let stem = unit.strip_suffix(".scope")?;
    if stem.starts_with("run-") || stem.starts_with("session-") || stem == "init" {
        return None;
    }
    let normalized = match stem.rsplit_once('-') {
        Some((head, tail))
            if !head.is_empty()
                && tail.chars().all(|c| c.is_ascii_hexdigit())
                && tail.chars().any(|c| c.is_ascii_digit()) =>
        {
            head
        }
        _ => stem,
    };
    Some(format!("{normalized}.scope"))
}

/// Cached find-by-inode resolver.
#[derive(Debug)]
pub struct CgroupResolver {
    root: PathBuf,
    cache: HashMap<u64, (Option<String>, Instant)>,
}

impl Default for CgroupResolver {
    fn default() -> Self {
        Self::new("/sys/fs/cgroup")
    }
}

impl CgroupResolver {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            cache: HashMap::new(),
        }
    }

    /// Path (relative, `/`-prefixed) of the cgroup with id `id`.
    pub fn resolve(&mut self, id: u64) -> Option<String> {
        if let Some((cached, at)) = self.cache.get(&id) {
            if cached.is_some() || at.elapsed() < NEGATIVE_TTL {
                return cached.clone();
            }
        }
        let found = find_by_inode(&self.root, id).map(|abs| {
            let rel = abs.strip_prefix(&self.root).unwrap_or(&abs);
            format!("/{}", rel.to_string_lossy().trim_start_matches('/'))
        });
        if self.cache.len() > 16_384 {
            self.cache.clear();
        }
        self.cache.insert(id, (found.clone(), Instant::now()));
        found
    }
}

fn find_by_inode(root: &Path, id: u64) -> Option<PathBuf> {
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(meta) = fs::symlink_metadata(&dir) else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        if meta.ino() == id {
            return Some(dir);
        }
        if depth >= MAX_WALK_DEPTH {
            continue;
        }
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    stack.push((entry.path(), depth + 1));
                }
            }
        }
    }
    None
}
