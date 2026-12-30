//! Disk health (SMART). The agent maps volumes to disks through `/sys`
//! ([`sys_block`]) and asks the root helper behind [`SOCKET_PATH`] for the
//! results; only the helper opens disks and runs `smartctl` ([`smartctl`]).

pub mod smartctl;
mod sys_block;

use std::collections::HashMap;
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use uplink_proto::resources::{SmartDetail, SmartHealth, SmartProblem, SmartUnknownReason};

use self::smartctl::{DiskHealth, DiskReport, SMARTCTL};
use self::sys_block::SysBlock;

/// Where systemd listens for the agent (`arcane-uplink-smart.socket`).
pub const SOCKET_PATH: &str = "/run/arcane-uplink-smart.sock";
/// Disk health changes slowly.
const CHECK_EVERY: Duration = Duration::from_secs(10 * 60);
/// systemd closes a second connection at once, so an empty answer usually
/// means that another check is still running.
const RETRY_AFTER: Duration = Duration::from_secs(30);
/// Checks without an answer in a row that count as a broken helper.
const MAX_FAILURES: u32 = 5;
/// Longer than the helper may run (`RuntimeMaxSec=` in its unit).
const ANSWER_TIMEOUT: Duration = Duration::from_secs(130);
const MAX_ANSWER_BYTES: u64 = 1024 * 1024;

/// The helper's answer. It takes no request: connecting is asking.
fn ask_helper() -> std::io::Result<DiskReport> {
    let socket = UnixStream::connect(SOCKET_PATH)?;
    socket.set_read_timeout(Some(ANSWER_TIMEOUT))?;
    let mut answer = Vec::new();
    socket.take(MAX_ANSWER_BYTES).read_to_end(&mut answer)?;
    Ok(serde_json::from_slice(&answer)?)
}

type Ask = fn() -> std::io::Result<DiskReport>;

#[derive(Debug, Default)]
struct Checks {
    disks: DiskReport,
    failures: u32,
    /// Nobody listens on the socket: its file outlives a masked unit.
    turned_off: bool,
    running: bool,
    /// `None` before the first check.
    due: Option<Instant>,
}

impl Checks {
    fn finish(&mut self, answer: std::io::Result<DiskReport>, started: Instant) {
        self.running = false;
        match answer {
            Ok(mut disks) => {
                for (disk, health) in &mut disks {
                    // A sleeping disk is not woken; its last result stays.
                    if *health == DiskHealth::Unknown(SmartUnknownReason::Asleep) {
                        if let Some(last @ (DiskHealth::Passed | DiskHealth::Failing)) =
                            self.disks.get(disk)
                        {
                            *health = *last;
                        }
                    }
                }
                self.disks = disks;
                self.failures = 0;
                self.turned_off = false;
                self.due = Some(started + CHECK_EVERY);
            }
            Err(err) => {
                tracing::debug!(%err, "no answer from the disk health helper");
                self.failures = self.failures.saturating_add(1);
                self.turned_off = err.kind() == std::io::ErrorKind::ConnectionRefused;
                // Asking a closed socket costs nothing, and it may be opened.
                let wait = if self.turned_off || self.failures < MAX_FAILURES {
                    RETRY_AFTER
                } else {
                    CHECK_EVERY
                };
                self.due = Some(started + wait);
            }
        }
    }
}

/// Volume health, refreshed off the sampling thread.
pub struct SmartMonitor {
    /// False for an agent that is not the installed service.
    capable: bool,
    socket: PathBuf,
    tool: PathBuf,
    sys: SysBlock,
    checks: Arc<Mutex<Checks>>,
    /// The disks of each volume and why one is never asked, looked up again
    /// with every check.
    volumes: HashMap<String, Vec<(String, Option<SmartUnknownReason>)>>,
    ask: Ask,
}

impl SmartMonitor {
    pub fn new(capable: bool, sys_root: PathBuf) -> Self {
        Self {
            capable,
            socket: SOCKET_PATH.into(),
            tool: SMARTCTL.into(),
            sys: SysBlock::new(sys_root),
            checks: Arc::default(),
            volumes: HashMap::new(),
            ask: ask_helper,
        }
    }

    fn missing(&self) -> Option<SmartProblem> {
        if !self.capable || !self.socket.exists() {
            Some(SmartProblem::HelperMissing)
        } else if !self.tool.exists() {
            Some(SmartProblem::ToolMissing)
        } else {
            None
        }
    }

    /// Why no health can be read; `None` when it can.
    pub fn problem(&self) -> Option<SmartProblem> {
        self.missing().or_else(|| {
            let checks = self.checks.lock();
            if checks.turned_off {
                Some(SmartProblem::HelperMissing)
            } else {
                (checks.failures >= MAX_FAILURES).then_some(SmartProblem::HelperFailed)
            }
        })
    }

