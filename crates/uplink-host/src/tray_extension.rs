//! Whether the desktop can show a tray icon and, on GNOME, installing the extension that lets it.
//!
//! GNOME has no StatusNotifierItem host of its own: the "AppIndicator and KStatusNotifierItem
//! Support" extension provides one. Installation goes through GNOME Shell's own
//! `org.gnome.Shell.Extensions` D-Bus interface, which shows its confirmation dialog, downloads
//! from extensions.gnome.org and unpacks into the user's extension directory. Nothing here runs
//! as root, starts a process or touches the network.
//!
//! The classification and result mapping are plain functions so they are tested on every OS; the
//! D-Bus calls exist on Linux only and other systems report [`TrayHostState::NotGnome`].

/// UUID of the AppIndicator and KStatusNotifierItem Support extension.
pub const EXTENSION_UUID: &str = "appindicatorsupport@rgcjonas.gmail.com";

/// `org.gnome.Shell.Extensions` `GetExtensionInfo` state of a running extension.
const STATE_ACTIVE: f64 = 1.0;

/// Whether a tray icon can be seen on this desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TrayHostState {
    /// Not GNOME: the tray works without anything extra.
    #[default]
    NotGnome,
    /// GNOME with a StatusNotifierItem host running.
    GnomeWithHost,
    /// GNOME, no host and the extension is not installed.
    GnomeMissing,
    /// GNOME, no host; the extension is installed but not running.
    GnomeInstalledDisabled,
}

impl TrayHostState {
    pub fn is_gnome(self) -> bool {
        self != Self::NotGnome
    }

    /// Whether installing or enabling the extension would make the icon appear.
    pub fn extension_needed(self) -> bool {
        matches!(self, Self::GnomeMissing | Self::GnomeInstalledDisabled)
    }
}

/// How an installation attempt ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallOutcome {
    /// Installed and running; the tray host is available.
    Installed,
    /// The user declined GNOME Shell's confirmation.
    Cancelled,
    /// Installed, but GNOME Shell only loads it after the next sign-in.
    NeedsRelogin,
    /// GNOME Shell refuses extension installation on this system.
    Blocked(String),
    Failed(String),
}

/// Whether `XDG_CURRENT_DESKTOP` (a colon-separated list such as `ubuntu:GNOME`) names GNOME.
pub fn is_gnome_desktop(current_desktop: Option<&str>) -> bool {
    current_desktop.is_some_and(|value| {
        value
            .split(':')
            .any(|part| part.trim().eq_ignore_ascii_case("gnome"))
    })
}

/// The state from what was observed: the desktop, whether a StatusNotifierItem host owns its bus
/// name and the extension's reported state (`None` when it is not installed).
pub fn host_state(gnome: bool, host_running: bool, extension_state: Option<f64>) -> TrayHostState {
    if !gnome {
        TrayHostState::NotGnome
    } else if host_running || extension_state == Some(STATE_ACTIVE) {
        TrayHostState::GnomeWithHost
    } else if extension_state.is_some() {
        TrayHostState::GnomeInstalledDisabled
    } else {
        TrayHostState::GnomeMissing
    }
}

/// What `InstallRemoteExtension` answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallReply {
    Successful,
    Cancelled,
    Unexpected(String),
}

/// Maps the result string of `InstallRemoteExtension`.
pub fn install_reply(result: &str) -> InstallReply {
    match result {
        "successful" => InstallReply::Successful,
        "cancelled" => InstallReply::Cancelled,
        other => InstallReply::Unexpected(other.to_owned()),
    }
}

/// Maps a D-Bus error from the install call; `name` is the error name and `message` its text.
pub fn install_error(name: &str, message: &str) -> InstallOutcome {
    let blocked = name.ends_with("NotAllowed") || name.ends_with("AccessDenied");
    let reason = if message.is_empty() { name } else { message };
    if blocked {
        InstallOutcome::Blocked(reason.to_owned())
    } else {
        InstallOutcome::Failed(reason.to_owned())
    }
}

/// The outcome once the extension is installed and an enable was requested: it is only usable
/// now when GNOME Shell reports it running.
pub fn enabled_outcome(extension_state: Option<f64>) -> InstallOutcome {
    if extension_state == Some(STATE_ACTIVE) {
        InstallOutcome::Installed
    } else {
        InstallOutcome::NeedsRelogin
    }
}

