//! Data tables behind the entity policy. Names compare case-insensitively on
//! Windows and exactly on Linux.

use crate::build_identity::BuildIdentity;

/// A name (or a `prefix*` pattern) with the reason shown when it matches.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Rule {
    pub pattern: &'static str,
    pub reason: &'static str,
}

impl Rule {
    pub(crate) fn matches(&self, name: &str, case_insensitive: bool) -> bool {
        let eq = |a: &str, b: &str| {
            if case_insensitive {
                a.eq_ignore_ascii_case(b)
            } else {
                a == b
            }
        };
        match self.pattern.strip_suffix('*') {
            Some(prefix) => {
                name.len() > prefix.len()
                    && name.is_char_boundary(prefix.len())
                    && eq(&name[..prefix.len()], prefix)
            }
            None => eq(name, self.pattern),
        }
    }
}

pub(crate) fn find(
    rules: &'static [Rule],
    name: &str,
    case_insensitive: bool,
) -> Option<&'static Rule> {
    rules
        .iter()
        .find(|rule| rule.matches(name, case_insensitive))
}

const fn rule(pattern: &'static str, reason: &'static str) -> Rule {
    Rule { pattern, reason }
}

// ---- Paths: Windows --------------------------------------------------------

pub(crate) const WIN_DRIVE_ROOT: &str = "The root of a drive cannot be deleted.";
pub(crate) const WIN_SYSTEM_FOLDER: &str =
    "Windows needs this folder to run. Only temporary files, update downloads and crash dumps in it can be deleted.";
pub(crate) const WIN_PROGRAM_ROOT: &str = "This folder holds installed apps and cannot be deleted.";
pub(crate) const WIN_PROGRAM_DATA_ROOT: &str =
    "This folder holds shared app data and cannot be deleted.";
pub(crate) const USERS_ROOT: &str = "This folder holds every user's files and cannot be deleted.";
pub(crate) const PROFILE_ROOT: &str =
    "This is a user's profile folder and cannot be deleted. Delete the files inside it instead.";
pub(crate) const WIN_STORE_APPS: &str =
    "This folder holds Microsoft Store apps. Uninstall the app instead.";
pub(crate) const AGENT_FOLDER: &str =
    "Arcane Uplink needs this folder. Uninstall Arcane Uplink to remove it.";
pub(crate) const APP_FOLDER_WARNING: &str =
    "Removing an app's folder can break it. Use its uninstaller when one exists.";
pub(crate) const OTHER_USER_WARNING: &str =
    "This belongs to another user. Deleting it removes their files.";

/// Entries at the root of any drive that Windows owns, with their subtrees.
pub(crate) const WIN_VOLUME_ROOT_ENTRIES: &[Rule] = &[
    rule(
        "System Volume Information",
        "Windows uses this folder for restore points and drive indexing. Manage restore points in System Protection instead.",
    ),
    rule("$Recycle.Bin", "This is the Recycle Bin. Empty it from the desktop instead."),
    rule("Recovery", "Windows needs this folder to recover the PC."),
    rule("$WinREAgent", "Windows needs this folder to recover the PC."),
    rule("Boot", "The PC needs this folder to start."),
    rule("EFI", "The PC needs this folder to start."),
    // Holds rollback data for installs that are in progress.
    rule("Config.Msi", "Windows Installer uses this folder while apps install or update."),
    rule(
        "pagefile.sys",
        "Windows manages this file. Change its size in the virtual memory settings instead.",
    ),
    rule(
        "hiberfil.sys",
        "Windows manages this file. Turn off hibernation in the power settings to remove it.",
    ),
    rule(
        "swapfile.sys",
        "Windows manages this file. Change it in the virtual memory settings instead.",
    ),
];

/// Paths inside `%SystemRoot%` that may be deleted: `(segments, children_only)`.
/// `children_only` allows what is inside the folder but not the folder itself.
pub(crate) const WIN_SYSTEM_ROOT_ALLOWED: &[(&[&str], bool)] = &[
    (&["Temp"], true),
    (&["SoftwareDistribution", "Download"], true),
    (&["Minidump"], true),
    (&["MEMORY.DMP"], false),
    (&["LiveKernelReports"], true),
];

/// A folder of this name anywhere holds Store app packages or their aliases.
pub(crate) const WIN_STORE_APPS_FOLDER: &str = "WindowsApps";

// ---- Paths: Linux ----------------------------------------------------------