    /// Starts a check when one is due.
    pub fn refresh(&mut self, now: Instant) {
        {
            let mut checks = self.checks.lock();
            if checks.running || checks.due.is_some_and(|due| now < due) {
                return;
            }
            self.volumes.clear();
            if self.missing().is_some() || self.sys.readable_disks().is_empty() {
                checks.due = Some(now + RETRY_AFTER);
                return;
            }
            checks.running = true;
        }
        let (checks, ask) = (self.checks.clone(), self.ask);
        let spawned = std::thread::Builder::new()
            .name("resources.smart".into())
            .spawn(move || {
                let answer = ask();
                checks.lock().finish(answer, now);
            });
        if let Err(err) = spawned {
            self.checks.lock().finish(Err(err), now);
        }
    }

    /// The health of the volume mounted from `device`: the worst of its
    /// disks. `None` while no health can be read.
    pub fn health(&mut self, device: &str) -> Option<(SmartHealth, SmartDetail)> {
        if self.problem().is_some() {
            return None;
        }
        let disks = self.volumes.entry(device.to_owned()).or_insert_with(|| {
            let disks = self.sys.disks_of(device).into_iter();
            disks
                .map(|disk| {
                    let never = self.sys.device_type(&disk).err();
                    (disk, never)
                })
                .collect()
        });
        let checks = self.checks.lock();
        let (health, disk) = disks
            .iter()
            .map(|(disk, never)| {
                let health = match never {
                    Some(reason) => DiskHealth::Unknown(*reason),
                    None => checks
                        .disks
                        .get(disk)
                        .copied()
                        .unwrap_or(DiskHealth::Unknown(SmartUnknownReason::NotChecked)),
                };
                (health, Some(disk.clone()))
            })
            .min_by_key(|(health, _)| match health {
                DiskHealth::Failing => 0,
                DiskHealth::Unknown(_) => 1,
                DiskHealth::Passed => 2,
            })
            .unwrap_or((DiskHealth::Unknown(SmartUnknownReason::NoDisk), None));
        let (health, unknown) = match health {
            DiskHealth::Passed => (SmartHealth::Passed, None),
            DiskHealth::Failing => (SmartHealth::Failing, None),
            DiskHealth::Unknown(reason) => (SmartHealth::Unknown, Some(reason)),
        };
        Some((health, SmartDetail { disk, unknown }))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::sys_block::tests::FakeSys;
    use super::*;

    /// An installed service: socket and `smartctl` are there.
    fn monitor(sys: &FakeSys, ask: Ask) -> SmartMonitor {
        SmartMonitor {
            socket: "/proc/self/exe".into(),
            tool: "/proc/self/exe".into(),
            ask,
            ..SmartMonitor::new(true, sys.root())
        }
    }

    fn no_ask() -> std::io::Result<DiskReport> {
        panic!("the helper was asked");
    }

    fn report(disks: &[(&str, DiskHealth)]) -> std::io::Result<DiskReport> {
        Ok(disks.iter().map(|(d, h)| ((*d).to_owned(), *h)).collect())
    }

    fn unknown(
        disk: Option<&str>,
        reason: SmartUnknownReason,
    ) -> Option<(SmartHealth, SmartDetail)> {
        let detail = SmartDetail {
            disk: disk.map(str::to_owned),
            unknown: Some(reason),
        };
        Some((SmartHealth::Unknown, detail))
    }

    fn known(disk: &str, health: SmartHealth) -> Option<(SmartHealth, SmartDetail)> {
        let detail = SmartDetail {
            disk: Some(disk.to_owned()),
            unknown: None,
        };
        Some((health, detail))
    }

    fn wait(monitor: &SmartMonitor) {
        while monitor.checks.lock().running {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_volume_shows_the_worst_of_its_disks() {
        let sys = FakeSys::new();
        for disk in ["sda", "sdb"] {
            sys.sata(disk);
        }
        sys.disk("pci0/usb2/host6", "sdc", "WD", "Elements");
        sys.mapped("dm-0", "both", &["sda", "sdb"]);
        sys.mapped("dm-1", "mixed", &["sda", "sdc"]);
        sys.mapped("dm-2", "all", &["sda", "sdb", "sdc"]);
        let mut monitor = monitor(&sys, no_ask);
        assert_eq!(
            monitor.health("/dev/sda"),
            unknown(Some("sda"), SmartUnknownReason::NotChecked)
        );
        let answer = report(&[("sda", DiskHealth::Passed), ("sdb", DiskHealth::Failing)]);
        monitor.checks.lock().finish(answer, Instant::now());
        assert_eq!(
            monitor.health("/dev/sda"),
            known("sda", SmartHealth::Passed)
        );
        for volume in ["/dev/mapper/both", "/dev/mapper/all"] {
            assert_eq!(monitor.health(volume), known("sdb", SmartHealth::Failing));
        }
        assert_eq!(
            monitor.health("/dev/mapper/mixed"),
            unknown(Some("sdc"), SmartUnknownReason::UsbBridge)
        );
        assert_eq!(
            monitor.health("/dev/root"),
            unknown(None, SmartUnknownReason::NoDisk)
        );
    }

    #[test]
    fn a_sleeping_disk_keeps_its_last_result() {
        let sys = FakeSys::new();
        for disk in ["sda", "sdb"] {
            sys.sata(disk);
        }
        let mut monitor = monitor(&sys, no_ask);
        let asleep = DiskHealth::Unknown(SmartUnknownReason::Asleep);
        for first in [DiskHealth::Passed, DiskHealth::Failing] {
            let now = Instant::now();
            let mut checks = monitor.checks.lock();
            checks.finish(report(&[("sda", first), ("sdb", asleep)]), now);
            checks.finish(report(&[("sda", asleep), ("sdb", asleep)]), now);
            assert_eq!(checks.disks["sda"], first);
        }
        assert_eq!(
            monitor.health("/dev/sdb"),
            unknown(Some("sdb"), SmartUnknownReason::Asleep)
        );
        let failed = DiskHealth::Unknown(SmartUnknownReason::NoAnswer);
        for answer in [failed, asleep] {
            let answer = report(&[("sda", answer)]);
            monitor.checks.lock().finish(answer, Instant::now());
        }
        assert_eq!(
            monitor.health("/dev/sda"),
            unknown(Some("sda"), SmartUnknownReason::Asleep)
        );
    }

    #[test]
    fn a_check_runs_once_until_the_next_is_due() {
        static ASKED: AtomicU32 = AtomicU32::new(0);
        fn ask() -> std::io::Result<DiskReport> {
            ASKED.fetch_add(1, Ordering::SeqCst);
            report(&[("sda", DiskHealth::Passed)])
        }
        let sys = FakeSys::new();
        sys.sata("sda");
        let mut monitor = monitor(&sys, ask);
        let now = Instant::now();
        monitor.refresh(now);
        wait(&monitor);
        monitor.refresh(now + CHECK_EVERY - Duration::from_secs(1));
        wait(&monitor);
        assert_eq!(ASKED.load(Ordering::SeqCst), 1);
        assert_eq!(
            monitor.health("/dev/sda"),
            known("sda", SmartHealth::Passed)
        );
        monitor.refresh(now + CHECK_EVERY);
        wait(&monitor);
        assert_eq!(ASKED.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn an_empty_answer_is_tried_again_before_it_counts_as_broken() {
        fn busy() -> std::io::Result<DiskReport> {
            Ok(serde_json::from_slice(b"")?)
        }
        let sys = FakeSys::new();
        sys.sata("sda");
        let mut monitor = monitor(&sys, busy);
        let answer = report(&[("sda", DiskHealth::Passed)]);
        let mut now = Instant::now();
        monitor.checks.lock().finish(answer, now);
        now += CHECK_EVERY;
        for _ in 1..MAX_FAILURES {
            monitor.refresh(now);
            wait(&monitor);
            assert_eq!(monitor.problem(), None);
            assert_eq!(
                monitor.health("/dev/sda"),
                known("sda", SmartHealth::Passed)
            );
            assert_eq!(monitor.checks.lock().due, Some(now + RETRY_AFTER));
            now += RETRY_AFTER;
        }
        monitor.refresh(now);
        wait(&monitor);
        assert_eq!(monitor.problem(), Some(SmartProblem::HelperFailed));
        assert_eq!(monitor.health("/dev/sda"), None);
        assert_eq!(monitor.checks.lock().due, Some(now + CHECK_EVERY));
    }

    #[test]
    fn a_socket_file_without_a_listener_means_the_helper_is_off() {
        fn refused() -> std::io::Result<DiskReport> {
            Err(std::io::ErrorKind::ConnectionRefused.into())
        }
        let sys = FakeSys::new();
        sys.sata("sda");
        let mut monitor = monitor(&sys, refused);
        let mut now = Instant::now();
        for _ in 0..=MAX_FAILURES {
            monitor.refresh(now);
            wait(&monitor);
            assert_eq!(monitor.problem(), Some(SmartProblem::HelperMissing));
            now += RETRY_AFTER;
            assert_eq!(monitor.checks.lock().due, Some(now), "found soon again");
        }
        let answer = report(&[("sda", DiskHealth::Passed)]);
        monitor.checks.lock().finish(answer, Instant::now());
        assert_eq!(monitor.problem(), None);
    }

    #[test]
    fn without_the_helper_or_the_tool_nothing_is_asked() {
        let sys = FakeSys::new();
        sys.sata("sda");
        let gone = PathBuf::from("/nonexistent");
        let cases = [
            (
                SmartMonitor {
                    socket: gone.clone(),
                    ..monitor(&sys, no_ask)
                },
                SmartProblem::HelperMissing,
            ),
            (
                SmartMonitor {
                    capable: false,
                    ..monitor(&sys, no_ask)
                },
                SmartProblem::HelperMissing,
            ),
            (
                SmartMonitor {
                    tool: gone,
                    ..monitor(&sys, no_ask)
                },
                SmartProblem::ToolMissing,
            ),
        ];
        for (mut monitor, problem) in cases {
            monitor.refresh(Instant::now());
            assert!(!monitor.checks.lock().running);
            assert_eq!(monitor.problem(), Some(problem));
            assert_eq!(monitor.health("/dev/sda"), None);
        }
    }
}
