//! SMART health via `smartctl --json=c -H <device>` (privileged only,
//! agent-side; never attempted from the unprivileged UI-process fallback -
//! see `PrivilegeMode`). Reported unavailable when `smartctl` is missing or
//! no disk can be opened (a sandbox hiding `/dev`); a device without a
//! standard SMART status reads `SmartHealth::Unknown` - never a hard
//! collector failure.

use std::collections::HashMap;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use uplink_proto::resources::SmartHealth;

use crate::error::SourceError;

/// Extracts `smart_status.passed` from smartctl's `--json` output without a
/// full JSON parser (this crate has none) - a small, deliberately narrow
/// text scan is enough for the one field callers need.
pub fn parse_smart_status(json: &str) -> SmartHealth {
    let Some(status_start) = json.find("\"smart_status\"") else {
        return SmartHealth::Unknown;
    };
    let Some(passed_rel) = json[status_start..].find("\"passed\"") else {
        return SmartHealth::Unknown;
    };
    let after = &json[status_start + passed_rel + "\"passed\"".len()..];
    let after = after.trim_start();
    let Some(value) = after.strip_prefix(':') else {
        return SmartHealth::Unknown;
    };
    let value = value.trim_start();
    if value.starts_with("true") {
        SmartHealth::Passed
    } else if value.starts_with("false") {
        SmartHealth::Failing
    } else {
        SmartHealth::Unknown
    }
}

/// SMART status changes slowly and a query wakes the disk.
const CACHE_FOR: Duration = Duration::from_secs(10 * 60);
const QUERY_TIMEOUT: Duration = Duration::from_secs(10);
/// How often disk access is checked again while there is none.
const ACCESS_CHECK_EVERY: Duration = Duration::from_secs(10 * 60);

/// Runs `command` and returns its stdout, killing it after `timeout`.
fn run_bounded(mut command: Command, timeout: Duration) -> Result<String, SourceError> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + timeout;
    // The short report fits the pipe buffer, so it can be read after exit.
    while child.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(SourceError::Unavailable("smartctl timed out".into()));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut stdout = Vec::new();
    if let Some(mut pipe) = child.stdout.take() {
        pipe.read_to_end(&mut stdout)?;
    }
    Ok(String::from_utf8_lossy(&stdout).into_owned())
}

fn query_smart_health(device: &Path) -> SmartHealth {
    let mut command = Command::new("smartctl");
    command.arg("--json=c").arg("-H").arg(device);
    run_bounded(command, QUERY_TIMEOUT)
        .map_or(SmartHealth::Unknown, |json| parse_smart_status(&json))
}

/// Whether the device node exists and may be opened.
fn can_open(device: &Path) -> bool {
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(device)
        .is_ok()
}

fn smartctl_installed() -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join("smartctl").is_file()))
}

/// The device nodes of the block devices backed by hardware.
fn disk_devices(sys_root: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(sys_root.join("block"))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| entry.path().join("device").exists())
        .map(|entry| Path::new("/dev").join(entry.file_name()))
        .collect()
}

#[derive(Debug, Clone, Copy)]
struct Reading {
    health: SmartHealth,
    /// When the last query started.
    queried: Instant,
    running: bool,
}

type Query = fn(&Path) -> SmartHealth;

/// Per-disk SMART verdicts, refreshed off the sampling thread.
pub struct SmartMonitor {
    capable: bool,
    available: bool,
    access_checked: Instant,
    sys_root: PathBuf,
    readings: Arc<Mutex<HashMap<String, Reading>>>,
    query: Query,
}

impl SmartMonitor {
    /// `capable` is false for a caller that must never query disks.
    pub fn new(capable: bool, sys_root: PathBuf, now: Instant) -> Self {
        let mut monitor = Self {
            capable,
            available: false,
            access_checked: now,
            sys_root,
            readings: Arc::default(),
            query: query_smart_health,
        };
        monitor.check_access(now);
        monitor
    }