pub(crate) const LINUX_ROOT: &str = "The root folder cannot be deleted.";
pub(crate) const LINUX_TOP_LEVEL: &str = "Top-level system folders cannot be deleted.";
pub(crate) const LINUX_SWAP: &str =
    "This is an active swap file. Turn it off with swapoff before removing it.";
pub(crate) const LINUX_OPT_WARNING: &str =
    "Removing an app's folder can break it. Use the package manager or the app's uninstaller when one exists.";
pub(crate) const LINUX_SRV_WARNING: &str =
    "Services on this PC serve data from this folder. Deleting it can break them.";
pub(crate) const LINUX_VAR_LIB_WARNING: &str =
    "Services keep their state here. Deleting it can break the service that owns it.";
pub(crate) const HOLDS_PROTECTED: &str =
    "This folder contains a protected folder or file and cannot be deleted. Delete the other items inside it instead.";

const PACKAGE_MANAGED: &str =
    "The package manager owns this folder. Remove the package that installed it instead.";
const VIRTUAL_FOLDER: &str = "This is a virtual system folder and cannot be deleted.";
const BOOT_FOLDER: &str = "The PC needs this folder to start.";
const PACKAGE_STATE: &str =
    "Package manager state cannot be deleted. Use the package manager to clean it up.";
const OSTREE_FOLDER: &str =
    "The system is installed from this folder and it cannot be deleted. Use the system's update tool to free space instead.";

/// Top-level folders whose whole subtree is protected.
pub(crate) const LINUX_DENIED_SUBTREES: &[Rule] = &[
    rule("usr", PACKAGE_MANAGED),
    rule(
        "etc",
        "System settings live in this folder and cannot be deleted.",
    ),
    rule("boot", BOOT_FOLDER),
    rule("efi", BOOT_FOLDER),
    rule("proc", VIRTUAL_FOLDER),
    rule("sys", VIRTUAL_FOLDER),
    rule("dev", VIRTUAL_FOLDER),
    rule("run", VIRTUAL_FOLDER),
    // Real folders on systems without the merged /usr layout.
    rule("bin", PACKAGE_MANAGED),
    rule("sbin", PACKAGE_MANAGED),
    rule("lib", PACKAGE_MANAGED),
    rule("lib32", PACKAGE_MANAGED),
    rule("lib64", PACKAGE_MANAGED),
    rule("libx32", PACKAGE_MANAGED),
    rule(
        "nix",
        "Nix manages this folder. Run nix-collect-garbage to free space instead.",
    ),
    rule("ostree", OSTREE_FOLDER),
    // Where `/ostree` really lives on image-based systems.
    rule("sysroot", OSTREE_FOLDER),
];

/// Folders that are protected themselves; what is inside them follows the
/// other rules.
pub(crate) const LINUX_DENIED_FOLDERS: &[(&[&str], &str)] = &[
    (
        &["var", "lib"],
        "This folder holds the state of every service and cannot be deleted.",
    ),
    (
        &["var", "log"],
        "This folder holds the system logs and cannot be deleted. Delete the logs inside it instead.",
    ),
    (&["var", "home"], USERS_ROOT),
    (
        &["var", "roothome"],
        "This folder holds the administrator's files and cannot be deleted.",
    ),
];

/// A second folder of user homes, used by image-based systems.
pub(crate) const LINUX_VAR_HOME: &str = "/var/home";

/// Children of `/var/lib` whose subtree is protected.
pub(crate) const LINUX_VAR_LIB_DENIED: &[Rule] = &[
    rule("dpkg", PACKAGE_STATE),
    rule("rpm", PACKAGE_STATE),
    rule("pacman", PACKAGE_STATE),
    rule("apt", PACKAGE_STATE),
    rule("dnf", PACKAGE_STATE),
    rule("snapd", PACKAGE_STATE),
    rule(
        "flatpak",
        "Flatpak manages this folder. Run flatpak uninstall --unused to free space instead.",
    ),
    rule(
        "systemd",
        "The system manager keeps its state here and it cannot be deleted.",
    ),
    rule(
        "docker",
        "Docker manages this folder. Run docker system prune to free space instead.",
    ),
    rule(
        "containers",
        "Podman manages this folder. Run podman system prune to free space instead.",
    ),
];

/// Inside a denied `/var/lib` child, these subfolders' contents may be deleted.
pub(crate) const LINUX_VAR_LIB_ALLOWED_CHILDREN: &[&[&str]] = &[&["systemd", "coredump"]];

// ---- Processes -------------------------------------------------------------

