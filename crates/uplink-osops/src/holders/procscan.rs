//! Linux holder and deleted-but-open scans over `/proc`. The `/proc` reads
//! sit behind [`ProcSource`] so the matching logic is tested on every host
//! against a fixture tree.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};

use super::{
    prefix_match, strip_deleted_suffix, DeletedOpen, Holder, HolderKind, HolderLimit, HolderReport,
    OpenFd, MAX_DELETED_OPEN, MAX_PATHS_PER_HOLDER,
};
use crate::proc_stat::ProcStat;
use crate::start_time::StartTime;

/// The process cannot be inspected by this caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcDenied;

/// What `stat` through `/proc/<pid>/fd/<n>` says about an open file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FdFile {
    pub dev: u64,
    pub ino: u64,
    pub links: u64,
    pub allocated_bytes: u64,
    pub regular: bool,
}

/// Read access to `/proc`.
pub trait ProcSource {
    fn pids(&self) -> Vec<u32>;
    fn stat(&self, pid: u32) -> Option<String>;
    /// `(fd, link text)` for every open descriptor.
    fn fds(&self, pid: u32) -> Result<Vec<(u32, String)>, ProcDenied>;
    /// The `cwd`, `root` or `exe` link.
    fn link(&self, pid: u32, name: &str) -> Option<String>;
    fn maps(&self, pid: u32) -> Option<String>;
    fn cgroup(&self, pid: u32) -> Option<String>;
    fn user(&self, pid: u32) -> Option<String>;
    fn fd_file(&self, pid: u32, fd: u32) -> Option<FdFile>;
    /// The scanning process, which is left out.
    fn own_pid(&self) -> u32;
}

/// The path column of a `/proc/<pid>/maps` line, which may contain spaces.
pub fn parse_maps_path(line: &str) -> Option<&str> {
    let mut rest = line;
    for _ in 0..5 {
        rest = rest.trim_start();
        let end = rest.find(char::is_whitespace)?;
        rest = &rest[end..];
    }
    let path = rest.trim_start();
    path.starts_with('/').then_some(path)
}

/// The systemd service a process belongs to, from its cgroup.
pub fn parse_cgroup_service(cgroup: &str) -> Option<String> {
    cgroup.lines().find_map(|line| {
        let path = line.strip_prefix("0::")?;
        if !path.starts_with("/system.slice/") {
            return None;
        }
        path.rsplit('/')
            .find(|part| part.ends_with(".service"))
            .map(str::to_string)
    })
}

fn rank(kind: HolderKind) -> u8 {
    match kind {
        HolderKind::MappedImage => 3,
        HolderKind::OpenFile => 2,
        HolderKind::WorkingDirectory => 1,
        HolderKind::Other => 0,
    }
}

