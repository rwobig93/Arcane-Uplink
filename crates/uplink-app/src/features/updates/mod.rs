//! Updates: the sidebar footer, the Settings section and the allowed-hours form.
//!
//! The agent owns the whole update state machine (check, download, verify, install); this
//! feature mirrors its `UpdateStatus` and sends `CheckNow`, `SetSettings` and `Install`.
//! [`State::view`] is the sidebar footer, [`State::section_view`] the full Settings section and
//! [`State::settings_view`] the form alone for the Settings screen to embed.

mod client;
mod footer;
mod section;
pub mod validation;

use std::time::Duration;

use iced::futures::{stream, Stream, StreamExt};
use iced::{Element, Subscription, Task};
use uplink_core::flatpak::Flatpak;
use uplink_core::SafeUrl;
use uplink_host::shell_actions::{ShellActionError, ShellActions};
use uplink_proto::client::ConnectionStatus;
use uplink_proto::updates::{Event, UpdateSettings, UpdateStatus};

use self::client::{Failure, StreamMessage, UpdatesClient};
pub use self::footer::FooterState;
use crate::features::about::links::REPOSITORY_URL;
use crate::format::quiet_hours::{minutes_to_time_input, time_input_to_minutes};
use crate::kit::command_block::{self, CommandBlock};
use crate::kit::toast::ToastOptions;
use crate::shell::app::update_restart::UpdateRestart;
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::shell::pillar::PillarEvent;

pub(crate) const OWNER: &str = "updates";
/// One sweep of the download progress bar.
const SWEEP_PERIOD: Duration = Duration::from_millis(1600);

#[derive(Debug)]
pub struct State {
    client: UpdatesClient,
    /// Inside a Flatpak, where an install updates the service and not this app.
    sandboxed: bool,
    /// Inside a Flatpak: the version of the connected service when it is newer than this app.
    newer_service: Option<String>,
    status: Option<UpdateStatus>,
    settings: Option<UpdateSettings>,
    /// Why the agent cannot serve updates right now; `None` while it can.
    unavailable: Option<String>,
    subscription: Option<u64>,
    check_pending: bool,
    install_pending: bool,
    save_pending: bool,
    check_error: Option<String>,
    install_error: Option<String>,
    save_error: Option<String>,
    start_edit: Option<String>,
    end_edit: Option<String>,
    interval_edit: Option<String>,
    status_command: CommandBlock,
}

#[derive(Debug, Clone)]
pub enum Message {
    /// The agent connection came up (`true`) or went away.
    Connection(bool),
    Pillar(PillarEvent),
    StatusLoaded(Result<Box<UpdateStatus>, Failure>),
    SettingsLoaded(Result<UpdateSettings, Failure>),
    CheckNow,
    Checked(Result<Box<UpdateStatus>, Failure>),
    Install(String),
    Installed(Result<Box<UpdateStatus>, Failure>),
    SetCheckEnabled(bool),
    SetAutoUpdate(bool),
    StartEdited(String),
    EndEdited(String),
    IntervalEdited(String),
    SaveInterval,
    SaveHours,
    Saved(Result<UpdateSettings, Failure>),
    OpenReleasePage(String),
    StatusCommand(command_block::Message),
    /// The app's own setting, not one of the service's.
    SetRestartAfterUpdate(bool),
}

impl State {
    pub fn new(ctx: &AppCtx) -> Self {
        Self {
            client: UpdatesClient::new(ctx.host.clone()),
            sandboxed: Flatpak::is_active(),
            newer_service: None,
            status: None,
            settings: None,
            unavailable: None,
            subscription: None,
            check_pending: false,
            install_pending: false,
            save_pending: false,
            check_error: None,
            install_error: None,
            save_error: None,
            start_edit: None,
            end_edit: None,
            interval_edit: None,
            status_command: CommandBlock::new(footer::STATUS_COMMAND),
        }
    }

