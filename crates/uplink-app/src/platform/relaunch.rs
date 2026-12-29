//! Starts a fresh, unelevated copy of this app, used to apply settings that only take effect
//! when the window is created again.
//!
//! - An AppImage runs from a mount that disappears when this instance exits, so the image file
//!   named by `$APPIMAGE` is started instead of [`std::env::current_exe`].
//! - After a package upgrade replaced the running binary, Linux reports the executable path with
//!   a ` (deleted)` suffix; the path without it is the new binary.
//! - A package upgrade is recognised by the file at the start path no longer being the one this
//!   process runs. The path is read at start, because the running file may be renamed aside
//!   before it is removed.
//! - The copy gets the environment this process started with: start-up exports variables for
//!   the graphics backend and the display server from the settings, and the copy must decide
//!   those again from the settings it reads.
//! - In a Flatpak the copy starts in the sandbox of this instance. `--replace-pid` relies on it:
//!   a copy in a sandbox of its own could not see this process and would defer to it.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;

/// Suffix Linux adds to `/proc/self/exe` once the file was replaced or removed.
const DELETED_SUFFIX: &str = " (deleted)";

/// First systemd that keeps an autostart unit alive after the process it started has exited
/// (`ExitType=cgroup`).
const SYSTEMD_KEEPS_AUTOSTART_UNIT: u32 = 250;

static START_ENV: OnceLock<Vec<(OsString, OsString)>> = OnceLock::new();
static START_EXE: OnceLock<PathBuf> = OnceLock::new();

/// Identity of a file on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileId {
    pub device: u64,
    pub inode: u64,
}

/// Spawns this executable again; never elevates.
pub struct Relaunch;

impl Relaunch {
    /// Records the environment and the executable path as the process started; call before
    /// start-up changes them.
    pub fn capture_environment() {
        let _ = START_ENV.set(std::env::vars_os().collect());
        if let Ok(exe) = std::env::current_exe() {
            let _ = START_EXE.set(exe);
        }
    }

    pub fn spawn(args: &[String]) -> io::Result<RelaunchedChild> {
        let exe = Self::exe_path(Self::appimage().as_deref(), Self::start_exe()?);
        let mut command = Command::new(exe);
        command.args(args).stdin(Stdio::null());
        if let Some(env) = START_ENV.get() {
            command.env_clear().envs(env.iter().map(|(k, v)| (k, v)));
        }
        command
            .spawn()
            .map(|child| RelaunchedChild { child: Some(child) })
    }

    /// The file to start: a non-empty `appimage` path, else `current` without the deleted
    /// marker.
    pub fn exe_path(appimage: Option<&OsStr>, current: PathBuf) -> PathBuf {
        if let Some(image) = appimage.filter(|image| !image.is_empty()) {
            return PathBuf::from(image);
        }
        match current
            .to_str()
            .and_then(|s| s.strip_suffix(DELETED_SUFFIX))
        {
            Some(stripped) => PathBuf::from(stripped),
            None => current,
        }
    }

    fn start_exe() -> io::Result<PathBuf> {
        START_EXE
            .get()
            .cloned()
            .map_or_else(std::env::current_exe, Ok)
    }

    /// Whether an upgrade put another file where this app was started from. Always `false`
    /// outside Linux, where an installer closes the app itself.
    pub fn replaced() -> bool {
        let Ok(start) = Self::start_exe() else {
            return false;
        };
        Self::file_replaced(
            Self::appimage().as_deref(),
            Self::file_id(Path::new("/proc/self/exe")),
            Self::file_id(&Self::exe_path(None, start)),
        )
    }

    /// Both files must be readable and differ. An AppImage is never replaced: it runs from its
    /// own mount.
    pub fn file_replaced(
        appimage: Option<&OsStr>,
        running: Option<FileId>,
        installed: Option<FileId>,
    ) -> bool {
        appimage.is_none_or(OsStr::is_empty)
            && matches!((running, installed), (Some(a), Some(b)) if a != b)
    }

    #[cfg(target_os = "linux")]
    fn file_id(path: &Path) -> Option<FileId> {
        use std::os::unix::fs::MetadataExt;

        std::fs::metadata(path).ok().map(|meta| FileId {
            device: meta.dev(),
            inode: meta.ino(),
        })
    }

    #[cfg(not(target_os = "linux"))]
    fn file_id(_: &Path) -> Option<FileId> {
        None
    }

    /// Whether exiting this process would take a freshly started copy down with it: systemd
    /// before 250 stops every process of an autostart unit once the first one exits.
    pub fn exit_ends_copy() -> bool {
        if !cfg!(target_os = "linux") {
            return false;
        }
        let in_unit = std::fs::read_to_string("/proc/self/cgroup")
            .is_ok_and(|cgroup| Self::in_autostart_unit(&cgroup));
        in_unit && {
            let version = Command::new("systemctl")
                .arg("--version")
                .stdin(Stdio::null())
                .output()
                .ok()
                .and_then(|out| Self::systemd_version(&String::from_utf8_lossy(&out.stdout)));
            Self::unit_ends_with_first_process(version)
        }
    }

    /// Whether `/proc/self/cgroup` places the process in a unit that systemd generated for an
    /// XDG autostart entry.
    pub fn in_autostart_unit(cgroup: &str) -> bool {
        cgroup.lines().any(|line| {
            let unit = line.rsplit('/').next().unwrap_or_default();
            unit.starts_with("app-") && unit.ends_with("@autostart.service")
        })
    }