/// One pass over `/proc`, matching every descriptor, the working and root
/// folders, the executable and the mapped files against `targets` (folder
/// targets match anything below them).
pub fn scan_holders(
    source: &dyn ProcSource,
    targets: &[String],
    cancel: &AtomicBool,
) -> HolderReport {
    let mut report = HolderReport::default();
    let mut hidden = 0u64;
    let matched = |path: &str| -> bool {
        let (path, _) = strip_deleted_suffix(path);
        targets
            .iter()
            .any(|target| prefix_match(path, target, false))
    };
    for pid in source.pids() {
        if cancel.load(Ordering::Relaxed) {
            report.truncated = true;
            break;
        }
        if pid == source.own_pid() {
            continue;
        }
        let Some(stat) = source.stat(pid).as_deref().and_then(ProcStat::parse) else {
            continue;
        };
        if stat.is_kernel_thread() || stat.has_exited() {
            continue;
        }
        let fds = match source.fds(pid) {
            Ok(fds) => fds,
            Err(ProcDenied) => {
                hidden += 1;
                continue;
            }
        };
        let mut kind: Option<HolderKind> = None;
        let mut paths: Vec<String> = Vec::new();
        let mut note = |found: HolderKind, path: &str, kind: &mut Option<HolderKind>| {
            if kind.is_none_or(|current| rank(found) > rank(current)) {
                *kind = Some(found);
            }
            let (path, _) = strip_deleted_suffix(path);
            if paths.len() < MAX_PATHS_PER_HOLDER && !paths.iter().any(|p| p == path) {
                paths.push(path.to_string());
            }
        };
        for (_, link) in &fds {
            if matched(link) {
                note(HolderKind::OpenFile, link, &mut kind);
            }
        }
        report.scanned_files += fds.len() as u64;
        for (name, found) in [
            ("cwd", HolderKind::WorkingDirectory),
            ("root", HolderKind::Other),
            ("exe", HolderKind::MappedImage),
        ] {
            if let Some(link) = source.link(pid, name).filter(|link| matched(link)) {
                note(found, &link, &mut kind);
            }
        }
        if let Some(maps) = source.maps(pid) {
            for path in maps.lines().filter_map(parse_maps_path) {
                if matched(path) {
                    note(HolderKind::MappedImage, path, &mut kind);
                }
            }
        }
        let Some(kind) = kind else {
            continue;
        };
        report.holders.push(Holder {
            pid,
            start: StartTime::NativeTicks(stat.start_ticks),
            name: stat.comm.clone(),
            exe_path: source
                .link(pid, "exe")
                .map(|exe| strip_deleted_suffix(&exe).0.to_string()),
            user: source.user(pid),
            services: source
                .cgroup(pid)
                .as_deref()
                .and_then(parse_cgroup_service)
                .into_iter()
                .collect(),
            kind,
            paths,
            critical: false,
        });
    }
    if hidden > 0 {
        report
            .limits
            .push(HolderLimit::OtherUsersHidden { count: hidden });
    }
    report
}

/// One open descriptor of a deleted file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletedRecord {
    pub path: String,
    pub file: FdFile,
    pub holder: OpenFd,
}

/// Every descriptor whose link ends in ` (deleted)` and whose file has no
/// links left.
pub fn scan_deleted_open(source: &dyn ProcSource, cancel: &AtomicBool) -> Vec<DeletedOpen> {
    let mut records = Vec::new();
    for pid in source.pids() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Some(stat) = source.stat(pid).as_deref().and_then(ProcStat::parse) else {
            continue;
        };
        if stat.is_kernel_thread() {
            continue;
        }
        let Ok(fds) = source.fds(pid) else {
            continue;
        };
        for (fd, link) in fds {
            let (path, deleted) = strip_deleted_suffix(&link);
            if !deleted || !path.starts_with('/') {
                continue;
            }
            let Some(file) = source.fd_file(pid, fd) else {
                continue;
            };
            records.push(DeletedRecord {
                path: path.to_string(),
                file,
                holder: OpenFd {
                    pid,
                    start: StartTime::NativeTicks(stat.start_ticks),
                    name: stat.comm.clone(),
                    fd,
                },
            });
        }
    }
    aggregate_deleted(records)
}

/// Keeps regular files with no links left, one entry per `(dev, inode)`
/// listing every holder, largest first, at most [`MAX_DELETED_OPEN`].
pub fn aggregate_deleted(records: Vec<DeletedRecord>) -> Vec<DeletedOpen> {
    let mut by_inode: BTreeMap<(u64, u64), DeletedOpen> = BTreeMap::new();
    for record in records {
        if !record.file.regular || record.file.links != 0 {
            continue;
        }
        let entry = by_inode
            .entry((record.file.dev, record.file.ino))
            .or_insert_with(|| DeletedOpen {
                path: record.path.clone(),
                bytes: record.file.allocated_bytes,
                holders: Vec::new(),
            });
        if !entry.holders.contains(&record.holder) {
            entry.holders.push(record.holder);
        }
    }
    let mut list: Vec<DeletedOpen> = by_inode.into_values().collect();
    list.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
    list.truncate(MAX_DELETED_OPEN);
    list
}

/// The live `/proc`.
#[cfg(target_os = "linux")]
pub struct SystemProc;

#[cfg(target_os = "linux")]
impl SystemProc {
    fn users() -> &'static std::collections::HashMap<u32, String> {
        static USERS: std::sync::OnceLock<std::collections::HashMap<u32, String>> =
            std::sync::OnceLock::new();
        USERS.get_or_init(|| {
            std::fs::read_to_string("/etc/passwd")
                .unwrap_or_default()
                .lines()
                .filter_map(|line| {
                    let mut fields = line.split(':');
                    let name = fields.next()?;
                    let uid = fields.nth(1)?.parse().ok()?;
                    Some((uid, name.to_string()))
                })
                .collect()
        })
    }
}