    pub fn update(&mut self, message: Message, ctx: &mut AppCtx) -> Task<Message> {
        let task = match message {
            Message::Connection(true) => {
                self.observe_service(&ctx.connection);
                self.on_connected(ctx)
            }
            Message::Connection(false) => {
                self.newer_service = None;
                self.subscription = None;
                self.unavailable = Some(Failure::NotConnected.message());
                Task::none()
            }
            Message::Pillar(event) => {
                self.on_pillar(&event);
                Task::none()
            }
            Message::StatusLoaded(result) => {
                self.on_status(result);
                Task::none()
            }
            Message::SettingsLoaded(result) => {
                match result {
                    Ok(settings) => {
                        self.settings = Some(settings);
                        self.unavailable = None;
                    }
                    Err(failure) => self.on_unavailable(&failure),
                }
                Task::none()
            }
            Message::CheckNow => {
                self.check_pending = true;
                self.check_error = None;
                Task::perform(self.client.clone().check_now(), Message::Checked)
            }
            Message::Checked(result) => {
                self.check_pending = false;
                match result {
                    Ok(status) => self.status = Some(*status),
                    Err(failure) => self.check_error = Some(failure.message()),
                }
                Task::none()
            }
            Message::Install(version) => {
                self.install_pending = true;
                self.install_error = None;
                Task::perform(self.client.clone().install(version), Message::Installed)
            }
            Message::Installed(result) => {
                self.install_pending = false;
                match result {
                    Ok(status) => self.status = Some(*status),
                    Err(failure) => self.install_error = Some(failure.message()),
                }
                Task::none()
            }
            Message::SetCheckEnabled(enabled) => self.save_with(|s| s.check_enabled = enabled),
            Message::SetAutoUpdate(enabled) => self.save_with(|s| s.auto_update = enabled),
            Message::StartEdited(value) => {
                self.start_edit = Some(value);
                Task::none()
            }
            Message::EndEdited(value) => {
                self.end_edit = Some(value);
                Task::none()
            }
            Message::IntervalEdited(value) => {
                self.interval_edit = Some(value);
                Task::none()
            }
            Message::SaveInterval => self.save_interval(),
            Message::SaveHours => self.save_hours(),
            Message::Saved(result) => {
                self.save_pending = false;
                match result {
                    Ok(settings) => {
                        self.settings = Some(settings);
                        self.start_edit = None;
                        self.end_edit = None;
                        self.interval_edit = None;
                    }
                    Err(failure) => self.save_error = Some(failure.message()),
                }
                Task::none()
            }
            Message::OpenReleasePage(url) => {
                let opened = SafeUrl::parse(&url, false)
                    .map_err(|error| ShellActionError::Launch(error.to_string()))
                    .and_then(|url| ShellActions::open_url(&url));
                if let Err(error) = opened {
                    tracing::warn!(%error, "could not open the release page");
                    ctx.toast(
                        ToastOptions::error(crate::copy::shell_action_failed(&error))
                            .title("Could not open the page"),
                    );
                }
                Task::none()
            }
            Message::StatusCommand(message) => match self.status_command.update(message) {
                Some(copied) => {
                    ctx.toast(copied.toast());
                    copied.write()
                }
                None => Task::none(),
            },
            Message::SetRestartAfterUpdate(enabled) => {
                ctx.update_config(|c| c.restart_after_update = enabled);
                Task::none()
            }
        };
        ctx.sidebar.update_label = self.footer_state().label(self.sandboxed);
        task
    }

