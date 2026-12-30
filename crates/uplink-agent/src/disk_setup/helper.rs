//! The root side, run only by [`super::SETUP_UNIT`].

use std::fs::File;
use std::path::Path;
use std::time::{Duration, Instant};

use nix::fcntl::{fcntl, FcntlArg};
use nix::libc;
use nix::sys::statvfs::{statvfs, FsFlags};
use nix::unistd::geteuid;
use uplink_proto::agent::{DiskHealthSetupBlock as Block, DiskHealthSetupOutcome as Outcome};

use super::plan::{Host, PackageManager, Plan};
use super::{HELPER_SOCKET, PACKAGE};
use crate::updates::install_linux::{
    wait_for_package_lock, CommandRunner, SystemCommandRunner, SystemdUnitStarter, UnitStarter,
};

/// Record locks the package managers hold while they work. rpm's covers dnf 4.
const LOCKS: [&str; 7] = [
    "/var/lib/dpkg/lock-frontend",
    "/var/lib/dpkg/lock",
    "/var/lib/apt/lists/lock",
    "/var/cache/apt/archives/lock",
    "/var/lib/dnf/system-repo.lock",
    "/run/dnf/rpmtransaction.lock",
    "/var/lib/rpm/.rpm.lock",
];
/// How long another package manager may keep the setup waiting.
const BUSY_FOR: Duration = Duration::from_secs(2 * 60);
const ASK_AGAIN: Duration = Duration::from_secs(2);
/// What dnf 4 exits with when it does not get one of its own locks.
const DNF_LOCKED: i32 = 200;
/// Package names per argument; one argument may be 128 KiB long.
const NAMES_PER_ARGUMENT: usize = 1000;

pub fn run() -> Outcome {
    if !geteuid().is_root() {
        tracing::error!("disk-setup-helper must run as root ({})", super::SETUP_UNIT);
        return Outcome::Failed;
    }
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            tracing::error!(%err, "starting the runtime failed");
            return Outcome::Failed;
        }
    };
    let root = Path::new("/");
    let plan = || {
        let socket = runtime
            .block_on(SystemdUnitStarter.unit_file(HELPER_SOCKET))
            .inspect_err(|err| tracing::error!(%err, "the helper's state is unknown"))
            .ok()?;
        Some(Plan::new(&Host::read(root), &socket))
    };
    let Some(needed) = plan() else {
        return Outcome::Failed;
    };
    if let Some(block) = needed.blocked {
        tracing::error!(?block, "nothing was changed");
        return match block {
            Block::ImageBased => Outcome::ReadOnlySystem,
            _ => Outcome::Failed,
        };
    }
    let runner = SystemCommandRunner;
    if needed.repair_helper {
        turn_on(&runner);
    }
    if needed.install_tool {
        if statvfs("/usr").is_ok_and(|usr| usr.flags().contains(FsFlags::ST_RDONLY)) {
            tracing::error!("/usr is read-only");
            return Outcome::ReadOnlySystem;
        }
        let _lock = wait_for_package_lock();
        let installer = Installer {
            runner: &runner,
            is_locked: &|| LOCKS.iter().any(|path| is_locked(Path::new(path))),
            busy_until: Instant::now() + BUSY_FOR,
            ask_again: ASK_AGAIN,
        };
        let installed = match Host::read(root).manager {
            Some(PackageManager::Apt) => installer.apt(),
            Some(PackageManager::Dnf) => installer.dnf(),
            None => Err(Outcome::Failed),
        };
        if let Err(outcome) = installed {
            return outcome;
        }
    }
    match plan() {
        Some(left) if left.is_done() => Outcome::Done,
        _ => Outcome::Failed,
    }
}

/// systemd refuses this for a masked unit, so a mask set since the plan was
/// made still holds.
fn turn_on(runner: &dyn CommandRunner) {
    let done = runner
        .locate("systemctl")
        .map(|systemctl| runner.stream(&systemctl, &["enable", "--now", HELPER_SOCKET]));
    if !matches!(done, Some(Ok(Some(0)))) {
        tracing::error!(?done, "turning {HELPER_SOCKET} on failed");
    }
}

/// Whether another process holds a record lock on `path`.
fn is_locked(path: &Path) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    let mut lock = libc::flock {
        l_type: libc::F_WRLCK as libc::c_short,
        l_whence: libc::SEEK_SET as libc::c_short,
        l_start: 0,
        l_len: 0,
        l_pid: 0,
    };
    fcntl(&file, FcntlArg::F_GETLK(&mut lock)).is_ok()
        && lock.l_type != libc::F_UNLCK as libc::c_short
}

