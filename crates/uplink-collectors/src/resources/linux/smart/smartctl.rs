//! Runs `smartctl` for the disks of this machine. Only the root helper
//! (`uplink-agent smart-helper`) does this; the agent has no access to disks.

use std::collections::BTreeMap;
use std::io::{Error, ErrorKind, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use uplink_proto::resources::SmartUnknownReason;

use super::sys_block::SysBlock;

/// Root starts this file, so it is never looked up by name.
pub const SMARTCTL: &str = "/usr/sbin/smartctl";
const QUERY_TIMEOUT: Duration = Duration::from_secs(10);
/// Disks asked at the same time.
const PARALLEL: usize = 8;
/// Exit status for a disk in standby. `smartctl` itself never sets both low
/// bits; its default of 2 also means that the disk could not be opened.
const ASLEEP: i32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiskHealth {
    Passed,
    Failing,
    Unknown(SmartUnknownReason),
}

/// Health by kernel disk name (`sda`).
pub type DiskReport = BTreeMap<String, DiskHealth>;

/// Asks every disk that can report its health.
pub fn read_disks() -> std::io::Result<DiskReport> {
    let tool = std::fs::metadata(SMARTCTL)?;
    if !only_root_can_change(tool.uid(), tool.mode()) {
        return Err(Error::new(
            ErrorKind::PermissionDenied,
            format!("{SMARTCTL} can be changed by others than root"),
        ));
    }
    Ok(ask_all(&SysBlock::new(PathBuf::from("/sys")), ask))
}

fn only_root_can_change(uid: u32, mode: u32) -> bool {
    uid == 0 && mode & 0o022 == 0
}

fn ask_all(sys: &SysBlock, ask: fn(&str, &str) -> DiskHealth) -> DiskReport {
    let mut report = DiskReport::new();
    for batch in sys.readable_disks().chunks(PARALLEL) {
        std::thread::scope(|scope| {
            let asked: Vec<_> = batch
                .iter()
                .map(|(disk, kind)| {
                    let answer = scope.spawn(move || {
                        if sys.is_suspended(disk) {
                            DiskHealth::Unknown(SmartUnknownReason::Asleep)
                        } else {
                            ask(disk, kind)
                        }
                    });
                    (disk, answer)
                })
                .collect();
            for (disk, answer) in asked {
                let failed = DiskHealth::Unknown(SmartUnknownReason::NoAnswer);
                report.insert(disk.clone(), answer.join().unwrap_or(failed));
            }
        });
    }
    report
}

fn ask(disk: &str, kind: &str) -> DiskHealth {
    match run_bounded(command(disk, kind), QUERY_TIMEOUT) {
        Ok((exit, json)) => verdict(exit, &json),
        Err(err) => {
            tracing::warn!(disk, %err, "smartctl failed");
            DiskHealth::Unknown(SmartUnknownReason::NoAnswer)
        }
    }
}

fn command(disk: &str, kind: &str) -> Command {
    let mut command = Command::new(SMARTCTL);
    command
        .args(["--json=c", "-H", "-n"])
        .arg(format!("standby,{ASLEEP}"))
        .args(["-d", kind])
        .arg(Path::new("/dev").join(disk))
        .env_clear()
        .current_dir("/");
    command
}

/// Runs `command` and returns its exit status and stdout. A command that is
/// still running after `timeout` is killed but not waited for: a disk that
/// stopped answering can keep it in the kernel, and the others still have to
/// be reported.
fn run_bounded(mut command: Command, timeout: Duration) -> std::io::Result<(Option<i32>, String)> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + timeout;
    // The short report fits the pipe buffer, so it can be read after exit.
    let exit = loop {
        if let Some(status) = child.try_wait()? {
            break status.code();
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            return Err(ErrorKind::TimedOut.into());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut stdout = Vec::new();
    if let Some(mut pipe) = child.stdout.take() {
        pipe.read_to_end(&mut stdout)?;
    }
    Ok((exit, String::from_utf8_lossy(&stdout).into_owned()))
}

/// Reads the answer of `smartctl -H -n standby,3` (smartctl(8), EXIT STATUS).
fn verdict(exit: Option<i32>, json: &str) -> DiskHealth {
    use SmartUnknownReason::{Asleep, NoAnswer, OpenFailed, Unsupported};
    let report: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
    let passed = report["smart_status"]["passed"].as_bool();
    match (exit, passed) {
        // smartctl also reports SLEEP when the power check itself failed, and
        // STANDBY when the disk said so.
        (Some(ASLEEP), _) if json.contains("in SLEEP mode") => DiskHealth::Unknown(NoAnswer),
        (Some(ASLEEP), _) => DiskHealth::Unknown(Asleep),
        (_, Some(true)) => DiskHealth::Passed,
        (_, Some(false)) => DiskHealth::Failing,
        (Some(status), None) if status & 1 != 0 => DiskHealth::Unknown(NoAnswer),
        (Some(status), None) if status & 2 != 0 => DiskHealth::Unknown(OpenFailed),
        (Some(_), None) => DiskHealth::Unknown(Unsupported),
        (None, None) => DiskHealth::Unknown(NoAnswer),
    }
}

#[cfg(test)]
mod tests {
    use super::super::sys_block::tests::FakeSys;
    use super::*;

    const PASSED: &str = include_str!("../../../../tests/fixtures/resources/smartctl_passed.json");
    const FAILING: &str =
        include_str!("../../../../tests/fixtures/resources/smartctl_failing.json");

    #[test]
    fn a_status_from_the_disk_is_its_verdict() {
        assert_eq!(verdict(Some(0), PASSED), DiskHealth::Passed);
        // Bit 5: an attribute was below its threshold in the past.
        assert_eq!(verdict(Some(32), PASSED), DiskHealth::Passed);
        assert_eq!(verdict(Some(8), FAILING), DiskHealth::Failing);
    }

    #[test]
    fn standby_failed_open_and_unsupported_are_told_apart() {
        use SmartUnknownReason::{Asleep, NoAnswer, OpenFailed, Unsupported};
        let standby =
            r#"{"smartctl":{"messages":[{"string":"Device is in STANDBY mode, exit(3)"}]}}"#;
        let no_power_check =
            r#"{"smartctl":{"messages":[{"string":"Device is in SLEEP mode, exit(3)"}]}}"#;
        for (exit, json, reason) in [
            (Some(3), standby, Asleep),
            (Some(3), "{}", Asleep),
            (Some(3), no_power_check, NoAnswer),
            (Some(2), "{}", OpenFailed),
            (Some(4), "{}", Unsupported),
            (Some(0), "{}", Unsupported),
            (Some(1), "", NoAnswer),
            (None, "", NoAnswer),
        ] {
            assert_eq!(
                verdict(exit, json),
                DiskHealth::Unknown(reason),
                "{exit:?} {json}"
            );
        }
    }

    #[test]
    fn smartctl_starts_from_its_fixed_path_and_never_wakes_a_disk() {
        let command = command("sda", "sat");
        assert_eq!(command.get_program(), "/usr/sbin/smartctl");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            ["--json=c", "-H", "-n", "standby,3", "-d", "sat", "/dev/sda"]
        );
    }

    #[test]
    fn a_tool_others_can_change_is_refused() {
        assert!(only_root_can_change(0, 0o100_755));
        assert!(!only_root_can_change(1000, 0o100_755));
        assert!(!only_root_can_change(0, 0o100_775));
        assert!(!only_root_can_change(0, 0o100_757));
    }

    #[test]
    fn a_suspended_disk_is_not_opened() {
        let sys = FakeSys::new();
        for disk in ["sda", "sdb"] {
            sys.sata(disk);
        }
        sys.write("block/sdb/device/power/runtime_status", "suspended");
        let report = ask_all(&sys.sys(), |disk, _| {
            assert_ne!(disk, "sdb");
            DiskHealth::Passed
        });
        assert_eq!(
            report,
            DiskReport::from([
                ("sda".into(), DiskHealth::Passed),
                (
                    "sdb".into(),
                    DiskHealth::Unknown(SmartUnknownReason::Asleep)
                ),
            ])
        );
    }

    #[test]
    fn a_hanging_command_is_killed_at_the_timeout() {
        let mut command = Command::new("sleep");
        command.arg("30");
        let started = Instant::now();
        assert!(run_bounded(command, Duration::from_millis(100)).is_err());
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}
