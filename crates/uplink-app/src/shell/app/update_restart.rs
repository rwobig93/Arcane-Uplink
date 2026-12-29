//! Restarting the app after a package upgrade replaced it while it runs (Linux). Windows closes
//! and reopens the app from the service, so nothing here ever applies there.

use iced::widget::{column, container, row, text};
use iced::{Alignment, Element, Length, Task};
use semver::Version;
use uplink_core::build_identity::BuildIdentity;
use uplink_core::flatpak::Flatpak;
use uplink_host::hostlog::HostLog;
use uplink_host::update_exit::UpdateExit;
use uplink_proto::client::ConnectionStatus;
use uplink_proto::handshake::OutdatedSide;

use super::{App, Message, Relaunching};
use crate::kit::badge::{Badge, Tone};
use crate::kit::focus_button::focus_button;
use crate::platform::relaunch::Relaunch;
use crate::shell::degraded::DegradedMode;
use crate::theme::{ButtonKind, Palette};

const HEADLINE: &str = "Arcane Uplink was updated";
const RESTART_DETAIL: &str = "Restart the app to use the new version.";
const QUIT_DETAIL: &str = "Quit the app and open it again to use the new version.";

/// Whether the app on disk is newer than the running one, and what was already tried.
pub(crate) struct UpdateRestart {
    pub(super) replaced: fn() -> bool,
    pub(super) exit_ends_copy: fn() -> bool,
    /// A development build never restarts for an installed update.
    pub(super) development: bool,
    /// Inside a Flatpak the service's update leaves the app as it is, and a restart would open
    /// the same version again.
    pub(super) sandboxed: bool,
    pub(super) pending: bool,
    pub(super) attempted: bool,
    /// A restart would leave no app running, so none is offered.
    pub(super) manual_only: bool,
}

impl UpdateRestart {
    pub(super) fn new() -> Self {
        Self {
            replaced: Relaunch::replaced,
            exit_ends_copy: Relaunch::exit_ends_copy,
            development: BuildIdentity::current().is_dev(),
            sandboxed: Flatpak::is_active(),
            pending: false,
            attempted: false,
            manual_only: false,
        }
    }

    /// Decides again for a new connection status. A status that says nothing about versions,
    /// such as the service restarting, keeps the last answer.
    pub(super) fn observe(&mut self, status: &ConnectionStatus) {
        let Some(newer) = Self::service_is_newer(env!("CARGO_PKG_VERSION"), status) else {
            return;
        };
        let pending = newer && !self.development && !self.sandboxed && (self.replaced)();
        if pending && !self.pending {
            self.manual_only = (self.exit_ends_copy)();
            HostLog::record(format_args!(
                "restart: the app was updated (restart by hand: {})",
                self.manual_only
            ));
        }
        self.pending = pending;
    }

    /// Whether the service at the other end is newer than app version `own`; `None` when the
    /// status does not tell.
    pub(crate) fn service_is_newer(own: &str, status: &ConnectionStatus) -> Option<bool> {
        match status {
            ConnectionStatus::Connected { agent_version, .. } => Some(matches!(
                (Version::parse(agent_version), Version::parse(own)),
                (Ok(agent), Ok(app)) if agent.cmp_precedence(&app).is_gt()
            )),
            ConnectionStatus::Disconnected { .. } => {
                (DegradedMode::derive(status).outdated() == Some(OutdatedSide::App)).then_some(true)
            }
            ConnectionStatus::Connecting { .. } => None,
        }
    }

    /// Whether the one automatic restart is still to be made.
    fn wanted(&self, enabled: bool) -> bool {
        self.pending && enabled && !self.attempted && !self.manual_only
    }

    pub(super) fn banner<'a>(
        &self,
        relaunching: Relaunching,
        p: Palette,
    ) -> Option<Element<'a, Message>> {
        if !self.pending {
            return None;
        }
        let detail = if self.manual_only {
            QUIT_DETAIL
        } else {
            RESTART_DETAIL
        };
        let body = column![
            text(HEADLINE).size(14).color(p.text),
            text(detail).size(12).color(p.text_secondary),
        ]
        .spacing(2)
        .width(Length::Fill);
        let mut content = row![Badge::new("Updated").tone(Tone::Info).view(p), body]
            .spacing(12)
            .align_y(Alignment::Center);
        if !self.manual_only {
            content = content.push(
                focus_button(p, text("Restart now").size(12))
                    .padding([4, 10])
                    .style(p.button(ButtonKind::Ghost))
                    .on_press_maybe(
                        (relaunching == Relaunching::Idle).then_some(Message::RestartNow),
                    ),
            );
        }
        Some(
            container(content)
                .width(Length::Fill)
                .padding([10, 14])
                .style(p.tinted(Tone::Info.color(&p)))
                .into(),
        )
    }
}

