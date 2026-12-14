//! Debug-build scan source for documentation screenshots: one folder listed as
//! the only volume, so the Storage tab shows deterministic, private content.
//! The module is compiled out of release builds, and the env var name is a
//! release-guard marker (`scripts/ci/release-markers.txt`).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde_json::json;
use uplink_osops::volumes::{Volume, VolumeList};

/// Names the folder the Storage tab lists and scans instead of the machine's drives.
pub const ROOT_ENV: &str = "ARCANE_UPLINK_STORAGE_ROOT";

const VOLUME_ID: &str = "demo:storage-root";
const LABEL: &str = "Northwind Archive";
const GIB: u64 = 1 << 30;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DemoSource {
    root: PathBuf,
}

impl DemoSource {
    /// The source named by the environment, when it names an existing folder.
    pub fn current() -> Option<Self> {
        Self::from_value(std::env::var_os(ROOT_ENV))
    }

    pub fn from_value(value: Option<OsString>) -> Option<Self> {
        let root = PathBuf::from(value.filter(|value| !value.is_empty())?);
        root.is_dir().then_some(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The folder as a half-full volume: the used space is the tree's logical
    /// size and the capacity the next whole GiB at 2.5 times that.
    pub fn list(&self) -> VolumeList {
        let used = logical_size(&self.root);
        let total = (used.saturating_mul(5) / 2).next_multiple_of(GIB).max(GIB);
        let free = total - used.min(total);
        let root = self.root.to_string_lossy().into_owned();
        let volume: Volume = serde_json::from_value(json!({
            "id": VOLUME_ID,
            "label": LABEL,
            "mount_paths": [root],
            "fs_type": "exFAT",
            "kind": "fixed",
            "total_bytes": total,
            "free_bytes": free,
            "available_to_user_bytes": free,
            "is_system": false,
            "read_only": false,
            "state": { "state": "ready" },
            "scan_roots": [root],
        }))
        .expect("the demo volume is valid");
        VolumeList {
            volumes: vec![volume],
            hidden_volumes: 0,
        }
    }
}

fn logical_size(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| match entry.file_type() {
            Ok(kind) if kind.is_dir() => logical_size(&entry.path()),
            Ok(kind) if kind.is_file() => entry.metadata().map_or(0, |meta| meta.len()),
            _ => 0,
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("uplink-demo-source-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn an_unset_empty_or_missing_value_is_no_source() {
        assert_eq!(DemoSource::from_value(None), None);
        assert_eq!(DemoSource::from_value(Some(OsString::new())), None);
        let missing = std::env::temp_dir().join("uplink-demo-source-missing-folder");
        assert_eq!(DemoSource::from_value(Some(missing.into_os_string())), None);
    }

    #[test]
    fn an_existing_folder_is_listed_as_the_only_volume() {
        let dir = scratch("list");
        std::fs::create_dir_all(dir.join("a")).unwrap();
        std::fs::write(dir.join("a").join("one.bin"), vec![0u8; 1000]).unwrap();
        std::fs::write(dir.join("two.bin"), vec![0u8; 500]).unwrap();
        let source = DemoSource::from_value(Some(dir.clone().into_os_string())).unwrap();
        assert_eq!(source.root(), dir);
        let list = source.list();
        assert_eq!(list.volumes.len(), 1);
        let volume = &list.volumes[0];
        assert_eq!(volume.label.as_deref(), Some(LABEL));
        assert_eq!(volume.scan_roots(), [dir.to_string_lossy().into_owned()]);
        assert_eq!(volume.total_bytes, GIB);
        assert_eq!(volume.total_bytes - volume.free_bytes, 1500);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn capacity_scales_with_the_tree() {
        let dir = scratch("scale");
        let file = std::fs::File::create(dir.join("big.bin")).unwrap();
        file.set_len(4 * GIB).unwrap();
        let list = DemoSource::from_value(Some(dir.clone().into_os_string()))
            .unwrap()
            .list();
        assert_eq!(list.volumes[0].total_bytes, 10 * GIB);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_release_guard_lists_the_env_var() {
        let markers = include_str!("../../../../../../scripts/ci/release-markers.txt");
        assert!(markers.lines().any(|line| line.trim() == ROOT_ENV));
    }
}
