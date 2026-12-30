//! What is missing for disk health and whether the setup can add it. The
//! agent shows it, the root helper works it out again before it acts on it.

use std::path::Path;

use uplink_collectors::resources::linux::smart::smartctl::SMARTCTL;
use uplink_proto::agent::{DiskHealthSetupBlock as Block, DiskHealthSetupOutcome as Outcome};

use super::{HELPER_SOCKET, PACKAGE};
use crate::updates::install_linux::UnitFile;

const STATUSES: [(u8, Outcome); 5] = [
    (0, Outcome::Done),
    (10, Outcome::PackageManagerBusy),
    (11, Outcome::DownloadFailed),
    (12, Outcome::WouldChangeOthers),
    (13, Outcome::ReadOnlySystem),
];

/// The helper's exit status for `outcome`.
pub fn exit_status(outcome: Outcome) -> u8 {
    STATUSES
        .iter()
        .find(|(_, known)| *known == outcome)
        .map_or(1, |(status, _)| *status)
}

/// The outcome behind the helper's exit status.
pub fn outcome_of(status: i32) -> Outcome {
    STATUSES
        .iter()
        .find(|(known, _)| i32::from(*known) == status)
        .map_or(Outcome::Failed, |(_, outcome)| *outcome)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageManager {
    Apt,
    Dnf,
}

/// The parts of this system the plan depends on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    tool: bool,
    image_based: bool,
    /// Decided by the distribution, not by which tool is there: Debian and
    /// Fedora each package the other one's.
    pub manager: Option<PackageManager>,
    install_command: Option<String>,
}

impl Host {
    /// `root` is `/` outside tests.
    pub fn read(root: &Path) -> Self {
        let there = |path: &str| root.join(path.trim_start_matches('/')).exists();
        let read = |path| std::fs::read_to_string(root.join(path)).ok();
        let os_release = read("etc/os-release")
            .or_else(|| read("usr/lib/os-release"))
            .unwrap_or_default();
        let is = |id: &str| distribution_ids(&os_release).any(|found| found == id);
        // Written by ostree at boot. The agent cannot test /usr itself: it is
        // read-only for the service everywhere.
        let image_based = there("/run/ostree-booted");
        let (manager, command) = if image_based {
            let layered = there("/usr/bin/rpm-ostree");
            (None, layered.then_some("rpm-ostree install"))
        } else if is("debian") || is("ubuntu") {
            let apt = there("/usr/bin/apt-get").then_some(PackageManager::Apt);
            (apt, Some("apt install"))
        } else if is("fedora") || is("rhel") {
            let dnf = there("/usr/bin/dnf").then_some(PackageManager::Dnf);
            (dnf, Some("dnf install"))
        } else if is("suse") {
            (None, Some("zypper install"))
        } else if is("arch") {
            (None, Some("pacman -S"))
        } else {
            (None, None)
        };
        Self {
            tool: there(SMARTCTL),
            image_based,
            manager,
            install_command: command.map(|command| format!("sudo {command} {PACKAGE}")),
        }
    }
}

/// `ID` and `ID_LIKE` of an os-release(5) file.
fn distribution_ids(os_release: &str) -> impl Iterator<Item = &str> {
    os_release
        .lines()
        .filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            matches!(key, "ID" | "ID_LIKE").then_some(value)
        })
        .flat_map(|value| value.trim_matches(['"', '\'']).split_whitespace())
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Plan {
    pub install_tool: bool,
    pub repair_helper: bool,
    pub blocked: Option<Block>,
    pub commands: Vec<String>,
}

impl Plan {
    pub fn new(host: &Host, socket: &UnitFile) -> Self {
        let mut plan = Self {
            install_tool: !host.tool,
            repair_helper: !socket.is_turned_on(),
            ..Self::default()
        };
        if plan.is_done() {
            return plan;
        }
        if socket.is_masked() {
            plan.blocked = Some(Block::HelperMasked);
            return plan;
        }
        if plan.install_tool {
            plan.commands.extend(host.install_command.clone());
            if host.image_based {
                plan.blocked = Some(Block::ImageBased);
            } else if host.manager.is_none() {
                plan.blocked = Some(Block::UnknownDistribution);
            }
        }
        if !socket.is_installed() {
            plan.blocked = Some(Block::NotInstalled);
        } else if plan.repair_helper {
            plan.commands
                .push(format!("sudo systemctl enable --now {HELPER_SOCKET}"));
        }
        plan
    }