/// Tray host detection and extension installation for the running desktop.
pub struct TrayHost;

#[cfg(target_os = "linux")]
mod dbus {
    use std::collections::HashMap;
    use std::time::Duration;

    use zbus::zvariant::OwnedValue;
    use zbus::{Connection, DBusError, Proxy};

    use super::{
        enabled_outcome, host_state, install_error, install_reply, is_gnome_desktop,
        InstallOutcome, InstallReply, TrayHost, TrayHostState, EXTENSION_UUID,
    };

    const WATCHER: &str = "org.kde.StatusNotifierWatcher";
    const SHELL: &str = "org.gnome.Shell";
    const SHELL_PATH: &str = "/org/gnome/Shell";
    const EXTENSIONS: &str = "org.gnome.Shell.Extensions";
    const DETECT_TIMEOUT: Duration = Duration::from_secs(3);

    fn current_desktop() -> Option<String> {
        std::env::var("XDG_CURRENT_DESKTOP").ok()
    }

    impl TrayHost {
        /// Whether this is a GNOME session, from the environment alone.
        pub fn is_gnome() -> bool {
            is_gnome_desktop(current_desktop().as_deref())
        }

        /// Looks at the session bus; on any failure it assumes the host is there, so the page
        /// never offers an install it cannot verify.
        pub async fn detect() -> TrayHostState {
            if !Self::is_gnome() {
                return TrayHostState::NotGnome;
            }
            match tokio::time::timeout(DETECT_TIMEOUT, observe()).await {
                Ok(Ok((host_running, state))) => host_state(true, host_running, state),
                _ => TrayHostState::GnomeWithHost,
            }
        }

        /// Installs (when missing) and enables the extension through GNOME Shell.
        pub async fn install() -> InstallOutcome {
            match install_inner().await {
                Ok(outcome) => outcome,
                Err(error) => describe(&error),
            }
        }
    }

    async fn observe() -> zbus::Result<(bool, Option<f64>)> {
        let connection = Connection::session().await?;
        let host_running = zbus::fdo::DBusProxy::new(&connection)
            .await?
            .name_has_owner(WATCHER.try_into()?)
            .await?;
        // GNOME Shell may not answer on its bus name; that only means "not installed".
        let state = extension_state(&connection).await.unwrap_or(None);
        Ok((host_running, state))
    }

    async fn extensions(connection: &Connection) -> zbus::Result<Proxy<'static>> {
        Proxy::new(connection, SHELL, SHELL_PATH, EXTENSIONS).await
    }

    /// The extension's `state`, or `None` when GNOME Shell has no such extension.
    async fn extension_state(connection: &Connection) -> zbus::Result<Option<f64>> {
        let info: HashMap<String, OwnedValue> = extensions(connection)
            .await?
            .call("GetExtensionInfo", &(EXTENSION_UUID,))
            .await?;
        Ok(info.get("state").and_then(|v| f64::try_from(&**v).ok()))
    }

    async fn install_inner() -> zbus::Result<InstallOutcome> {
        let connection = Connection::session().await?;
        let shell = extensions(&connection).await?;
        if extension_state(&connection).await?.is_none() {
            let result: String = shell
                .call("InstallRemoteExtension", &(EXTENSION_UUID,))
                .await?;
            match install_reply(&result) {
                InstallReply::Successful => {}
                InstallReply::Cancelled => return Ok(InstallOutcome::Cancelled),
                InstallReply::Unexpected(other) => {
                    return Ok(InstallOutcome::Failed(format!(
                        "GNOME Shell answered \"{other}\""
                    )))
                }
            }
        }
        let _enabled: bool = shell.call("EnableExtension", &(EXTENSION_UUID,)).await?;
        Ok(enabled_outcome(extension_state(&connection).await?))
    }

    fn describe(error: &zbus::Error) -> InstallOutcome {
        match error {
            zbus::Error::MethodError(name, message, _) => {
                install_error(name.as_str(), message.as_deref().unwrap_or(""))
            }
            zbus::Error::FDO(fdo) => {
                install_error(fdo.name().as_str(), fdo.description().unwrap_or(""))
            }
            other => InstallOutcome::Failed(other.to_string()),
        }
    }
}

