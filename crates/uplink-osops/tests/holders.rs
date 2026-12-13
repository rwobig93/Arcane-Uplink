//! Holder matching over a recorded `/proc` tree, plus live lookups against
//! files this test holds open in a child process.
#![allow(clippy::unwrap_used)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use uplink_osops::holders::procscan::{scan_holders, FdFile, ProcDenied, ProcSource};
use uplink_osops::holders::{HolderKind, HolderLimit};
use uplink_osops::StartTime;

/// `tests/fixtures/proc/<pid>/{stat,fd,cwd,root,exe,maps,cgroup}.txt`; an
/// `unreadable.txt` marker stands for a process of another user.
struct FixtureProc {
    root: PathBuf,
}

impl FixtureProc {
    fn new() -> Self {
        Self {
            root: Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/proc"),
        }
    }

    fn read(&self, pid: u32, name: &str) -> Option<String> {
        std::fs::read_to_string(self.root.join(pid.to_string()).join(format!("{name}.txt"))).ok()
    }
}

impl ProcSource for FixtureProc {
    fn pids(&self) -> Vec<u32> {
        let mut pids: Vec<u32> = std::fs::read_dir(&self.root)
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().to_str()?.parse().ok())
            .collect();
        pids.sort_unstable();
        pids
    }

    fn stat(&self, pid: u32) -> Option<String> {
        self.read(pid, "stat")
    }

    fn fds(&self, pid: u32) -> Result<Vec<(u32, String)>, ProcDenied> {
        if self.read(pid, "unreadable").is_some() {
            return Err(ProcDenied);
        }
        Ok(self
            .read(pid, "fd")
            .unwrap_or_default()
            .lines()
            .filter_map(|line| {
                let (fd, link) = line.split_once(' ')?;
                Some((fd.parse().ok()?, link.to_string()))
            })
            .collect())
    }

    fn link(&self, pid: u32, name: &str) -> Option<String> {
        self.read(pid, name).map(|text| text.trim_end().to_string())
    }

    fn maps(&self, pid: u32) -> Option<String> {
        self.read(pid, "maps")
    }

    fn cgroup(&self, pid: u32) -> Option<String> {
        self.read(pid, "cgroup")
    }

    fn user(&self, _pid: u32) -> Option<String> {
        Some("alice".into())
    }

    fn fd_file(&self, _pid: u32, _fd: u32) -> Option<FdFile> {
        None
    }

    fn own_pid(&self) -> u32 {
        u32::MAX
    }
}

#[test]
fn a_folder_target_matches_what_is_inside_it_and_not_its_siblings() {
    let report = scan_holders(
        &FixtureProc::new(),
        &["/data/a".to_string()],
        &AtomicBool::new(false),
    );
    let pids: Vec<u32> = report.holders.iter().map(|h| h.pid).collect();
    assert_eq!(pids, [100, 300, 500], "{report:#?}");

    let editor = &report.holders[0];
    assert_eq!(editor.kind, HolderKind::OpenFile);
    assert_eq!(editor.paths, ["/data/a/report.txt"]);
    assert_eq!(editor.start, StartTime::NativeTicks(5000));
    assert_eq!(editor.exe_path.as_deref(), Some("/usr/bin/editor"));

    assert_eq!(report.holders[1].kind, HolderKind::WorkingDirectory);
    let player = &report.holders[2];
    assert_eq!(player.kind, HolderKind::MappedImage);
    assert_eq!(player.paths, ["/data/a/lib with space.so"]);
    assert_eq!(player.services, ["player.service"]);
}

#[test]
fn kernel_threads_are_skipped_and_unreadable_processes_counted() {
    let report = scan_holders(
        &FixtureProc::new(),
        &["/data/a".to_string()],
        &AtomicBool::new(false),
    );
    assert!(report.holders.iter().all(|h| h.pid != 2));
    assert_eq!(report.limits, [HolderLimit::OtherUsersHidden { count: 1 }]);
}