struct Installer<'a> {
    runner: &'a dyn CommandRunner,
    is_locked: &'a dyn Fn() -> bool,
    busy_until: Instant,
    ask_again: Duration,
}

impl Installer<'_> {
    /// Runs one package manager command while no other one is at work;
    /// `Ok(false)` when it failed by itself.
    fn step(&self, program: &Path, args: &[&str]) -> Result<bool, Outcome> {
        loop {
            if !(self.is_locked)() {
                match self.runner.stream(program, args) {
                    Ok(Some(0)) => return Ok(true),
                    Ok(Some(DNF_LOCKED)) => {}
                    Ok(_) if (self.is_locked)() => {}
                    Ok(_) => return Ok(false),
                    Err(err) => {
                        tracing::error!(%err, "{} did not start", program.display());
                        return Ok(false);
                    }
                }
            }
            if Instant::now() >= self.busy_until {
                return Err(Outcome::PackageManagerBusy);
            }
            std::thread::sleep(self.ask_again);
        }
    }

    /// The package lists are only downloaded again when the known ones do not
    /// lead to the package: that asks every source this system has.
    fn apt(&self) -> Result<(), Outcome> {
        const INSTALL: [&str; 10] = [
            "install",
            "-y",
            "--no-install-recommends",
            "--no-remove",
            "--no-upgrade",
            "-o",
            "Dpkg::Options::=--force-confdef",
            "-o",
            "Dpkg::Options::=--force-confold",
            PACKAGE,
        ];
        let apt = self.runner.locate("apt-get").ok_or(Outcome::Failed)?;
        let with = |more: &'static str| [&[more], &INSTALL[..]].concat();
        for refreshed in [false, true] {
            let plan = self
                .runner
                .capture(&apt, &with("--simulate"))
                .map_err(|err| {
                    tracing::error!(%err, "apt-get did not start");
                    Outcome::Failed
                })?;
            if plan.success() {
                if changes_others(&plan.stdout) {
                    tracing::error!("other packages would change:\n{}", plan.stdout);
                    return Err(Outcome::WouldChangeOthers);
                }
                if self.step(&apt, &with("--download-only"))? {
                    let installed = self.step(&apt, &INSTALL)?;
                    return if installed {
                        Ok(())
                    } else {
                        Err(Outcome::Failed)
                    };
                }
            } else {
                tracing::warn!("{}", plan.stderr);
            }
            if !refreshed {
                self.step(&apt, &["update"])?;
            }
        }
        Err(Outcome::DownloadFailed)
    }

    /// `dnf install` upgrades an installed package when a new one needs that.
    /// Excluding every installed name leaves dnf no newer version to take.
    fn dnf(&self) -> Result<(), Outcome> {
        let dnf = self.runner.locate("dnf").ok_or(Outcome::Failed)?;
        let rpm = self.runner.locate("rpm").ok_or(Outcome::Failed)?;
        let installed = self
            .runner
            .capture(&rpm, &["-qa", "--queryformat", "%{NAME}\\n"])
            .ok()
            .filter(|out| out.success())
            .ok_or(Outcome::Failed)?;
        let names: Vec<&str> = installed.stdout.lines().collect();
        let keep: Vec<String> = names
            .chunks(NAMES_PER_ARGUMENT)
            .map(|names| format!("--exclude={}", names.join(",")))
            .collect();
        let install = |keep: &[String], more: &[&str]| {
            let args = [
                "install",
                "-y",
                "--setopt=install_weak_deps=False",
                "--setopt=exit_on_lock=True",
            ];
            let keep = keep.iter().map(String::as_str);
            let args = args.into_iter().chain(keep).chain(more.iter().copied());
            self.step(&dnf, &args.chain([PACKAGE]).collect::<Vec<_>>())
        };
        if !install(&keep, &["--downloadonly"])? {
            return Err(if install(&[], &["--downloadonly"])? {
                Outcome::WouldChangeOthers
            } else {
                Outcome::DownloadFailed
            });
        }
        if install(&keep, &[])? {
            Ok(())
        } else {
            Err(Outcome::Failed)
        }
    }
}