impl App {
    /// Restarts for an update once nothing would be lost by it. A hidden window stays hidden.
    pub(super) fn restart_after_update(&mut self) -> Task<Message> {
        if !self.update_restart.wanted(self.ctx.ui.restart_after_update)
            || self.relaunching != Relaunching::Idle
            || self.holds_restart()
        {
            return Task::none();
        }
        self.update_restart.attempted = true;
        if let Some(store) = &self.ctx.tray_settings {
            store.set_hidden_at_update_exit(UpdateExit::hidden_flag_from_visibility(Some(
                self.ctx.main_visible,
            )));
        }
        self.restart_now()
    }

    /// Clears the flag of a restart that did not happen, so the next launch shows its window.
    pub(super) fn forget_hidden_window(&self) {
        if let Some(store) = &self.ctx.tray_settings {
            store.set_hidden_at_update_exit(false);
        }
    }

    /// Whether a dialog, export, delete or unsaved edit is open anywhere.
    fn holds_restart(&self) -> bool {
        self.restart_prompt.is_some()
            || self.guidance_open
            || self.entity_flow.is_open()
            || self.features.blocks_restart(&self.ctx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connected(version: &str) -> ConnectionStatus {
        ConnectionStatus::Connected {
            protocol_version: 2,
            agent_version: version.into(),
        }
    }

    fn refused(server_supported: u16) -> ConnectionStatus {
        use uplink_proto::client::ClientError;
        use uplink_proto::handshake::{HandshakeError, HandshakeRejection};
        let error = ClientError::from(HandshakeError::Rejected {
            reason: HandshakeRejection::VersionMismatch,
            server_supported: vec![server_supported],
        });
        ConnectionStatus::Disconnected {
            last_error: Some(error.to_string()),
            access_denied: false,
            retry_in_ms: 500,
        }
    }

    fn observed(replaced: fn() -> bool, status: &ConnectionStatus) -> UpdateRestart {
        let mut update = UpdateRestart {
            replaced,
            exit_ends_copy: || false,
            development: false,
            ..UpdateRestart::new()
        };
        update.observe(status);
        update
    }

    #[test]
    fn only_a_newer_service_counts() {
        let newer = |version| UpdateRestart::service_is_newer("1.9.0", &connected(version));
        assert_eq!(newer("1.10.0"), Some(true));
        assert_eq!(newer("2.0.0"), Some(true));
        assert_eq!(newer("1.9.0"), Some(false));
        assert_eq!(newer("1.9.0+build.2"), Some(false));
        assert_eq!(newer("1.9.0-rc.1"), Some(false));
        assert_eq!(newer("1.8.7"), Some(false));
        assert_eq!(newer("unknown"), Some(false));
    }

    #[test]
    fn a_replaced_app_restarts_for_a_newer_service_or_one_it_is_too_old_for() {
        let newer = connected("999.0.0");
        assert!(observed(|| true, &newer).wanted(true));
        let outdated = refused(uplink_proto::handshake::PROTOCOL_VERSION + 1);
        assert!(observed(|| true, &outdated).wanted(true));
    }

    #[test]
    fn nothing_restarts_without_every_condition() {
        let newer = connected("999.0.0");
        assert!(!observed(|| false, &newer).wanted(true), "not replaced");
        assert!(!observed(|| true, &newer).wanted(false), "setting off");
        let own = connected(env!("CARGO_PKG_VERSION"));
        assert!(!observed(|| true, &own).wanted(true), "equal");
        assert!(
            !observed(|| true, &connected("0.0.1")).wanted(true),
            "older"
        );
        let old_service = refused(uplink_proto::handshake::PROTOCOL_VERSION - 2);
        assert!(!observed(|| true, &old_service).wanted(true));
        let mut development = observed(|| false, &newer);
        development.development = true;
        development.replaced = || true;
        development.observe(&newer);
        assert!(!development.wanted(true), "development build");
    }

    #[test]
    fn a_flatpak_never_restarts_or_announces_a_new_version() {
        let newer = connected("999.0.0");
        let mut update = observed(|| false, &newer);
        update.sandboxed = true;
        update.replaced = || true;
        update.observe(&newer);
        assert!(!update.pending);
        assert!(!update.wanted(true));
    }

    #[test]
    fn a_dropped_connection_keeps_the_answer_and_an_older_service_withdraws_it() {
        let mut update = observed(|| true, &connected("999.0.0"));
        update.observe(&ConnectionStatus::Connecting { attempt: 1 });
        assert!(update.wanted(true));
        update.observe(&connected("0.0.1"));
        assert!(!update.wanted(true));
    }
}