#[test]
fn a_deleted_mapping_matches_after_its_suffix_is_stripped() {
    let report = scan_holders(
        &FixtureProc::new(),
        &["/data/b/lib with space.so".to_string()],
        &AtomicBool::new(false),
    );
    assert_eq!(report.holders.len(), 1);
    assert_eq!(report.holders[0].kind, HolderKind::MappedImage);
}

#[cfg(windows)]
mod live_windows {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    use super::common::{scratch, write};
    use super::*;
    use uplink_osops::holders::HolderQuery;
    use uplink_osops::path::LocalPath;

    /// Starts PowerShell holding `file` open without delete sharing, and
    /// waits until it says so.
    fn hold(file: &Path) -> std::process::Child {
        let script = format!(
            "$s = [System.IO.File]::Open('{}', 'Open', 'Read', 'Read'); [Console]::Out.WriteLine('ready'); [Console]::Out.Flush(); Start-Sleep -Seconds 60",
            file.display()
        );
        let mut child = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn powershell");
        let mut line = String::new();
        BufReader::new(child.stdout.as_mut().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line.trim(), "ready");
        child
    }

    #[test]
    fn restart_manager_reports_the_child_for_a_file_and_its_folder() {
        let dir = scratch("holders");
        let file = dir.join("folder/held.txt");
        write(&file, 10);
        write(&dir.join("folder/free.txt"), 10);
        let mut child = hold(&file);

        let file_target = LocalPath::parse(&file.to_string_lossy()).unwrap();
        let report = HolderQuery::new(&[file_target]).find(&AtomicBool::new(false));
        let found = report.holders.iter().find(|h| h.pid == child.id());
        assert!(found.is_some(), "{report:#?}");
        assert_eq!(found.unwrap().kind, HolderKind::OpenFile);
        assert!(report
            .limits
            .contains(&HolderLimit::FolderBrowsingNotDetected));

        let folder = LocalPath::parse(&dir.join("folder").to_string_lossy()).unwrap();
        let report = HolderQuery::new(&[folder]).find(&AtomicBool::new(false));
        assert_eq!(report.scanned_files, 2);
        let found = report.holders.iter().find(|h| h.pid == child.id());
        assert!(found.is_some(), "{report:#?}");
        assert!(found.unwrap().paths[0].starts_with("One or more files in"));

        child.kill().ok();
        child.wait().ok();
    }
}

#[cfg(target_os = "linux")]
mod live_linux {
    use std::io::Write;
    use std::process::Command;

    use super::common::{scratch, write};
    use super::*;
    use uplink_osops::holders::{DeletedOpenScan, HolderQuery};
    use uplink_osops::path::LocalPath;

    #[test]
    fn a_child_holding_a_file_is_reported() {
        let dir = scratch("holders");
        let file = dir.join("held.txt");
        write(&file, 10);
        let mut child = Command::new("sh")
            .args(["-c", &format!("exec 3<'{}'; sleep 30", file.display())])
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));
        let target = LocalPath::parse(&dir.to_string_lossy()).unwrap();
        let report = HolderQuery::new(&[target]).find(&AtomicBool::new(false));
        let found = report.holders.iter().find(|h| h.pid == child.id());
        assert_eq!(
            found.map(|h| h.kind),
            Some(HolderKind::OpenFile),
            "{report:#?}"
        );
        child.kill().ok();
        child.wait().ok();
    }

    #[test]
    fn a_deleted_open_file_is_listed_with_this_process() {
        let dir = scratch("deleted-open");
        let path = dir.join("gone.bin");
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(&vec![7u8; 256 * 1024]).unwrap();
        file.sync_all().unwrap();
        std::fs::remove_file(&path).unwrap();
        let list = DeletedOpenScan::run(&AtomicBool::new(false)).unwrap();
        let entry = list
            .iter()
            .find(|e| e.path == path.to_string_lossy())
            .expect("listed");
        assert!(entry.bytes >= 256 * 1024);
        assert!(entry.holders.iter().any(|h| h.pid == std::process::id()));
        drop(file);
    }
}
