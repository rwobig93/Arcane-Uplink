//! Linux: mounts from `/proc/self/mountinfo`, identity from `/dev/disk`,
//! removable from sysfs, space from `statvfs` on a probe thread (a hard NFS
//! mount whose server is gone blocks `statvfs` uninterruptibly).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{
    apply_outcome, group_mounts, sort_volumes, MountEntry, MountFacts, ProbeResult, Space,
    VolumeList, Volumes,
};

struct SystemFacts {
    uuids: HashMap<PathBuf, String>,
    labels: HashMap<PathBuf, String>,
}

impl SystemFacts {
    fn read() -> Self {
        Self {
            uuids: links_by_target(Path::new("/dev/disk/by-uuid")),
            labels: links_by_target(Path::new("/dev/disk/by-label")),
        }
    }

    fn lookup(map: &HashMap<PathBuf, String>, source: &str) -> Option<String> {
        if !source.starts_with("/dev/") {
            return None;
        }
        let device = std::fs::canonicalize(source).ok()?;
        map.get(&device).cloned()
    }
}

impl MountFacts for SystemFacts {
    fn is_removable(&self, major: u32, minor: u32) -> bool {
        let device = PathBuf::from(format!("/sys/dev/block/{major}:{minor}"));
        // A partition's flag lives on its parent disk.
        [device.join("removable"), device.join("../removable")]
            .iter()
            .find_map(|path| std::fs::read_to_string(path).ok())
            .is_some_and(|value| value.trim() == "1")
    }

    fn uuid(&self, source: &str) -> Option<String> {
        Self::lookup(&self.uuids, source)
    }

    fn label(&self, source: &str) -> Option<String> {
        Self::lookup(&self.labels, source).map(|label| unescape_udev(&label))
    }
}

/// `/dev/disk/by-*` link name for every resolved device node.
fn links_by_target(dir: &Path) -> HashMap<PathBuf, String> {
    let mut map = HashMap::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return map;
    };
    for entry in entries.flatten() {
        if let Ok(target) = std::fs::canonicalize(entry.path()) {
            map.entry(target)
                .or_insert_with(|| entry.file_name().to_string_lossy().into_owned());
        }
    }
    map
}

/// udev escapes unsafe label characters as `\xNN`.
fn unescape_udev(text: &str) -> String {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && bytes.get(i + 1) == Some(&b'x') {
            if let Some(byte) = text
                .get(i + 2..i + 4)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
            {
                out.push(byte);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(super) fn list(volumes: &Volumes, timeout: Duration) -> VolumeList {
    let text = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let entries = MountEntry::parse_all(&text);
    let mut list = group_mounts(&entries, &SystemFacts::read());
    let probes = list
        .iter()
        .map(|volume| {
            let path = volume.primary_path().unwrap_or("/").to_string();
            let probe: super::Probe = Box::new(move || statvfs(&path));
            (volume.id.0.clone(), probe)
        })
        .collect();
    for (volume, outcome) in list.iter_mut().zip(volumes.run_probes(probes, timeout)) {
        apply_outcome(volume, outcome);
    }
    sort_volumes(&mut list);
    VolumeList {
        volumes: list,
        hidden_volumes: 0,
    }
}

fn statvfs(path: &str) -> Result<ProbeResult, String> {
    let stat = rustix::fs::statvfs(path).map_err(|error| format!("statvfs failed: {error}"))?;
    let unit = stat.f_frsize;
    Ok(ProbeResult {
        space: Space {
            total: stat.f_blocks.saturating_mul(unit),
            free: stat.f_bfree.saturating_mul(unit),
            available: stat.f_bavail.saturating_mul(unit),
        },
        ..ProbeResult::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn udev_escapes_decode() {
        assert_eq!(unescape_udev("My\\x20Disk"), "My Disk");
        assert_eq!(unescape_udev("plain"), "plain");
    }

    #[test]
    fn the_root_file_system_is_listed_as_the_system_volume() {
        let text = std::fs::read_to_string("/proc/self/mountinfo").unwrap();
        let root_is_real = MountEntry::parse_all(&text).iter().any(|e| {
            e.mount_point == "/" && super::super::mountinfo::classify(&e.fs_type).is_some()
        });
        if !root_is_real {
            eprintln!("skipped: / is not a real file system here (container overlay)");
            return;
        }
        let list = Volumes::new().list(Duration::from_secs(2));
        assert!(
            list.volumes.first().is_some_and(|v| v.is_system),
            "{list:?}"
        );
    }
}
