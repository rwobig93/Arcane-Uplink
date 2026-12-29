//! Graphical service managers a Linux desktop may have, and the Windows Services console.
//!
//! None of these tools can preselect a unit from the command line, so launching one only opens
//! the tool; callers show the unit name next to the item.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use uplink_core::SafeUrl;

use super::{ShellActionError, ShellActions};

const SYSTEMD_GENIE: &str = "systemdgenie";
const SYSD_MANAGER: &str = "sysd-manager";
const SYSD_MANAGER_FLATPAK: &str = "io.github.plrigaux.sysd-manager";
const COCKPIT_WS: &str = "cockpit-ws";
const COCKPIT_SOCKET: &str = "cockpit.socket";
/// Where distributions install `cockpit-ws`; it is not on `PATH`.
const COCKPIT_LIBEXEC: [&str; 2] = ["/usr/libexec", "/usr/lib/cockpit"];
/// Cockpit's services page, served over its own self-signed https endpoint.
const COCKPIT_URL: &str = "https://localhost:9090/system/services";

/// A service manager that is installed and can be launched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceGui {
    SystemdGenie(PathBuf),
    /// The native binary, or `flatpak` when only the Flathub build is installed.
    SysdManager {
        program: PathBuf,
        flatpak: bool,
    },
    /// Cockpit in the browser; its socket is enabled.
    Cockpit,
}

impl ServiceGui {
    /// The tool's name as shown in "Open in ...".
    pub fn name(&self) -> &'static str {
        match self {
            Self::SystemdGenie(_) => "SystemdGenie",
            Self::SysdManager { .. } => "SysD Manager",
            Self::Cockpit => "Cockpit",
        }
    }

    /// Starts the tool without a shell. Blocking; Cockpit opens in the browser.
    pub fn launch(&self) -> Result<(), ShellActionError> {
        let mut command = match self {
            Self::SystemdGenie(program) => Command::new(program),
            Self::SysdManager {
                program,
                flatpak: false,
            } => Command::new(program),
            Self::SysdManager {
                program,
                flatpak: true,
            } => {
                let mut command = Command::new(program);
                command.args(["run", SYSD_MANAGER_FLATPAK]);
                command
            }
            Self::Cockpit => {
                let url =
                    SafeUrl::parse(COCKPIT_URL, false).map_err(|_| ShellActionError::InvalidUrl)?;
                return ShellActions::open_url(&url);
            }
        };
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_child| ())
            .map_err(|error| ShellActionError::Launch(error.to_string()))
    }
}

/// Finds the installed service managers.
pub struct ServiceGuis;

impl ServiceGuis {
    /// Looks through the process `PATH`. Blocking: it runs `flatpak info` and `systemctl`.
    pub fn detect() -> Vec<ServiceGui> {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
        let libexec: Vec<PathBuf> = COCKPIT_LIBEXEC.iter().map(PathBuf::from).collect();
        Self::detect_in(&dirs, &libexec)
    }

    /// `dirs` stand in for `PATH`; `libexec` are the extra places `cockpit-ws` may live.
    pub fn detect_in(dirs: &[PathBuf], libexec: &[PathBuf]) -> Vec<ServiceGui> {
        let mut found = Vec::new();
        if let Some(program) = Self::find(dirs, SYSTEMD_GENIE) {
            found.push(ServiceGui::SystemdGenie(program));
        }
        if let Some(program) = Self::find(dirs, SYSD_MANAGER) {
            found.push(ServiceGui::SysdManager {
                program,
                flatpak: false,
            });
        } else if let Some(program) = Self::find(dirs, "flatpak") {
            if Self::succeeds(&program, &["info", SYSD_MANAGER_FLATPAK]) {
                found.push(ServiceGui::SysdManager {
                    program,
                    flatpak: true,
                });
            }
        }
        let has_cockpit =
            Self::find(dirs, COCKPIT_WS).is_some() || Self::find(libexec, COCKPIT_WS).is_some();
        if has_cockpit {
            let enabled = Self::find(dirs, "systemctl").is_some_and(|systemctl| {
                Self::succeeds(&systemctl, &["is-enabled", COCKPIT_SOCKET])
            });
            if enabled {
                found.push(ServiceGui::Cockpit);
            }
        }
        found
    }