    /// The sidebar footer; empty while there is nothing to update to.
    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        footer::view(self, ctx)
    }

    /// The full Settings > Updates section: version, last check, actions and the form.
    pub fn section_view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        section::section(self, ctx)
    }

    /// Automatic-check and allowed-hours controls, without the surrounding panel.
    pub fn settings_view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        section::form(self, ctx)
    }

    pub fn subscription(&self, ctx: &AppCtx) -> Subscription<Message> {
        let connected = matches!(ctx.connection, ConnectionStatus::Connected { .. });
        Subscription::run_with((connected, ctx.unconfirmed_changes), connection_changes)
    }

    /// Whether the sidebar footer's download sweep moves; the footer shows on every route.
    pub fn wants_frames(&self, ctx: &AppCtx) -> bool {
        matches!(self.footer_state(), FooterState::Downloading { .. }) && !ctx.clock.reduced()
    }

    /// Whether a restart of the app would lose an edit or a save of the update settings.
    pub fn blocks_restart(&self) -> bool {
        self.save_pending
            || self.start_edit.is_some()
            || self.end_edit.is_some()
            || self.interval_edit.is_some()
    }

    /// What the footer shows for the latest agent status.
    pub fn footer_state(&self) -> FooterState {
        FooterState::from_status(self.status.as_ref())
    }

    /// Notes a service that has moved past a Flatpak's app, which no service update changes.
    fn observe_service(&mut self, status: &ConnectionStatus) {
        let newer = self.sandboxed
            && UpdateRestart::service_is_newer(env!("CARGO_PKG_VERSION"), status) == Some(true);
        self.newer_service = match status {
            ConnectionStatus::Connected { agent_version, .. } if newer => {
                Some(agent_version.clone())
            }
            _ => None,
        };
    }

    /// Says that the app is behind the service, naming both versions.
    fn app_notice(&self) -> Option<String> {
        self.newer_service.as_ref().map(|service| {
            format!(
                "This app (v{}) is older than the service (v{service}). The Flatpak app updates \
                 separately.",
                env!("CARGO_PKG_VERSION")
            )
        })
    }

    /// The release page of the latest known release, else the list of releases.
    fn release_page(&self) -> String {
        self.status
            .as_ref()
            .and_then(|status| status.latest.as_ref())
            .map(|latest| latest.release_page_url.clone())
            .filter(|page| !page.is_empty())
            .unwrap_or_else(|| format!("{REPOSITORY_URL}/-/releases"))
    }

    fn on_connected(&mut self, ctx: &AppCtx) -> Task<Message> {
        let _guard = ctx.runtime.enter();
        if let Some(id) = self.subscription.take() {
            self.client.unsubscribe(id);
        }
        self.subscription = self.client.subscribe(OWNER);
        Task::batch([
            Task::perform(self.client.clone().status(), Message::StatusLoaded),
            Task::perform(self.client.clone().settings(), Message::SettingsLoaded),
        ])
    }

    fn on_pillar(&mut self, event: &PillarEvent) {
        if self.subscription != Some(event.subscription) {
            return;
        }
        match StreamMessage::parse(&event.data) {
            StreamMessage::Event(Event::Status(status)) => {
                self.status = Some(status);
                self.unavailable = None;
            }
            StreamMessage::Degraded(_) => self.unavailable = Some(Failure::NotConnected.message()),
            StreamMessage::Error(_) | StreamMessage::Ignored => {}
        }
    }

    fn on_status(&mut self, result: Result<Box<UpdateStatus>, Failure>) {
        match result {
            Ok(status) => {
                self.status = Some(*status);
                self.unavailable = None;
            }
            Err(failure) => self.on_unavailable(&failure),
        }
    }

    fn on_unavailable(&mut self, failure: &Failure) {
        if failure.is_unavailable() {
            self.unavailable = Some(failure.message());
        }
    }

    fn save_with(&mut self, change: impl FnOnce(&mut UpdateSettings)) -> Task<Message> {
        let Some(mut settings) = self.settings else {
            return Task::none();
        };
        change(&mut settings);
        self.save(settings)
    }

    fn save_interval(&mut self) -> Task<Message> {
        let Some(hours) = validation::parse_interval_hours(&self.interval_text()) else {
            return Task::none();
        };
        self.save_with(|s| s.check_interval_hours = hours)
    }

    /// Text of the check-interval field: the user's edit, else the agent's value.
    fn interval_text(&self) -> String {
        self.interval_edit.clone().unwrap_or_else(|| {
            self.settings
                .as_ref()
                .map(|s| s.check_interval_hours.to_string())
                .unwrap_or_default()
        })
    }

    fn save_hours(&mut self) -> Task<Message> {
        let Some(mut settings) = self.settings else {
            return Task::none();
        };
        let (start, end) = self.hours_text();
        if !validation::validate_time_input(&start).valid
            || !validation::validate_time_input(&end).valid
        {
            return Task::none();
        }
        settings.allowed_hours.start_minute_of_day = time_input_to_minutes(&start);
        settings.allowed_hours.end_minute_of_day = time_input_to_minutes(&end);
        self.save(settings)
    }

    fn save(&mut self, settings: UpdateSettings) -> Task<Message> {
        self.save_pending = true;
        self.save_error = None;
        Task::perform(self.client.clone().set_settings(settings), Message::Saved)
    }

    /// Start and end text of the allowed-hours form: the user's edit, else the agent's value.
    fn hours_text(&self) -> (String, String) {
        let stored = |minute: fn(&UpdateSettings) -> u16| {
            self.settings
                .as_ref()
                .map(|s| minutes_to_time_input(i32::from(minute(s))))
                .unwrap_or_default()
        };
        (
            self.start_edit
                .clone()
                .unwrap_or_else(|| stored(|s| s.allowed_hours.start_minute_of_day)),
            self.end_edit
                .clone()
                .unwrap_or_else(|| stored(|s| s.allowed_hours.end_minute_of_day)),
        )
    }

    /// Position of the download bar in 0..1: a repeating eased sweep, still under reduced motion.
    fn sweep(&self, ctx: &ViewCtx) -> f32 {
        let phase = crate::kit::spinner::loop_phase(ctx.clock, SWEEP_PERIOD);
        phase * phase * (3.0 - 2.0 * phase)
    }

    fn install_in_progress(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(|status| status.install.in_progress())
    }
}

/// Emits the connection state once when the subscription starts, whenever it flips and after a
/// change that was not confirmed.
fn connection_changes(key: &(bool, u64)) -> impl Stream<Item = Message> + use<> {
    stream::once(std::future::ready(Message::Connection(key.0))).chain(stream::pending())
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

    #[test]
    fn a_flatpak_behind_its_service_names_both_versions_and_links_the_release() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let mut ctx = AppCtx::detached(runtime.handle().clone());
        let mut state = State::new(&ctx);
        state.sandboxed = true;
        ctx.connection = connected("999.0.0");
        let _ = state.update(Message::Connection(true), &mut ctx);
        let notice = state.app_notice().expect("notice");
        assert!(notice.contains("v999.0.0"), "{notice}");
        assert!(notice.contains(env!("CARGO_PKG_VERSION")), "{notice}");
        assert_eq!(state.release_page(), format!("{REPOSITORY_URL}/-/releases"));
        state.status = Some(UpdateStatus {
            latest: Some(uplink_proto::updates::ReleaseInfo {
                release_page_url: "https://example.test/999.0.0".into(),
                ..Default::default()
            }),
            ..UpdateStatus::default()
        });
        assert_eq!(state.release_page(), "https://example.test/999.0.0");

        let _ = state.update(Message::Connection(false), &mut ctx);
        assert_eq!(state.app_notice(), None, "not connected");
        state.observe_service(&connected(env!("CARGO_PKG_VERSION")));
        assert_eq!(state.app_notice(), None, "current");
        state.sandboxed = false;
        state.observe_service(&connected("999.0.0"));
        assert_eq!(state.app_notice(), None, "outside a Flatpak");
    }
}
