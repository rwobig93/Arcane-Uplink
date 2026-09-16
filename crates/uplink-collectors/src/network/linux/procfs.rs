//! `/proc` readers and the pure parsers behind them (fixture-tested).
//!
//! Process identity is `(pid, starttime)` from `/proc/<pid>/stat` so PID
//! reuse never merges two processes.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use uplink_core::identity::ProcessKey;

/// `/proc` rooted at a configurable path (fixtures use a temp tree).
#[derive(Debug, Clone)]
pub struct ProcFs {
    root: PathBuf,
}

impl Default for ProcFs {
    fn default() -> Self {
        Self::new("/proc")
    }
}

impl ProcFs {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn pid_path(&self, pid: u32, leaf: &str) -> PathBuf {
        self.root.join(pid.to_string()).join(leaf)
    }

    /// `(pid, starttime)` or `None` once the process is gone.
    pub fn process_key(&self, pid: u32) -> Option<ProcessKey> {
        let stat = fs::read_to_string(self.pid_path(pid, "stat")).ok()?;
        Some(ProcessKey {
            pid,
            start_time_ticks: parse_stat_start_time(&stat)?,
        })
    }

    /// Resolved `/proc/<pid>/exe` target without the ` (deleted)` suffix.
    pub fn exe_path(&self, pid: u32) -> Option<String> {
        let link = fs::read_link(self.pid_path(pid, "exe")).ok()?;
        let link = link.to_string_lossy();
        Some(link.strip_suffix(" (deleted)").unwrap_or(&link).to_string())
    }

    pub fn comm(&self, pid: u32) -> Option<String> {
        let comm = fs::read_to_string(self.pid_path(pid, "comm")).ok()?;
        Some(comm.trim_end().to_string()).filter(|c| !c.is_empty())
    }

    /// Unified-hierarchy cgroup path (`/system.slice/foo.service`).
    pub fn cgroup_path(&self, pid: u32) -> Option<String> {
        parse_cgroup_v2_path(&fs::read_to_string(self.pid_path(pid, "cgroup")).ok()?)
    }

    /// Owner uid of `/proc/<pid>` (the process's effective uid).
    pub fn owner_uid(&self, pid: u32) -> Option<u32> {
        fs::metadata(self.root.join(pid.to_string()))
            .ok()
            .map(|m| m.uid())
    }

    pub fn pids(&self) -> Vec<u32> {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|e| e.file_name().to_str()?.parse().ok())
            .collect()
    }

    /// Socket inodes held open by `pid` (empty when not permitted).
    pub fn socket_inodes(&self, pid: u32) -> Vec<u64> {
        let Ok(entries) = fs::read_dir(self.pid_path(pid, "fd")) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|e| parse_socket_link(&fs::read_link(e.path()).ok()?.to_string_lossy()))
            .collect()
    }

    pub fn self_status(&self) -> Option<String> {
        fs::read_to_string(self.root.join("self/status")).ok()
    }

    pub fn read(&self, relative: &str) -> Option<String> {
        fs::read_to_string(self.root.join(relative)).ok()
    }
}

/// Field 22 (`starttime`, clock ticks since boot) of `/proc/<pid>/stat`.
/// `comm` may contain spaces and parentheses, so fields are counted after
/// the last `)`.
pub fn parse_stat_start_time(stat: &str) -> Option<u64> {
    let rest = &stat[stat.rfind(')')? + 1..];
    // After ')' the first field is #3 (state); starttime is #22.
    rest.split_ascii_whitespace().nth(19)?.parse().ok()
}

/// The `0::<path>` line of `/proc/<pid>/cgroup` (cgroup v2).
pub fn parse_cgroup_v2_path(contents: &str) -> Option<String> {
    contents
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .map(|p| p.trim().to_string())
        .filter(|p| p.starts_with('/'))
}

/// Inode from a `/proc/<pid>/fd/*` link target `socket:[12345]`.
pub fn parse_socket_link(link: &str) -> Option<u64> {
    link.strip_prefix("socket:[")?
        .strip_suffix(']')?
        .parse()
        .ok()
}

/// `CapEff` bitmask from `/proc/<pid>/status`.
pub fn parse_cap_eff(status: &str) -> Option<u64> {
    status_field(status, "CapEff:").and_then(|v| u64::from_str_radix(v, 16).ok())
}

/// Effective uid (second column of `Uid:`) from `/proc/<pid>/status`.
pub fn parse_effective_uid(status: &str) -> Option<u32> {
    status_field(status, "Uid:")?
        .split_ascii_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

fn status_field<'a>(status: &'a str, name: &str) -> Option<&'a str> {
    status
        .lines()
        .find_map(|line| line.strip_prefix(name))
        .map(str::trim)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_time_survives_hostile_comm() {
        let stat = "4242 (evil) proc (x)) S 1 4242 4242 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 987654 1000 10";
        assert_eq!(parse_stat_start_time(stat), Some(987_654));
        assert_eq!(parse_stat_start_time("garbage"), None);
    }

    #[test]
    fn socket_links_and_caps() {
        assert_eq!(parse_socket_link("socket:[27823]"), Some(27_823));
        assert_eq!(parse_socket_link("pipe:[1]"), None);
        let status = "Name:\tx\nUid:\t1000\t0\t0\t0\nCapEff:\t000001c000003000\n";
        assert_eq!(parse_cap_eff(status), Some(0x0000_01c0_0000_3000));
        assert_eq!(parse_effective_uid(status), Some(0));
    }
}
