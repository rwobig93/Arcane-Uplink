//! Starts a fresh, unelevated copy of this app, used to apply settings that only take effect
//! when the window is created again.
//!
//! - An AppImage runs from a mount that disappears when this instance exits, so the image file
//!   named by `$APPIMAGE` is started instead of [`std::env::current_exe`].
//! - After a package upgrade replaced the running binary, Linux reports the executable path with
//!   a ` (deleted)` suffix; the path without it is the new binary.
//! - The copy gets the environment this process started with: start-up exports variables for
//!   the graphics backend and the display server from the settings, and the copy must decide
//!   those again from the settings it reads.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;

/// Suffix Linux adds to `/proc/self/exe` once the file was replaced or removed.
const DELETED_SUFFIX: &str = " (deleted)";

static START_ENV: OnceLock<Vec<(OsString, OsString)>> = OnceLock::new();

/// Spawns this executable again; never elevates.
pub struct Relaunch;

impl Relaunch {
    /// Records the environment as the process started; call before start-up changes it.
    pub fn capture_environment() {
        let _ = START_ENV.set(std::env::vars_os().collect());
    }

    pub fn spawn(args: &[String]) -> io::Result<RelaunchedChild> {
        let exe = Self::exe_path(Self::appimage().as_deref(), std::env::current_exe()?);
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
