//! cgroup id -> path/systemd-unit resolution, tested with on-disk fixtures
//! (see `../fixtures/cgroup/`) since a plain Docker container has no
//! systemd to validate live unit mapping against (see
//! `temp/research/spike-0-4-results.md` "cgroup-to-unit mapping").
//!
//! Assumes the cgroup v2 unified hierarchy (default on every distro this
//! spike targets): under cgroup v2, a cgroup's numeric id **is** the inode
//! number of its directory in cgroupfs, so resolution is a plain
//! find-by-inode walk - no netlink/cgroup-id-specific syscall needed.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CgroupResolution {
    pub path: PathBuf,
    /// Best-effort guess at a systemd unit/scope/slice name, taken from the
    /// last `*.service`/`*.scope`/`*.slice` path component.
    pub unit: Option<String>,
    /// Set when a path component looks container-runtime-shaped
    /// (`docker-<id>.scope`, `/docker/<id>`, `kubepods*`, `libpod-*`)
    /// rather than a plain systemd-managed unit - see results doc
    /// "container case". Not mutually exclusive with `unit` being `Some`:
    /// Docker's systemd cgroup driver creates a transient `.scope` unit
    /// per container, so both fields are populated in that case.
    pub looks_containerized: bool,
}

/// Walks `cgroup_root` looking for the directory whose inode equals `id`.
/// Returns `None` if not found (e.g. the cgroup has already been removed,
/// or `id` belongs to a different cgroup namespace/root than the one
/// searched).
pub fn resolve_cgroup_id(cgroup_root: &Path, id: u64) -> Option<CgroupResolution> {
    let path = find_by_inode(cgroup_root, id)?;
    let unit = path
        .components()
        .rev()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .find(|c| c.ends_with(".service") || c.ends_with(".scope") || c.ends_with(".slice"));
    let looks_containerized = path.components().any(|c| {
        let s = c.as_os_str().to_string_lossy();
        s.starts_with("docker-")
            || s == "docker"
            || s.starts_with("kubepods")
            || s.starts_with("libpod-")
            || s.starts_with("crio-")
    });
    Some(CgroupResolution {
        path,
        unit,
        looks_containerized,
    })
}

fn find_by_inode(dir: &Path, id: u64) -> Option<PathBuf> {
    let meta = fs::symlink_metadata(dir).ok()?;
    if meta.is_dir() && meta.ino() == id {
        return Some(dir.to_path_buf());
    }
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_by_inode(&path, id) {
                return Some(found);
            }
        }
    }
    None
}

/// Reads the unified-hierarchy cgroup path for `pid` from
/// `/proc/<pid>/cgroup` (format `0::<path>` under cgroup v2), joined onto
/// `cgroup_root`. Used to cross-check `resolve_cgroup_id`'s find-by-inode
/// result against the kernel's own idea of the process's cgroup path.
pub fn read_proc_cgroup_path(pid: u32, cgroup_root: &Path) -> Option<PathBuf> {
    let contents = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    let rel = contents
        .lines()
        .find_map(|line| line.strip_prefix("0::"))?
        .trim_start_matches('/');
    Some(cgroup_root.join(rel))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/cgroup/sys/fs/cgroup")
    }

    #[test]
    fn resolves_user_systemd_service_fixture() {
        let root = fixture_root();
        let target = root.join("system.slice/myservice.service");
        let id = fs::metadata(&target)
            .unwrap_or_else(|e| panic!("fixture missing at {}: {e}", target.display()))
            .ino();

        let resolution = resolve_cgroup_id(&root, id).expect("fixture cgroup should resolve");
        assert_eq!(resolution.path, target);
        assert_eq!(resolution.unit.as_deref(), Some("myservice.service"));
        assert!(!resolution.looks_containerized);
    }

    #[test]
    fn resolves_nested_user_session_scope_fixture() {
        let root = fixture_root();
        let target = root.join(
            "user.slice/user-1000.slice/user@1000.service/app.slice/\
             app-flatpak-org.mozilla.firefox-12345.scope",
        );
        let id = fs::metadata(&target)
            .unwrap_or_else(|e| panic!("fixture missing at {}: {e}", target.display()))
            .ino();

        let resolution = resolve_cgroup_id(&root, id).expect("fixture cgroup should resolve");
        assert_eq!(
            resolution.unit.as_deref(),
            Some("app-flatpak-org.mozilla.firefox-12345.scope")
        );
        assert!(!resolution.looks_containerized);
    }

    #[test]
    fn flags_docker_systemd_scope_fixture_as_containerized() {
        let root = fixture_root();
        let target = root.join(
            "system.slice/docker-\
             abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789.scope",
        );
        let id = fs::metadata(&target)
            .unwrap_or_else(|e| panic!("fixture missing at {}: {e}", target.display()))
            .ino();

        let resolution = resolve_cgroup_id(&root, id).expect("fixture cgroup should resolve");
        assert!(resolution.looks_containerized);
        assert!(resolution.unit.as_deref().unwrap_or("").starts_with("docker-"));
    }

    #[test]
    fn unknown_id_resolves_to_none() {
        let root = fixture_root();
        assert!(resolve_cgroup_id(&root, u64::MAX).is_none());
    }
}