pub(crate) const WIN_KERNEL_PROCESS: &str = "This is part of Windows and cannot be ended.";
pub(crate) const WIN_CRITICAL_PROCESS: &str =
    "Windows needs this process to run. Ending it stops the PC.";
pub(crate) const AGENT_PROCESS: &str =
    "This is the Arcane Uplink service and cannot be ended from Arcane Uplink.";
pub(crate) const LINUX_INIT: &str = "This is the system manager. Ending it stops the PC.";
pub(crate) const LINUX_KERNEL_THREAD: &str = "This is a kernel thread and cannot be ended.";
pub(crate) const LINUX_CORE_PROCESS: &str =
    "The system needs this process to run. Ending it can sign you out or stop the PC.";
pub(crate) const SELF_APP_WARNING: &str = "This closes Arcane Uplink.";
pub(crate) const EXPLORER_WARNING: &str =
    "This closes the taskbar and the desktop until Windows Explorer restarts.";
pub(crate) const SVCHOST_WARNING: &str =
    "This process hosts Windows services. Stop the service it hosts instead.";
pub(crate) const DISPLAY_WARNING: &str = "This ends the desktop session and closes every open app.";

/// System32 image names protected only when they run from `%SystemRoot%\System32`.
pub(crate) const WIN_CRITICAL_IMAGES: &[&str] = &[
    "smss.exe",
    "csrss.exe",
    "wininit.exe",
    "winlogon.exe",
    "services.exe",
    "lsass.exe",
    "lsaiso.exe",
    "dwm.exe",
    "fontdrvhost.exe",
];

/// Kernel-hosted pseudo-processes, which have no image path.
pub(crate) const WIN_PSEUDO_PROCESSES: &[&str] =
    &["Registry", "Memory Compression", "Secure System"];

pub(crate) const LINUX_CORE_PROCESSES: &[&str] = &[
    "systemd-journald",
    "systemd-logind",
    "systemd-udevd",
    "dbus-daemon",
    "dbus-broker",
    "polkitd",
];

/// The agent binary; the Linux act helper runs from the same file.
pub(crate) const LINUX_AGENT_EXE: &str = "/usr/bin/uplink-agent";

pub(crate) const LINUX_DISPLAY_PROCESSES: &[&str] = &[
    "Xorg",
    "Xwayland",
    "gnome-shell",
    "kwin_wayland",
    "kwin_x11",
    "plasmashell",
];

// ---- Services --------------------------------------------------------------

pub(crate) const INVALID_SERVICE: &str = "This is not a valid service name.";

const WIN_CORE_SERVICE: &str =
    "Windows needs this service to run. Stopping it can make the PC unstable.";
const WIN_SECURITY_SERVICE: &str =
    "This service protects the PC and cannot be stopped from Arcane Uplink.";
const AGENT_SERVICE: &str =
    "This is the Arcane Uplink service and cannot be stopped from Arcane Uplink.";
const NETWORK_WARNING: &str = "Stopping this service can disconnect the PC from the network.";

pub(crate) const WIN_DENIED_SERVICES: &[Rule] = &[
    rule("RpcSs", WIN_CORE_SERVICE),
    rule("RpcEptMapper", WIN_CORE_SERVICE),
    rule("DcomLaunch", WIN_CORE_SERVICE),
    rule("LSM", WIN_CORE_SERVICE),
    rule("SamSs", WIN_CORE_SERVICE),
    rule("BrokerInfrastructure", WIN_CORE_SERVICE),
    rule("Power", WIN_CORE_SERVICE),
    rule("PlugPlay", WIN_CORE_SERVICE),
    rule("ProfSvc", WIN_CORE_SERVICE),
    rule("CoreMessagingRegistrar", WIN_CORE_SERVICE),
    rule("SystemEventsBroker", WIN_CORE_SERVICE),
    rule("gpsvc", WIN_CORE_SERVICE),
    rule("BFE", WIN_SECURITY_SERVICE),
    rule("mpssvc", WIN_SECURITY_SERVICE),
    rule("WinDefend", WIN_SECURITY_SERVICE),
    rule("EventLog", WIN_CORE_SERVICE),
    rule("Schedule", WIN_CORE_SERVICE),
    rule(BuildIdentity::INSTALLED.windows_service, AGENT_SERVICE),
    rule(BuildIdentity::current().windows_service, AGENT_SERVICE),
];