#[cfg(not(target_os = "linux"))]
impl TrayHost {
    pub fn is_gnome() -> bool {
        false
    }

    pub async fn detect() -> TrayHostState {
        TrayHostState::NotGnome
    }

    pub async fn install() -> InstallOutcome {
        InstallOutcome::Failed("The tray extension is only used on GNOME".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gnome_is_recognised_in_a_desktop_list() {
        assert!(is_gnome_desktop(Some("GNOME")));
        assert!(is_gnome_desktop(Some("ubuntu:GNOME")));
        assert!(is_gnome_desktop(Some("gnome-classic:GNOME")));
        assert!(is_gnome_desktop(Some("gnome")));
    }

    #[test]
    fn other_desktops_are_not_gnome() {
        assert!(!is_gnome_desktop(Some("KDE")));
        assert!(!is_gnome_desktop(Some("X-Cinnamon")));
        assert!(!is_gnome_desktop(Some("XFCE")));
        assert!(!is_gnome_desktop(Some("")));
        assert!(!is_gnome_desktop(None));
        assert!(
            !is_gnome_desktop(Some("gnome-flashback")),
            "only an exact GNOME entry counts"
        );
    }

    #[test]
    fn a_non_gnome_desktop_never_needs_the_extension() {
        for host in [false, true] {
            for state in [None, Some(1.0), Some(2.0)] {
                assert_eq!(host_state(false, host, state), TrayHostState::NotGnome);
            }
        }
    }

    #[test]
    fn gnome_state_follows_the_host_and_the_extension() {
        assert_eq!(host_state(true, true, None), TrayHostState::GnomeWithHost);
        assert_eq!(
            host_state(true, false, Some(1.0)),
            TrayHostState::GnomeWithHost
        );
        assert_eq!(host_state(true, false, None), TrayHostState::GnomeMissing);
        for state in [2.0, 3.0, 4.0, 6.0] {
            assert_eq!(
                host_state(true, false, Some(state)),
                TrayHostState::GnomeInstalledDisabled,
                "state {state}"
            );
        }
    }

    #[test]
    fn only_a_missing_or_disabled_extension_is_installable() {
        assert!(TrayHostState::GnomeMissing.extension_needed());
        assert!(TrayHostState::GnomeInstalledDisabled.extension_needed());
        assert!(!TrayHostState::GnomeWithHost.extension_needed());
        assert!(!TrayHostState::NotGnome.extension_needed());
        assert!(TrayHostState::GnomeWithHost.is_gnome());
        assert!(!TrayHostState::NotGnome.is_gnome());
    }

    #[test]
    fn install_results_map_to_replies() {
        assert_eq!(install_reply("successful"), InstallReply::Successful);
        assert_eq!(install_reply("cancelled"), InstallReply::Cancelled);
        assert_eq!(
            install_reply("odd"),
            InstallReply::Unexpected("odd".to_owned())
        );
    }

    #[test]
    fn install_errors_split_blocked_from_failed() {
        assert_eq!(
            install_error(
                "org.gnome.Shell.Extensions.Error.NotAllowed",
                "Extension installation is not allowed"
            ),
            InstallOutcome::Blocked("Extension installation is not allowed".to_owned())
        );
        assert_eq!(
            install_error(
                "org.gnome.Shell.Extensions.Error.InfoDownloadFailed",
                "offline"
            ),
            InstallOutcome::Failed("offline".to_owned())
        );
        assert_eq!(
            install_error("org.freedesktop.DBus.Error.ServiceUnknown", ""),
            InstallOutcome::Failed("org.freedesktop.DBus.Error.ServiceUnknown".to_owned())
        );
    }

    #[test]
    fn a_running_extension_is_installed_and_anything_else_waits_for_sign_in() {
        assert_eq!(enabled_outcome(Some(1.0)), InstallOutcome::Installed);
        assert_eq!(enabled_outcome(Some(6.0)), InstallOutcome::NeedsRelogin);
        assert_eq!(enabled_outcome(None), InstallOutcome::NeedsRelogin);
    }
}