/// Whether `apt-get --simulate` removes a package or replaces an installed
/// one: `Remv <name> ...` and `Inst <name> [<installed version>] (...)`.
fn changes_others(simulation: &str) -> bool {
    simulation.lines().any(|line| {
        let mut words = line.split_whitespace();
        match words.next() {
            Some("Remv") => true,
            Some("Inst") => words.nth(1).is_some_and(|word| word.starts_with('[')),
            _ => false,
        }
    })
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::VecDeque;
    use std::path::PathBuf;

    use nix::fcntl::OFlag;
    use parking_lot::Mutex;

    use super::*;
    use crate::updates::install_linux::CommandOutput;

    /// Answers in order; every command after that succeeds in silence.
    #[derive(Default)]
    struct FakeRunner {
        answers: Mutex<VecDeque<(i32, &'static str)>>,
        calls: Mutex<Vec<String>>,
    }

    impl FakeRunner {
        fn new(answers: &[(i32, &'static str)]) -> Self {
            Self {
                answers: Mutex::new(answers.iter().copied().collect()),
                ..Self::default()
            }
        }

        fn answer(&self, program: &Path, args: &[&str]) -> CommandOutput {
            let program = program.file_name().unwrap().to_string_lossy();
            self.calls
                .lock()
                .push(format!("{program} {}", args.join(" ")));
            let (code, stdout) = self.answers.lock().pop_front().unwrap_or((0, ""));
            CommandOutput {
                code: Some(code),
                stdout: stdout.into(),
                stderr: String::new(),
            }
        }

        /// The calls with the arguments every install shares left out.
        fn calls(&self) -> Vec<String> {
            let calls = self.calls.lock();
            let shared = [
                "install -y --no-install-recommends --no-remove --no-upgrade \
                 -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold",
                "install -y --setopt=install_weak_deps=False --setopt=exit_on_lock=True",
            ];
            calls
                .iter()
                .map(|call| shared.iter().fold(call.clone(), |c, s| c.replace(s, "[I]")))
                .collect()
        }
    }

    impl CommandRunner for FakeRunner {
        fn locate(&self, name: &str) -> Option<PathBuf> {
            Some(Path::new("/usr/bin").join(name))
        }

        fn capture(&self, program: &Path, args: &[&str]) -> std::io::Result<CommandOutput> {
            Ok(self.answer(program, args))
        }

        fn stream(&self, program: &Path, args: &[&str]) -> std::io::Result<Option<i32>> {
            Ok(self.answer(program, args).code)
        }
    }

    fn installer<'a>(runner: &'a FakeRunner, is_locked: &'a dyn Fn() -> bool) -> Installer<'a> {
        Installer {
            runner,
            is_locked,
            busy_until: Instant::now() + Duration::from_secs(60),
            ask_again: Duration::from_millis(1),
        }
    }

    fn out_of_patience(installer: Installer<'_>) -> Installer<'_> {
        Installer {
            busy_until: Instant::now(),
            ..installer
        }
    }

    const NEW: (i32, &str) = (0, "Inst smartmontools (7.4-3 Debian:13.8/stable [amd64])\n");
    const SIMULATE: &str = "apt-get --simulate [I] smartmontools";
    const DOWNLOAD: &str = "apt-get --download-only [I] smartmontools";
    const INSTALL: &str = "apt-get [I] smartmontools";
    const UPDATE: &str = "apt-get update";

    #[test]
    fn apt_downloads_the_package_lists_only_when_the_known_ones_fail() {
        for (answers, calls, end) in [
            (vec![NEW], vec![SIMULATE, DOWNLOAD, INSTALL], Ok(())),
            (
                vec![(100, ""), (0, ""), NEW],
                vec![SIMULATE, UPDATE, SIMULATE, DOWNLOAD, INSTALL],
                Ok(()),
            ),
            (
                vec![NEW, (100, ""), (0, ""), NEW],
                vec![SIMULATE, DOWNLOAD, UPDATE, SIMULATE, DOWNLOAD, INSTALL],
                Ok(()),
            ),
            (
                vec![NEW, (100, ""), (0, ""), NEW, (100, "")],
                vec![SIMULATE, DOWNLOAD, UPDATE, SIMULATE, DOWNLOAD],
                Err(Outcome::DownloadFailed),
            ),
            (
                vec![(100, ""), (100, ""), (100, "")],
                vec![SIMULATE, UPDATE, SIMULATE],
                Err(Outcome::DownloadFailed),
            ),
            (
                vec![NEW, (0, ""), (100, "")],
                vec![SIMULATE, DOWNLOAD, INSTALL],
                Err(Outcome::Failed),
            ),
        ] {
            let runner = FakeRunner::new(&answers);
            assert_eq!(installer(&runner, &|| false).apt(), end);
            assert_eq!(runner.calls(), calls);
        }
    }

    #[test]
    fn apt_installs_nothing_when_another_package_would_change() {
        for change in [
            "Inst libc6 [2.41-11] (2.41-12 Debian:13.8/stable [amd64])\nInst smartmontools (7.4-3 x)\n",
            "Remv other [1.0]\nInst smartmontools (7.4-3 x)\n",
        ] {
            let runner = FakeRunner::new(&[(0, change)]);
            let end = installer(&runner, &|| false).apt();
            assert_eq!(end, Err(Outcome::WouldChangeOthers), "{change}");
            assert_eq!(runner.calls(), [SIMULATE]);
        }
        let new =
            "Inst libnew1 (1.0 x [amd64]) []\nInst smartmontools (7.4-3 x)\nConf libnew1 (1.0 x)\n";
        assert!(!changes_others(new), "new dependencies are fine");
    }

    #[test]
    fn dnf_may_not_touch_an_installed_package() {
        let installed = (0, "glibc\nlibstdc++\n");
        let download = "dnf [I] --exclude=glibc,libstdc++ --downloadonly smartmontools";
        let list = "rpm -qa --queryformat %{NAME}\\n";
        let free = "dnf [I] --downloadonly smartmontools";
        let install = "dnf [I] --exclude=glibc,libstdc++ smartmontools";
        for (answers, calls, end) in [
            (vec![installed], vec![list, download, install], Ok(())),
            (
                vec![installed, (1, ""), (0, "")],
                vec![list, download, free],
                Err(Outcome::WouldChangeOthers),
            ),
            (
                vec![installed, (1, ""), (1, "")],
                vec![list, download, free],
                Err(Outcome::DownloadFailed),
            ),
            (
                vec![installed, (0, ""), (1, "")],
                vec![list, download, install],
                Err(Outcome::Failed),
            ),
            (vec![(1, "")], vec![list], Err(Outcome::Failed)),
        ] {
            let runner = FakeRunner::new(&answers);
            assert_eq!(installer(&runner, &|| false).dnf(), end);
            assert_eq!(runner.calls(), calls);
        }
    }

    #[test]
    fn a_busy_package_manager_is_waited_for_and_then_reported() {
        let runner = FakeRunner::new(&[NEW]);
        let end = out_of_patience(installer(&runner, &|| true)).apt();
        assert_eq!(end, Err(Outcome::PackageManagerBusy));
        assert_eq!(
            runner.calls(),
            [SIMULATE],
            "nothing ran beside the other one"
        );

        let asked = Cell::new(0);
        let frees = || {
            asked.set(asked.get() + 1);
            asked.get() < 4
        };
        let runner = FakeRunner::new(&[NEW]);
        assert_eq!(installer(&runner, &frees).apt(), Ok(()));

        let locked = [(0, "glibc\n"), (DNF_LOCKED, ""), (DNF_LOCKED, "")];
        let runner = FakeRunner::new(&locked);
        assert_eq!(installer(&runner, &|| false).dnf(), Ok(()));
        let runner = FakeRunner::new(&locked);
        let end = out_of_patience(installer(&runner, &|| false)).dnf();
        assert_eq!(end, Err(Outcome::PackageManagerBusy));
    }

    #[test]
    fn a_lock_lost_to_another_program_is_tried_again() {
        // Free before the command, held right after it failed.
        let asked = Cell::new(0);
        let raced = || {
            asked.set(asked.get() + 1);
            asked.get() == 2
        };
        let runner = FakeRunner::new(&[NEW, (100, "")]);
        assert_eq!(installer(&runner, &raced).apt(), Ok(()));
        assert_eq!(runner.calls(), [SIMULATE, DOWNLOAD, DOWNLOAD, INSTALL]);
    }

    #[test]
    fn a_record_lock_of_another_owner_is_seen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lock");
        assert!(!is_locked(&path), "no lock file");
        let options = nix::sys::stat::Mode::from_bits_truncate(0o600);
        let flags = OFlag::O_RDWR | OFlag::O_CREAT;
        let holder = File::from(nix::fcntl::open(&path, flags, options).unwrap());
        assert!(!is_locked(&path), "an unlocked file");
        let lock = libc::flock {
            l_type: libc::F_WRLCK as libc::c_short,
            l_whence: libc::SEEK_SET as libc::c_short,
            l_start: 0,
            l_len: 0,
            l_pid: 0,
        };
        // A lock of the open file also conflicts within one process.
        fcntl(&holder, FcntlArg::F_OFD_SETLK(&lock)).unwrap();
        assert!(is_locked(&path));
        drop(holder);
        assert!(!is_locked(&path));
    }

    #[test]
    fn only_the_helpers_socket_is_turned_on_and_never_unmasked() {
        let runner = FakeRunner::default();
        turn_on(&runner);
        assert_eq!(
            runner.calls(),
            ["systemctl enable --now arcane-uplink-smart.socket"]
        );
    }
}