#[cfg(target_os = "linux")]
impl ProcSource for SystemProc {
    fn pids(&self) -> Vec<u32> {
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
            .collect()
    }

    fn stat(&self, pid: u32) -> Option<String> {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()
    }

    fn fds(&self, pid: u32) -> Result<Vec<(u32, String)>, ProcDenied> {
        let entries = std::fs::read_dir(format!("/proc/{pid}/fd")).map_err(|_| ProcDenied)?;
        Ok(entries
            .flatten()
            .filter_map(|entry| {
                let fd = entry.file_name().to_str()?.parse().ok()?;
                let link = std::fs::read_link(entry.path()).ok()?;
                Some((fd, link.to_string_lossy().into_owned()))
            })
            .collect())
    }

    fn link(&self, pid: u32, name: &str) -> Option<String> {
        std::fs::read_link(format!("/proc/{pid}/{name}"))
            .ok()
            .map(|link| link.to_string_lossy().into_owned())
    }

    fn maps(&self, pid: u32) -> Option<String> {
        std::fs::read_to_string(format!("/proc/{pid}/maps")).ok()
    }

    fn cgroup(&self, pid: u32) -> Option<String> {
        std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()
    }

    fn user(&self, pid: u32) -> Option<String> {
        use std::os::unix::fs::MetadataExt;
        let uid = std::fs::metadata(format!("/proc/{pid}")).ok()?.uid();
        Some(
            Self::users()
                .get(&uid)
                .cloned()
                .unwrap_or_else(|| uid.to_string()),
        )
    }

    fn fd_file(&self, pid: u32, fd: u32) -> Option<FdFile> {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(format!("/proc/{pid}/fd/{fd}")).ok()?;
        Some(FdFile {
            dev: meta.dev(),
            ino: meta.ino(),
            links: meta.nlink(),
            allocated_bytes: meta.blocks() * 512,
            regular: meta.is_file(),
        })
    }

    fn own_pid(&self) -> u32 {
        std::process::id()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_paths_keep_spaces_and_skip_anonymous_regions() {
        let line = "7f12-7f13 r-xp 00000000 08:01 123456                     /opt/my app/lib x.so (deleted)";
        assert_eq!(
            parse_maps_path(line),
            Some("/opt/my app/lib x.so (deleted)")
        );
        assert_eq!(
            parse_maps_path("7ffd-7ffe rw-p 00000000 00:00 0                          [stack]"),
            None
        );
        assert_eq!(parse_maps_path("5555-5556 rw-p 00000000 00:00 0"), None);
    }

    #[test]
    fn services_come_from_the_system_slice() {
        assert_eq!(
            parse_cgroup_service("0::/system.slice/nginx.service\n"),
            Some("nginx.service".into())
        );
        assert_eq!(
            parse_cgroup_service("0::/user.slice/user-1000.slice/session-2.scope\n"),
            None
        );
    }

    #[test]
    fn deleted_files_aggregate_by_inode() {
        let file = |ino, links, bytes| FdFile {
            dev: 1,
            ino,
            links,
            allocated_bytes: bytes,
            regular: true,
        };
        let holder = |pid, fd| OpenFd {
            pid,
            start: StartTime::NativeTicks(5),
            name: "p".into(),
            fd,
        };
        let records = vec![
            DeletedRecord {
                path: "/var/log/big".into(),
                file: file(10, 0, 4096),
                holder: holder(1, 3),
            },
            DeletedRecord {
                path: "/var/log/big".into(),
                file: file(10, 0, 4096),
                holder: holder(2, 7),
            },
            DeletedRecord {
                path: "/tmp/huge".into(),
                file: file(11, 0, 1 << 20),
                holder: holder(3, 4),
            },
            DeletedRecord {
                path: "/tmp/relinked".into(),
                file: file(12, 1, 99),
                holder: holder(4, 4),
            },
        ];
        let list = aggregate_deleted(records);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].path, "/tmp/huge");
        assert_eq!(list[1].holders.len(), 2);
    }
}
