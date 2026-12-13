//! Verified termination of child processes this test starts.
#![allow(clippy::unwrap_used)]

mod common;

use std::process::{Child, Command, Stdio};
use std::time::Duration;

use common::now_secs;
use uplink_osops::process::{ProcessError, ProcessHandle, TerminateMode, Termination};
use uplink_osops::StartTime;

fn sleeper() -> (Child, StartTime) {
    #[cfg(windows)]
    let child = Command::new("ping")
        .args(["-n", "60", "127.0.0.1"])
        .stdout(Stdio::null())
        .spawn();
    #[cfg(not(windows))]
    let child = Command::new("sleep")
        .arg("60")
        .stdout(Stdio::null())
        .spawn();
    let child = child.expect("spawn sleeper");
    (child, StartTime::EpochSeconds(now_secs()))
}

fn alive(child: &mut Child) -> bool {
    child.try_wait().expect("try_wait").is_none()
}

#[test]
fn force_ends_the_verified_process() {
    let (mut child, start) = sleeper();
    let handle = ProcessHandle::open(child.id(), start).expect("open child");
    let facts = handle.facts();
    assert_eq!(facts.pid, child.id());
    assert!(facts.exe_path.is_some());
    assert_eq!(
        handle.terminate(TerminateMode::Force, Duration::from_secs(5)),
        Ok(Termination::Exited)
    );
    child.wait().expect("reap");
}

#[test]
fn a_wrong_start_time_refuses_without_ending_it() {
    let (mut child, _) = sleeper();
    let wrong = StartTime::EpochSeconds(now_secs() - 3_600);
    assert_eq!(
        ProcessHandle::open(child.id(), wrong).err(),
        Some(ProcessError::TargetChanged)
    );
    let wrong_ticks = StartTime::NativeTicks(1);
    assert_eq!(
        ProcessHandle::open(child.id(), wrong_ticks).err(),
        Some(ProcessError::TargetChanged)
    );
    std::thread::sleep(Duration::from_millis(100));
    assert!(alive(&mut child), "the process must still be running");
    child.kill().ok();
    child.wait().ok();
}

#[test]
fn an_ended_process_is_not_found() {
    let (mut child, start) = sleeper();
    child.kill().unwrap();
    child.wait().unwrap();
    let result = ProcessHandle::open(child.id(), start);
    assert!(
        matches!(
            result,
            Err(ProcessError::NotFound) | Err(ProcessError::TargetChanged)
        ),
        "{:?}",
        result.err()
    );
}

#[cfg(windows)]
#[test]
fn graceful_is_unsupported_on_windows() {
    let (mut child, start) = sleeper();
    let handle = ProcessHandle::open(child.id(), start).unwrap();
    let error = handle
        .terminate(TerminateMode::Graceful, Duration::from_secs(1))
        .unwrap_err();
    assert!(matches!(error, ProcessError::Unsupported(_)));
    assert!(alive(&mut child));
    child.kill().ok();
    child.wait().ok();
}

#[cfg(target_os = "linux")]
#[test]
fn graceful_reports_still_running_when_sigterm_is_ignored() {
    let mut child = Command::new("sh")
        .args(["-c", "trap '' TERM; sleep 30"])
        .spawn()
        .expect("spawn sh");
    let start = StartTime::EpochSeconds(now_secs());
    std::thread::sleep(Duration::from_millis(200));
    let handle = ProcessHandle::open(child.id(), start).unwrap();
    assert_eq!(
        handle.terminate(TerminateMode::Graceful, Duration::from_millis(300)),
        Ok(Termination::StillRunning)
    );
    assert!(alive(&mut child));
    assert_eq!(
        handle.terminate(TerminateMode::Force, Duration::from_secs(5)),
        Ok(Termination::Exited)
    );
    child.wait().ok();
}

#[cfg(target_os = "linux")]
#[test]
fn graceful_ends_a_cooperative_process() {
    let (mut child, start) = sleeper();
    let handle = ProcessHandle::open(child.id(), start).unwrap();
    assert_eq!(
        handle.terminate(TerminateMode::Graceful, Duration::from_secs(5)),
        Ok(Termination::Exited)
    );
    child.wait().ok();
}
