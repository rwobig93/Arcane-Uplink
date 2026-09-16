//! Per-systemd-unit cgroup v2 pressure (`<cgroup_root>/<unit>/{cpu,memory,io}.pressure`).
//! Same file format as `/proc/pressure/*`, so parsing is reused from
//! [`super::psi`].
//!
//! `uplink_proto::resources::ResourceSnapshot`/`PressureStats` (frozen,
//! owned by the contracts step - not edited here) currently only carry
//! system-wide pressure, with no per-unit breakdown field. This module is
//! implemented and unit-tested against recorded fixtures now so a later
//! item can surface it once a wire field exists; the sampler does not call
//! it yet, which is why [`read_unit_pressure`] is allowed to look unused.

use std::path::{Path, PathBuf};

use super::psi::{parse_pressure_file, PressureFile};

/// Default cgroup v2 mount point.
#[allow(dead_code)]
pub const DEFAULT_CGROUP_ROOT: &str = "/sys/fs/cgroup";

/// `<cgroup_root>/<unit>/<kind>.pressure`, e.g.
/// `unit_pressure_path("uplink-agent.service", "cpu")` ->
/// `/sys/fs/cgroup/uplink-agent.service/cpu.pressure`.
pub fn unit_pressure_path(cgroup_root: &Path, unit: &str, kind: &str) -> PathBuf {
    cgroup_root.join(unit).join(format!("{kind}.pressure"))
}

#[allow(dead_code)]
pub fn read_unit_pressure(cgroup_root: &Path, unit: &str, kind: &str) -> Option<PressureFile> {
    std::fs::read_to_string(unit_pressure_path(cgroup_root, unit, kind))
        .ok()
        .map(|content| parse_pressure_file(&content))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_expected_unit_pressure_path() {
        let path = unit_pressure_path(Path::new("/sys/fs/cgroup"), "uplink-agent.service", "io");
        assert_eq!(
            path,
            PathBuf::from("/sys/fs/cgroup/uplink-agent.service/io.pressure")
        );
    }

    #[test]
    fn reads_and_parses_a_real_unit_pressure_fixture() {
        // Reuses the system-wide memory fixture: the file format is
        // identical whether read from `/proc/pressure/memory` or a cgroup's
        // `memory.pressure`.
        let content =
            include_str!("../../../tests/fixtures/resources/proc_pressure_memory").to_string();
        let file = parse_pressure_file(&content);
        assert!(file.some.is_some());
        assert!(file.full.is_some());
    }

    #[test]
    fn missing_unit_yields_none() {
        let dir = std::env::temp_dir().join("uplink-uplink-cgroup-test-missing");
        assert_eq!(
            read_unit_pressure(&dir, "does-not-exist.service", "cpu"),
            None
        );
    }
}
