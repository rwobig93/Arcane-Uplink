//! Leaves cleanly when the agent starts installing an update (item 12-3,
//! Windows only).
//!
//! The agent records which sessions run the UI, then publishes
//! `InstallState::Installing` on the `updates` status topic and launches the
//! NSIS installer, which replaces `uplink-ui.exe`. The Tauri NSIS template
//! force-kills a still-running UI in silent mode; this exits first, through
//! the normal `AppHandle::exit` path (logged via [`crate::hostlog`]), so
//! nothing is torn down mid-write. The new agent relaunches the UI in the
//! recorded sessions afterwards.
//!
//! Linux does not use this: a deb/rpm upgrade does not need the old binary
//! gone and 12-4 has no relaunch step.

use std::time::Duration;

use tauri::{AppHandle, Manager};
use uplink_proto::updates::{Event, InstallState, Topic};

use crate::hostlog::host_log;
use crate::ipc::IpcState;
use crate::tray::TrayState;

pub struct UpdateExit;

impl UpdateExit {
    /// Lets the webview show "Installing" before the process goes; well
    /// inside the time PREINSTALL takes to stop the agent service, which
    /// happens before the installer's own kill.
    pub const GRACE: Duration = Duration::from_millis(1500);

    /// The version being installed, when the agent is handing over to the
    /// installer. `Downloading` does not count: nothing is replaced yet and a
    /// failed download must leave the UI running.
    pub fn installing_version(state: &InstallState) -> Option<&str> {
        match state {
            InstallState::Installing { version } => Some(version),
            InstallState::Idle | InstallState::Downloading { .. } | InstallState::Failed { .. } => {
                None
            }
        }
    }

    /// The value to persist for `hidden_at_update_exit` (item 13-4), given
    /// the main window's `is_visible()` result at the moment of exit.
    ///
    /// `None` - no main window, or the visibility query itself failed -
    /// fails safe to "not hidden": recorded as `false` so the relaunched UI
    /// shows the window rather than trapping the user behind a hidden flag
    /// it has no way to clear.
    fn hidden_flag_from_visibility(is_visible: Option<bool>) -> bool {
        match is_visible {
            Some(visible) => !visible,
            None => false,
        }
    }

    /// Records whether the main window is hidden right now, so the UI the
    /// agent relaunches after the install can start in the same state. Must
    /// run before [`AppHandle::exit`] - once that call returns there is no
    /// guarantee anything else runs.
    fn record_hidden_at_exit(app: &AppHandle) {
        let is_visible = app
            .get_webview_window("main")
            .and_then(|window| window.is_visible().ok());
        let hidden = Self::hidden_flag_from_visibility(is_visible);
        host_log!("exit: recording hidden_at_update_exit={hidden} for the next launch");
        app.state::<TrayState>()
            .settings()
            .set_hidden_at_update_exit(hidden);
    }

    /// Follows the update status on the current agent connection and exits
    /// the app on `Installing`; returns when the connection ends (the caller
    /// re-spawns it after a reconnect).
    pub async fn watch(app: AppHandle) {
        let Ok(connection) = app.state::<IpcState>().connection() else {
            return;
        };
        let Ok(mut subscription) = connection.subscribe(&Topic::Status).await else {
            return;
        };
        while let Some(Ok(Event::Status(status))) = subscription.next().await {
            if let Some(version) = Self::installing_version(&status.install) {
                host_log!(
                    "exit: agent is installing update {version} - leaving in {} ms so the installer can replace the UI",
                    Self::GRACE.as_millis()
                );
                tokio::time::sleep(Self::GRACE).await;
                Self::record_hidden_at_exit(&app);
                host_log!("exit: update install - calling app.exit(0)");
                app.exit(0);
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_installing_state_makes_the_ui_leave() {
        assert_eq!(
            UpdateExit::installing_version(&InstallState::Installing {
                version: "0.2.0".into()
            }),
            Some("0.2.0")
        );
        for stays in [
            InstallState::Idle,
            InstallState::Downloading {
                version: "0.2.0".into(),
            },
            InstallState::Failed {
                version: "0.2.0".into(),
                reason: "sha256".into(),
            },
        ] {
            assert_eq!(UpdateExit::installing_version(&stays), None, "{stays:?}");
        }
    }

    #[test]
    fn the_grace_period_is_short() {
        assert!(UpdateExit::GRACE <= Duration::from_secs(3));
    }

    /// Item 13-4: the flag written for the next launch is the opposite of
    /// "visible", and a query that could not tell (no window, or the
    /// `is_visible()` call itself failing) fails safe to "not hidden" so a
    /// relaunch is never trapped behind a stale hidden flag.
    #[test]
    fn hidden_flag_is_the_inverse_of_visibility_and_fails_safe_when_unknown() {
        assert!(!UpdateExit::hidden_flag_from_visibility(Some(true)));
        assert!(UpdateExit::hidden_flag_from_visibility(Some(false)));
        assert!(!UpdateExit::hidden_flag_from_visibility(None));
    }
}