    pub fn is_done(&self) -> bool {
        !self.install_tool && !self.repair_helper
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub fn socket(load: &str, active: &str, file: &str) -> UnitFile {
        UnitFile {
            load: load.into(),
            active: active.into(),
            file: file.into(),
        }
    }

    pub fn turned_on() -> UnitFile {
        socket("loaded", "active", "enabled")
    }

    /// A system with this os-release and these files.
    pub fn system(os_release: &str, files: &[&str]) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        for (path, text) in files
            .iter()
            .map(|path| (*path, ""))
            .chain([("etc/os-release", os_release)])
        {
            let path = root.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        root
    }

    fn plan(os_release: &str, files: &[&str], socket: &UnitFile) -> Plan {
        Plan::new(&Host::read(system(os_release, files).path()), socket)
    }

    const TOOLS: [&str; 2] = ["usr/bin/apt-get", "usr/bin/dnf"];
    const ENABLE: &str = "sudo systemctl enable --now arcane-uplink-smart.socket";

    #[test]
    fn the_distribution_decides_the_package_manager() {
        use PackageManager::{Apt, Dnf};
        for (os_release, manager, command) in [
            (
                "ID=debian\n",
                Some(Apt),
                Some("sudo apt install smartmontools"),
            ),
            (
                "NAME=x\nID=linuxmint\nID_LIKE=\"ubuntu debian\"\n",
                Some(Apt),
                Some("sudo apt install smartmontools"),
            ),
            (
                "ID=fedora\n",
                Some(Dnf),
                Some("sudo dnf install smartmontools"),
            ),
            (
                "ID=\"almalinux\"\nID_LIKE=\"rhel centos fedora\"\n",
                Some(Dnf),
                Some("sudo dnf install smartmontools"),
            ),
            (
                "ID=\"opensuse-leap\"\nID_LIKE=\"suse opensuse\"\n",
                None,
                Some("sudo zypper install smartmontools"),
            ),
            ("ID=arch\n", None, Some("sudo pacman -S smartmontools")),
            ("ID=void\nVARIANT_ID=debian\n", None, None),
            ("", None, None),
        ] {
            let plan = plan(os_release, &TOOLS, &turned_on());
            let host = Host::read(system(os_release, &TOOLS).path());
            assert_eq!(host.manager, manager, "{os_release}");
            assert_eq!(plan.commands, command.into_iter().collect::<Vec<_>>());
            let blocked = manager.is_none().then_some(Block::UnknownDistribution);
            assert_eq!(plan.blocked, blocked, "{os_release}");
        }
        let without = plan("ID=debian", &["usr/bin/dnf"], &turned_on());
        assert_eq!(without.blocked, Some(Block::UnknownDistribution));
    }

    #[test]
    fn an_image_based_system_gets_no_package_but_its_helper_is_repaired() {
        let files = ["usr/bin/dnf", "usr/bin/rpm-ostree", "run/ostree-booted"];
        let blocked = plan("ID=fedora", &files, &turned_on());
        assert_eq!(blocked.blocked, Some(Block::ImageBased));
        assert_eq!(blocked.commands, ["sudo rpm-ostree install smartmontools"]);
        let files = ["usr/sbin/smartctl", "run/ostree-booted"];
        let stopped = socket("loaded", "inactive", "disabled");
        let repair = plan("ID=fedora", &files, &stopped);
        assert!(repair.repair_helper && !repair.install_tool);
        assert_eq!(repair.blocked, None);
    }

    #[test]
    fn a_masked_helper_blocks_everything() {
        for masked in [
            socket("masked", "inactive", "masked"),
            socket("masked", "inactive", "masked-runtime"),
            socket("loaded", "active", "masked"),
        ] {
            for files in [&TOOLS[..], &["usr/sbin/smartctl"]] {
                let plan = plan("ID=debian", files, &masked);
                assert_eq!(plan.blocked, Some(Block::HelperMasked), "{masked:?}");
                assert!(plan.commands.is_empty());
            }
        }
    }

    #[test]
    fn a_socket_that_is_off_now_or_at_the_next_start_is_repaired() {
        let files = ["usr/sbin/smartctl"];
        for off in [
            socket("loaded", "inactive", "enabled"),
            socket("loaded", "failed", "enabled"),
            socket("loaded", "active", "disabled"),
        ] {
            let plan = plan("ID=void", &files, &off);
            assert!(plan.repair_helper, "{off:?}");
            assert_eq!(plan.blocked, None);
            assert_eq!(plan.commands, [ENABLE]);
        }
        assert_eq!(plan("ID=void", &files, &turned_on()), Plan::default());
        let both = plan(
            "ID=debian",
            &TOOLS,
            &socket("loaded", "inactive", "disabled"),
        );
        assert_eq!(both.commands, ["sudo apt install smartmontools", ENABLE]);
        let gone = plan("ID=debian", &files, &socket("not-found", "inactive", ""));
        assert_eq!(gone.blocked, Some(Block::NotInstalled));
        assert!(gone.commands.is_empty());
    }

    #[test]
    fn every_outcome_the_helper_reports_survives_its_exit_status() {
        for outcome in [
            Outcome::Done,
            Outcome::PackageManagerBusy,
            Outcome::DownloadFailed,
            Outcome::WouldChangeOthers,
            Outcome::ReadOnlySystem,
            Outcome::Failed,
        ] {
            assert_eq!(outcome_of(exit_status(outcome).into()), outcome);
        }
        assert_eq!(outcome_of(203), Outcome::Failed);
    }
}