pub(crate) const WIN_WARN_SERVICES: &[Rule] = &[
    rule(
        "Winmgmt",
        "Many apps and Windows tools need this service. Stopping it can make them fail.",
    ),
    rule(
        "CryptSvc",
        "Windows Update and app signature checks need this service. Stopping it can make them fail.",
    ),
    rule("Dhcp", NETWORK_WARNING),
    rule("Dnscache", NETWORK_WARNING),
    rule("nsi", NETWORK_WARNING),
    rule("NlaSvc", NETWORK_WARNING),
    rule("LanmanWorkstation", "Stopping this service disconnects shared folders and network drives."),
    rule("AudioSrv", "Stopping this service stops all sound."),
    rule("Themes", "Stopping this service changes how windows look until it restarts."),
    rule("UxSms", "Stopping this service changes how windows look until it restarts."),
    rule("TermService", "Stopping this service disconnects Remote Desktop sessions."),
];

const LINUX_CORE_SERVICE: &str =
    "The system needs this service to run. Stopping it can sign you out or stop the PC.";
const DESKTOP_SERVICE: &str = "Stopping this service ends the desktop session.";

/// Matched against the unit name without its `.service` suffix.
pub(crate) const LINUX_DENIED_SERVICES: &[Rule] = &[
    rule("systemd-journald", LINUX_CORE_SERVICE),
    rule("systemd-logind", LINUX_CORE_SERVICE),
    rule("systemd-udevd", LINUX_CORE_SERVICE),
    rule("dbus", LINUX_CORE_SERVICE),
    rule("dbus-broker", LINUX_CORE_SERVICE),
    rule("polkit", LINUX_CORE_SERVICE),
    rule("user@*", "Stopping this service signs a user out."),
    rule("getty@*", "Stopping this service closes a sign-in console."),
    rule("systemd-*", LINUX_CORE_SERVICE),
    rule("arcane-uplink-*", AGENT_SERVICE),
    rule("display-manager", DESKTOP_SERVICE),
    rule("gdm", DESKTOP_SERVICE),
    rule("gdm3", DESKTOP_SERVICE),
    rule("sddm", DESKTOP_SERVICE),
    rule("lightdm", DESKTOP_SERVICE),
];

/// Matched against the unit name without its `.service` suffix.
pub(crate) const LINUX_WARN_SERVICES: &[Rule] = &[
    rule("NetworkManager", NETWORK_WARNING),
    rule("systemd-networkd", NETWORK_WARNING),
    rule("systemd-resolved", NETWORK_WARNING),
    rule("wpa_supplicant", NETWORK_WARNING),
    rule(
        "sshd",
        "Stopping this service disconnects remote SSH sessions.",
    ),
    rule(
        "ssh",
        "Stopping this service disconnects remote SSH sessions.",
    ),
    rule(
        "bluetooth",
        "Stopping this service disconnects Bluetooth devices.",
    ),
    rule("cups", "Stopping this service stops printing."),
];

/// Every reason string, for the wording test.
#[cfg(test)]
pub(crate) fn all_reasons() -> Vec<&'static str> {
    let mut reasons = vec![
        WIN_DRIVE_ROOT,
        WIN_SYSTEM_FOLDER,
        WIN_PROGRAM_ROOT,
        WIN_PROGRAM_DATA_ROOT,
        USERS_ROOT,
        PROFILE_ROOT,
        WIN_STORE_APPS,
        AGENT_FOLDER,
        APP_FOLDER_WARNING,
        OTHER_USER_WARNING,
        LINUX_ROOT,
        LINUX_TOP_LEVEL,
        LINUX_SWAP,
        LINUX_OPT_WARNING,
        LINUX_SRV_WARNING,
        LINUX_VAR_LIB_WARNING,
        HOLDS_PROTECTED,
        WIN_KERNEL_PROCESS,
        WIN_CRITICAL_PROCESS,
        AGENT_PROCESS,
        LINUX_INIT,
        LINUX_KERNEL_THREAD,
        LINUX_CORE_PROCESS,
        SELF_APP_WARNING,
        EXPLORER_WARNING,
        SVCHOST_WARNING,
        DISPLAY_WARNING,
        INVALID_SERVICE,
    ];
    for rules in [
        WIN_VOLUME_ROOT_ENTRIES,
        LINUX_DENIED_SUBTREES,
        LINUX_VAR_LIB_DENIED,
        WIN_DENIED_SERVICES,
        WIN_WARN_SERVICES,
        LINUX_DENIED_SERVICES,
        LINUX_WARN_SERVICES,
    ] {
        reasons.extend(rules.iter().map(|rule| rule.reason));
    }
    reasons.extend(LINUX_DENIED_FOLDERS.iter().map(|(_, reason)| *reason));
    reasons
}