    fn check_access(&mut self, now: Instant) {
        self.access_checked = now;
        self.available = self.capable
            && smartctl_installed()
            && disk_devices(&self.sys_root).iter().any(|d| can_open(d));
    }

    pub fn is_available(&self) -> bool {
        self.available
    }

    /// Looks again for disk access if there was none.
    pub fn refresh_access(&mut self, now: Instant) {
        if !self.available && now.duration_since(self.access_checked) >= ACCESS_CHECK_EVERY {
            self.check_access(now);
        }
    }

    /// The last verdict for `device`, `None` when SMART is unavailable and
    /// `Unknown` until the first query ends.
    pub fn health(&mut self, device: &str, now: Instant) -> Option<SmartHealth> {
        if !self.available {
            return None;
        }
        let Ok(mut readings) = self.readings.lock() else {
            return Some(SmartHealth::Unknown);
        };
        let previous = readings.get(device).copied();
        let health = previous.map_or(SmartHealth::Unknown, |r| r.health);
        if previous.is_none_or(|r| !r.running && now.duration_since(r.queried) >= CACHE_FOR) {
            let mut reading = Reading {
                health,
                queried: now,
                running: true,
            };
            readings.insert(device.to_string(), reading);
            let (shared, query, name) = (self.readings.clone(), self.query, device.to_string());
            let spawned = std::thread::Builder::new()
                .name("resources.smart".into())
                .spawn(move || {
                    reading.health = query(Path::new(&name));
                    reading.running = false;
                    if let Ok(mut readings) = shared.lock() {
                        readings.insert(name, reading);
                    }
                });
            if spawned.is_err() {
                reading.running = false;
                readings.insert(device.to_string(), reading);
            }
        }
        Some(health)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    #[test]
    fn parses_passed_status() {
        let fixture = include_str!("../../../tests/fixtures/resources/smartctl_passed.json");
        assert_eq!(parse_smart_status(fixture), SmartHealth::Passed);
    }

    #[test]
    fn parses_failing_status() {
        let fixture = include_str!("../../../tests/fixtures/resources/smartctl_failing.json");
        assert_eq!(parse_smart_status(fixture), SmartHealth::Failing);
    }

    #[test]
    fn unknown_when_field_missing() {
        assert_eq!(parse_smart_status("{}"), SmartHealth::Unknown);
    }

    #[test]
    fn a_hanging_command_is_killed_at_the_timeout() {
        let mut command = Command::new("sleep");
        command.arg("30");
        let started = Instant::now();
        assert!(run_bounded(command, Duration::from_millis(100)).is_err());
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn blocked_disks_read_as_unavailable() {
        let now = Instant::now();
        let mut monitor = SmartMonitor::new(true, PathBuf::from("/nonexistent"), now);
        assert!(!monitor.is_available());
        assert_eq!(monitor.health("/dev/sda", now), None);
    }

    #[test]
    fn a_verdict_is_reused_for_minutes() {
        static QUERIES: AtomicU32 = AtomicU32::new(0);
        fn passed(_: &Path) -> SmartHealth {
            QUERIES.fetch_add(1, Ordering::SeqCst);
            SmartHealth::Passed
        }
        let now = Instant::now();
        let mut monitor = SmartMonitor::new(false, PathBuf::from("/sys"), now);
        (monitor.available, monitor.query) = (true, passed);
        assert_eq!(monitor.health("/dev/sda", now), Some(SmartHealth::Unknown));
        while monitor.health("/dev/sda", now) != Some(SmartHealth::Passed) {
            std::thread::sleep(Duration::from_millis(5));
        }
        monitor.health("/dev/sda", now + CACHE_FOR - Duration::from_secs(1));
        assert_eq!(QUERIES.load(Ordering::SeqCst), 1);
        monitor.health("/dev/sda", now + CACHE_FOR);
        while QUERIES.load(Ordering::SeqCst) < 2 {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