    fn find(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
        dirs.iter()
            .map(|dir| dir.join(name))
            .find(|candidate| Self::is_executable(candidate))
    }

    #[cfg(unix)]
    fn is_executable(path: &Path) -> bool {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    }

    #[cfg(not(unix))]
    fn is_executable(path: &Path) -> bool {
        path.is_file()
    }

    fn succeeds(program: &Path, args: &[&str]) -> bool {
        Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }
}

/// Opens the Windows Services console (`services.msc`); it cannot preselect a service.
#[cfg(windows)]
pub fn open_services_console() -> Result<(), ShellActionError> {
    Command::new("mmc.exe")
        .arg("services.msc")
        .spawn()
        .map(|_child| ())
        .map_err(|error| ShellActionError::Launch(error.to_string()))
}

#[cfg(not(windows))]
pub fn open_services_console() -> Result<(), ShellActionError> {
    Err(ShellActionError::Unsupported(
        "The Services console only exists on Windows",
    ))
}

#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    static NEXT: AtomicU32 = AtomicU32::new(0);

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "uplink-service-gui-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        /// Written by a child process: a write handle in this one could be inherited by a program
        /// another test starts, and Linux refuses to run a file open for writing.
        fn script(&self, name: &str, body: &str) {
            let status = Command::new("sh")
                .args([
                    "-c",
                    r#"printf '#!/bin/sh\n%s\n' "$2" > "$1" && chmod 755 "$1""#,
                ])
                .arg("sh")
                .arg(self.0.join(name))
                .arg(body)
                .status()
                .unwrap();
            assert!(status.success());
        }

        fn dirs(&self) -> Vec<PathBuf> {
            vec![self.0.clone()]
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn nothing_installed_offers_nothing() {
        let dir = Dir::new();
        assert!(ServiceGuis::detect_in(&dir.dirs(), &[]).is_empty());
    }

    #[test]
    fn only_what_is_installed_is_offered() {
        let dir = Dir::new();
        dir.script("systemdgenie", "exit 0");
        let found = ServiceGuis::detect_in(&dir.dirs(), &[]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name(), "SystemdGenie");
        dir.script("sysd-manager", "exit 0");
        let names: Vec<_> = ServiceGuis::detect_in(&dir.dirs(), &[])
            .iter()
            .map(ServiceGui::name)
            .collect();
        assert_eq!(names, ["SystemdGenie", "SysD Manager"]);
    }

    #[test]
    fn the_flathub_build_counts_when_flatpak_knows_it() {
        let dir = Dir::new();
        dir.script("flatpak", "[ \"$2\" = io.github.plrigaux.sysd-manager ]");
        let found = ServiceGuis::detect_in(&dir.dirs(), &[]);
        assert!(matches!(
            found.as_slice(),
            [ServiceGui::SysdManager { flatpak: true, .. }]
        ));
        dir.script("flatpak", "exit 1");
        assert!(ServiceGuis::detect_in(&dir.dirs(), &[]).is_empty());
    }

    #[test]
    fn cockpit_needs_the_binary_and_the_enabled_socket() {
        let dir = Dir::new();
        let libexec = Dir::new();
        dir.script("systemctl", "[ \"$2\" = cockpit.socket ]");
        assert!(ServiceGuis::detect_in(&dir.dirs(), &libexec.dirs()).is_empty());
        libexec.script("cockpit-ws", "exit 0");
        assert_eq!(
            ServiceGuis::detect_in(&dir.dirs(), &libexec.dirs()),
            [ServiceGui::Cockpit]
        );
        dir.script("systemctl", "exit 1");
        assert!(ServiceGuis::detect_in(&dir.dirs(), &libexec.dirs()).is_empty());
    }

    #[test]
    fn a_non_executable_file_is_not_found() {
        let dir = Dir::new();
        dir.script("systemdgenie", "exit 0");
        let path = dir.0.join("systemdgenie");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(ServiceGuis::detect_in(&dir.dirs(), &[]).is_empty());
    }
}
