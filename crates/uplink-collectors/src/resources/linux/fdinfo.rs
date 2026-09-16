//! Per-process GPU engine time from DRM fdinfo
//! (`/proc/<pid>/fdinfo/<fd>`), keyed by `drm-engine-*` lines (i915/xe/
//! amdgpu all use this convention). Only ever read for processes actually
//! requested (top-N/on-demand) - never the whole process list at sample
//! cadence, per the plan's per-process-read budget.

use std::collections::HashMap;
use std::path::Path;

/// One fdinfo file's DRM fields.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DrmFdInfo {
    pub driver: Option<String>,
    /// `drm-engine-<name>` -> nanoseconds of engine time (cumulative).
    pub engines: HashMap<String, u64>,
}

/// Parses one `/proc/<pid>/fdinfo/<fd>` file's contents. Lines this crate
/// doesn't recognise (`pos:`, `flags:`, `drm-memory-*`, ...) are ignored.
pub fn parse_fdinfo(content: &str) -> DrmFdInfo {
    let mut info = DrmFdInfo::default();
    for line in content.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        if key == "drm-driver" {
            info.driver = Some(value.to_string());
        } else if let Some(engine) = key.strip_prefix("drm-engine-") {
            // Values look like `1234567890 ns`.
            if let Some(ns) = value.split_whitespace().next().and_then(|s| s.parse().ok()) {
                info.engines.insert(engine.to_string(), ns);
            }
        }
    }
    info
}

/// Sums every `drm-engine-*` value across all of a process's open DRM fds.
/// Multiple fds against the same device are common (one per queue/context),
/// so totals - not per-fd values - are what should feed a rate counter.
pub fn total_engine_ns(fd_infos: &[DrmFdInfo]) -> u64 {
    fd_infos
        .iter()
        .filter(|info| info.driver.is_some())
        .flat_map(|info| info.engines.values())
        .sum()
}

/// Reads every `/proc/<pid>/fdinfo/<fd>` for `pid`, returning the DRM ones
/// (non-DRM fds - sockets, regular files - parse to an all-`None`/empty
/// [`DrmFdInfo`] and are filtered out here).
pub fn read_process_fdinfo(proc_root: &Path, pid: u32) -> Vec<DrmFdInfo> {
    let dir = proc_root.join(pid.to_string()).join("fdinfo");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
        .map(|content| parse_fdinfo(&content))
        .filter(|info| info.driver.is_some())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_amdgpu_fdinfo_fixture() {
        let fixture = include_str!("../../../tests/fixtures/resources/fdinfo_amdgpu");
        let info = parse_fdinfo(fixture);
        assert_eq!(info.driver.as_deref(), Some("amdgpu"));
        assert_eq!(info.engines.get("gfx"), Some(&1_234_567_890));
        assert_eq!(info.engines.get("compute"), Some(&0));
    }

    #[test]
    fn parses_i915_fdinfo_fixture() {
        let fixture = include_str!("../../../tests/fixtures/resources/fdinfo_i915");
        let info = parse_fdinfo(fixture);
        assert_eq!(info.driver.as_deref(), Some("i915"));
        assert_eq!(info.engines.get("render"), Some(&42));
    }

    #[test]
    fn non_drm_fdinfo_has_no_driver() {
        let info = parse_fdinfo("pos:\t0\nflags:\t02100002\nmnt_id:\t25\nino:\t47\n");
        assert_eq!(info.driver, None);
        assert!(info.engines.is_empty());
    }

    #[test]
    fn sums_engine_time_across_fds_ignoring_non_drm() {
        let drm_a = parse_fdinfo(include_str!(
            "../../../tests/fixtures/resources/fdinfo_amdgpu"
        ));
        let non_drm = parse_fdinfo("pos:\t0\n");
        assert_eq!(total_engine_ns(&[drm_a, non_drm]), 1_234_567_890);
    }

    #[test]
    fn missing_process_yields_no_fdinfo() {
        assert!(read_process_fdinfo(Path::new("/does/not/exist/uplink-fdinfo-test"), 1).is_empty());
    }
}