    /// The major version on the first line of `systemctl --version`.
    pub fn systemd_version(output: &str) -> Option<u32> {
        let mut words = output.lines().next()?.split_whitespace();
        (words.next()? == "systemd")
            .then(|| words.next()?.parse().ok())
            .flatten()
    }

    /// An unreadable version counts as an old one: a wrong restart would close the app.
    pub fn unit_ends_with_first_process(version: Option<u32>) -> bool {
        version.is_none_or(|version| version < SYSTEMD_KEEPS_AUTOSTART_UNIT)
    }

    fn appimage() -> Option<OsString> {
        if cfg!(target_os = "linux") {
            std::env::var_os("APPIMAGE")
        } else {
            None
        }
    }
}

/// The started copy, watched while it takes the single-instance guard over.
#[derive(Debug)]
pub struct RelaunchedChild {
    child: Option<Child>,
}

impl RelaunchedChild {
    /// A copy that cannot be observed; it counts as running.
    pub fn untracked() -> Self {
        Self { child: None }
    }

    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    /// Whether the copy is still running; an error reading its state counts as running.
    pub fn is_running(&mut self) -> bool {
        match &mut self.child {
            Some(child) => !matches!(child.try_wait(), Ok(Some(_))),
            None => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_non_empty_appimage_wins() {
        let exe = Relaunch::exe_path(
            Some(OsStr::new("/home/u/Apps/uplink.AppImage")),
            PathBuf::from("/tmp/.mount_upl123/usr/bin/uplink-ui"),
        );
        assert_eq!(exe, PathBuf::from("/home/u/Apps/uplink.AppImage"));
    }

    #[test]
    fn an_empty_appimage_is_ignored() {
        let exe = Relaunch::exe_path(Some(OsStr::new("")), PathBuf::from("/usr/bin/uplink-ui"));
        assert_eq!(exe, PathBuf::from("/usr/bin/uplink-ui"));
        let exe = Relaunch::exe_path(None, PathBuf::from("/usr/bin/uplink-ui"));
        assert_eq!(exe, PathBuf::from("/usr/bin/uplink-ui"));
    }

    #[test]
    fn the_deleted_marker_is_stripped() {
        let exe = Relaunch::exe_path(None, PathBuf::from("/usr/bin/uplink-ui (deleted)"));
        assert_eq!(exe, PathBuf::from("/usr/bin/uplink-ui"));
    }

    const RUNNING: FileId = FileId {
        device: 1,
        inode: 10,
    };

    #[test]
    fn the_same_file_was_not_replaced() {
        assert!(!Relaunch::file_replaced(None, Some(RUNNING), Some(RUNNING)));
    }

    #[test]
    fn another_inode_or_device_was_replaced() {
        for installed in [
            FileId {
                inode: 11,
                ..RUNNING
            },
            FileId {
                device: 2,
                ..RUNNING
            },
        ] {
            assert!(Relaunch::file_replaced(
                None,
                Some(RUNNING),
                Some(installed)
            ));
            assert!(Relaunch::file_replaced(
                Some(OsStr::new("")),
                Some(RUNNING),
                Some(installed)
            ));
        }
    }

    #[test]
    fn a_missing_file_does_not_count_as_replaced() {
        assert!(!Relaunch::file_replaced(None, Some(RUNNING), None));
        assert!(!Relaunch::file_replaced(None, None, Some(RUNNING)));
    }

    #[test]
    fn an_appimage_is_never_replaced() {
        let other = FileId {
            inode: 11,
            ..RUNNING
        };
        assert!(!Relaunch::file_replaced(
            Some(OsStr::new("/home/u/uplink.AppImage")),
            Some(RUNNING),
            Some(other)
        ));
    }

    #[test]
    fn autostart_units_are_recognised_from_the_cgroup() {
        let autostart = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/\
                         app-Arcane\\x20Uplink@autostart.service\n";
        assert!(Relaunch::in_autostart_unit(autostart));
        for other in [
            "0::/user.slice/user-1000.slice/session-2.scope\n",
            "0::/user.slice/user@1000.service/app.slice/app-gnome-uplink\\x2dui-42.scope\n",
            "0::/system.slice/arcane-uplink-agent.service\n",
            "",
        ] {
            assert!(!Relaunch::in_autostart_unit(other), "{other}");
        }
    }

    #[test]
    fn only_old_or_unknown_systemd_ends_the_unit_with_its_first_process() {
        let ubuntu = "systemd 249 (249.11-0ubuntu3.12)\n+PAM +AUDIT\n";
        assert_eq!(Relaunch::systemd_version(ubuntu), Some(249));
        assert_eq!(
            Relaunch::systemd_version("systemd 255 (255.4)\n"),
            Some(255)
        );
        assert_eq!(Relaunch::systemd_version("bash: not found"), None);
        assert!(Relaunch::unit_ends_with_first_process(Some(249)));
        assert!(Relaunch::unit_ends_with_first_process(None));
        assert!(!Relaunch::unit_ends_with_first_process(Some(250)));
    }

    #[test]
    fn a_finished_child_is_not_running() {
        let command = if cfg!(windows) {
            Command::new("cmd").args(["/C", "exit 0"]).spawn()
        } else {
            Command::new("true").spawn()
        };
        let mut process = command.expect("spawn a short process");
        let _ = process.wait();
        let mut child = RelaunchedChild {
            child: Some(process),
        };
        assert!(child.pid().is_some());
        assert!(!child.is_running());
    }

    #[test]
    fn an_untracked_child_counts_as_running() {
        let mut child = RelaunchedChild::untracked();
        assert_eq!(child.pid(), None);
        assert!(child.is_running());
    }
}
