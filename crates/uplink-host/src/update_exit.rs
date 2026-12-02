//! Leaves cleanly when the agent starts installing an update (Windows).
//!
//! The agent records which sessions run the UI, then publishes
//! `InstallState::Installing` on the `updates` status topic and launches the
//! installer, which replaces `uplink-ui.exe`. The installer force-kills a
//! still-running UI in silent mode; this asks the app to exit first, through
//! [`HostEvent::ExitForUpdate`], so nothing is torn down mid-write. The new
//! agent relaunches the UI in the recorded sessions afterwards.
//!
//! The app handles the event by recording whether its main window is hidden
//! ([`UpdateExit::hidden_flag_from_visibility`] and
//! [`crate::tray_settings::TraySettingsStore::set_hidden_at_update_exit`])
//! and then exiting.
//!
//! Linux does not use this: a deb/rpm upgrade does not need the old binary
//! gone and has no relaunch step.

use std::sync::Arc;
use std::time::Duration;

use uplink_proto::client::Connection;
use uplink_proto::updates::{Event, InstallState, Topic};

use crate::events::{HostEvent, HostEvents};
use crate::hostlog::host_log;

pub struct UpdateExit;

impl UpdateExit {
    /// Lets the UI show "Installing" before the process goes; well inside
    /// the time PREINSTALL takes to stop the agent service, which happens
    /// before the installer's own kill.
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

    /// The value to persist for `hidden_at_update_exit`, given the main
    /// window's visibility at the moment of exit.
    ///
    /// `None` - no main window, or the visibility query itself failed -
    /// fails safe to "not hidden": recorded as `false` so the relaunched UI
    /// shows the window rather than trapping the user behind a hidden flag
    /// it has no way to clear.
    pub fn hidden_flag_from_visibility(is_visible: Option<bool>) -> bool {
        match is_visible {
            Some(visible) => !visible,
            None => false,
        }
    }

    /// Follows the update status on `connection` and emits
    /// [`HostEvent::ExitForUpdate`] once the grace period after `Installing`
    /// has passed; returns when the connection ends (the caller re-spawns it
    /// after a reconnect).
    pub async fn watch(connection: Connection, events: Arc<dyn HostEvents>) {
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
                host_log!("exit: update install - requesting app exit");
                events.emit(HostEvent::ExitForUpdate);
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

    /// The flag written for the next launch is the opposite of "visible",
    /// and a query that could not tell (no window, or the visibility call
    /// itself failing) fails safe to "not hidden" so a relaunch is never
    /// trapped behind a stale hidden flag.
    #[test]
    fn hidden_flag_is_the_inverse_of_visibility_and_fails_safe_when_unknown() {
        assert!(!UpdateExit::hidden_flag_from_visibility(Some(true)));
        assert!(UpdateExit::hidden_flag_from_visibility(Some(false)));
        assert!(!UpdateExit::hidden_flag_from_visibility(None));
    }
}
