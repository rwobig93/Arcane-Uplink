//! Notifications tab: what happens to an event an exclusion matches.
//!
//! The mode lives in the service's event settings. While any System file changed exclusion
//! exists the service accepts a change only from an administrator, so the save goes through the
//! privileged call and can be refused.

use iced::widget::column;
use iced::{Element, Task};
use uplink_proto::client::ConnectionStatus;
use uplink_proto::events::{EventSettings, ExcludedMode};

use super::agent::exclusion_patterns_supported;
use super::form::{choices, error_line, hint, panel};
use crate::copy;
use crate::features::events::{EventsClient, Failure};
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::theme::Palette;

const FEATURE: &str = "the excluded events setting";
const SAVE_FAILED: &str = "Could not change what happens to excluded events";
const OPTIONS: [(ExcludedMode, &str); 2] =
    [(ExcludedMode::Log, "Log"), (ExcludedMode::Ignore, "Ignore")];

#[derive(Debug, Clone)]
pub enum Message {
    Load,
    Loaded(Result<EventSettings, Failure>),
    Choose(ExcludedMode),
    /// The result of a change, with the mode to restore when it failed.
    Saved(ExcludedMode, Result<EventSettings, Failure>),
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
enum Load {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed(String),
}

/// Whether the control can be used right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Availability {
    Ready,
    Offline,
    /// The connected service predates the setting.
    Unsupported,
}

impl Availability {
    pub fn of(connection: &ConnectionStatus) -> Self {
        match connection {
            ConnectionStatus::Connected { agent_version, .. } => {
                if exclusion_patterns_supported(agent_version) {
                    Self::Ready
                } else {
                    Self::Unsupported
                }
            }
            _ => Self::Offline,
        }
    }
}

#[derive(Debug)]
pub struct State {
    client: EventsClient,
    load: Load,
    mode: ExcludedMode,
    needs_approval: bool,
    saving: bool,
}

impl State {
    /// A save is running.
    pub fn blocks_restart(&self) -> bool {
        self.saving
    }

    pub fn new(ctx: &AppCtx) -> Self {
        Self {
            client: EventsClient::new(ctx.host.clone()),
            load: Load::Idle,
            mode: ExcludedMode::default(),
            needs_approval: false,
            saving: false,
        }
    }

    /// Fetches the stored mode; does nothing when the service cannot serve it.
    pub fn load(&mut self, connection: &ConnectionStatus) -> Task<Message> {
        if Availability::of(connection) != Availability::Ready {
            self.load = Load::Idle;
            return Task::none();
        }
        self.load = Load::Loading;
        Task::perform(self.client.clone().settings(), Message::Loaded)
    }

    pub fn update(&mut self, message: Message, ctx: &mut AppCtx) -> Task<Message> {
        match message {
            Message::Load => return self.load(&ctx.connection),
            Message::Loaded(Ok(settings)) => {
                self.mode = settings.excluded_mode;
                self.needs_approval = EventsClient::mode_change_needs_approval(&settings);
                self.load = Load::Ready;
            }
            Message::Loaded(Err(failure)) => self.load = Load::Failed(failure.message()),
            Message::Choose(mode) => {
                if !self.editable(&ctx.connection) || mode == self.mode {
                    return Task::none();
                }
                let previous = std::mem::replace(&mut self.mode, mode);
                self.saving = true;
                return Task::perform(self.client.clone().set_excluded_mode(mode), move |r| {
                    Message::Saved(previous, r)
                });
            }
            Message::Saved(previous, result) => {
                self.saving = false;
                match result {
                    Ok(settings) => {
                        self.mode = settings.excluded_mode;
                        self.needs_approval = EventsClient::mode_change_needs_approval(&settings);
                    }
                    Err(failure) => {
                        self.mode = previous;
                        ctx.toast_failure(SAVE_FAILED, &failure);
                    }
                }
            }
        }
        Task::none()
    }

    fn editable(&self, connection: &ConnectionStatus) -> bool {
        Availability::of(connection) == Availability::Ready
            && self.load == Load::Ready
            && !self.saving
    }

    pub fn view<'a>(&self, ctx: &ViewCtx) -> Element<'a, Message> {
        let p = ctx.palette;
        let availability = Availability::of(ctx.connection);
        let mut body = column![hint(
            "Log records the event quietly, without a notification or an alert. Ignore drops \
             it, so it is not recorded at all.",
            p,
        )]
        .spacing(10);
        body = body.push(self.control(availability, p));
        if let Some(note) = self.note(availability) {
            body = body.push(note.view(p));
        }
        panel("When an event is excluded", body, p)
    }

    fn control<'a>(&self, availability: Availability, p: Palette) -> Element<'a, Message> {
        let usable =
            availability == Availability::Ready && self.load == Load::Ready && !self.saving;
        let message = move |mode| Message::Choose(mode);
        if usable {
            choices(&OPTIONS, self.mode, message, p)
        } else {
            choices_disabled(self.mode, p)
        }
    }

    fn note(&self, availability: Availability) -> Option<Note> {
        match availability {
            Availability::Offline => Some(Note::Error(copy::NOT_CONNECTED.to_owned())),
            Availability::Unsupported => Some(Note::Error(copy::feature_unsupported(FEATURE))),
            Availability::Ready => match &self.load {
                Load::Failed(message) => Some(Note::Error(message.clone())),
                _ if self.needs_approval => Some(Note::Hint(
                    "Changing this needs administrator approval because System file changed \
                     events are excluded."
                        .to_owned(),
                )),
                _ => None,
            },
        }
    }

    #[cfg(test)]
    fn shows(&self) -> ExcludedMode {
        self.mode
    }
}

enum Note {
    Hint(String),
    Error(String),
}

impl Note {
    fn view<'a>(self, p: Palette) -> Element<'a, Message> {
        match self {
            Note::Hint(text) => hint(text, p),
            Note::Error(text) => error_line(text, p),
        }
    }
}

/// The choices with no press handler, so none of them reacts.
fn choices_disabled<'a>(current: ExcludedMode, p: Palette) -> Element<'a, Message> {
    use super::form::action;
    use crate::theme::ButtonKind;
    let buttons: Vec<Element<'a, Message>> = OPTIONS
        .iter()
        .map(|&(mode, label)| {
            let kind = if mode == current {
                ButtonKind::Primary
            } else {
                ButtonKind::Ghost
            };
            action(label, None, kind, p)
        })
        .collect();
    iced::widget::Row::with_children(buttons).spacing(8).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::settings::testing;
    use crate::kit::toast::ToastKind;

    fn connected(version: &str) -> ConnectionStatus {
        ConnectionStatus::Connected {
            protocol_version: 3,
            agent_version: version.into(),
        }
    }

    fn fixture(version: &str) -> (tokio::runtime::Runtime, AppCtx, State) {
        let (runtime, mut ctx) = testing::ctx();
        let guard = runtime.enter();
        ctx.connection = connected(version);
        let state = State::new(&ctx);
        drop(guard);
        (runtime, ctx, state)
    }

    fn ignoring() -> EventSettings {
        EventSettings {
            excluded_mode: ExcludedMode::Ignore,
            ..EventSettings::default()
        }
    }

    #[test]
    fn the_loaded_mode_is_shown() {
        let (rt, mut ctx, mut state) = fixture("1.3.0");
        let _guard = rt.enter();
        assert_eq!(state.shows(), ExcludedMode::Log);
        let _ = state.update(Message::Loaded(Ok(ignoring())), &mut ctx);
        assert_eq!(state.shows(), ExcludedMode::Ignore);
        assert!(!state.needs_approval);
    }

    #[test]
    fn a_choice_is_shown_at_once_and_a_refused_save_restores_the_previous_mode() {
        let (rt, mut ctx, mut state) = fixture("1.3.0");
        let _guard = rt.enter();
        let _ = state.update(Message::Loaded(Ok(EventSettings::default())), &mut ctx);
        let _ = state.update(Message::Choose(ExcludedMode::Ignore), &mut ctx);
        assert_eq!(state.shows(), ExcludedMode::Ignore);
        assert!(state.saving);
        let _ = state.update(
            Message::Saved(ExcludedMode::Log, Err(Failure::Denied)),
            &mut ctx,
        );
        assert_eq!(state.shows(), ExcludedMode::Log);
        assert!(!state.saving);
        assert_eq!(
            ctx.toasts.options().last().map(|t| t.kind),
            Some(ToastKind::Error)
        );
    }

    #[test]
    fn a_stored_reply_replaces_the_shown_mode() {
        let (rt, mut ctx, mut state) = fixture("1.3.0");
        let _guard = rt.enter();
        let _ = state.update(Message::Loaded(Ok(EventSettings::default())), &mut ctx);
        let _ = state.update(Message::Choose(ExcludedMode::Ignore), &mut ctx);
        let _ = state.update(Message::Saved(ExcludedMode::Log, Ok(ignoring())), &mut ctx);
        assert_eq!(state.shows(), ExcludedMode::Ignore);
        assert!(ctx.toasts.options().next().is_none());
    }

    #[test]
    fn an_older_service_disables_the_control_and_sends_nothing() {
        let (rt, mut ctx, mut state) = fixture("1.2.9");
        let _guard = rt.enter();
        assert_eq!(Availability::of(&ctx.connection), Availability::Unsupported);
        let _ = state.update(Message::Load, &mut ctx);
        assert_eq!(state.load, Load::Idle);
        state.load = Load::Ready;
        let _ = state.update(Message::Choose(ExcludedMode::Ignore), &mut ctx);
        assert_eq!(state.shows(), ExcludedMode::Log);
        assert!(!state.saving);
        assert!(matches!(
            state.note(Availability::Unsupported),
            Some(Note::Error(text)) if text == copy::feature_unsupported(FEATURE)
        ));
    }

    #[test]
    fn a_service_of_the_same_build_counts_as_supporting_the_setting() {
        assert_eq!(
            Availability::of(&connected(env!("CARGO_PKG_VERSION"))),
            Availability::Ready
        );
        assert_eq!(
            Availability::of(&connected("0.0.1-other")),
            Availability::Unsupported
        );
    }

    #[test]
    fn an_unreachable_service_disables_the_control_with_the_offline_note() {
        let (rt, mut ctx, mut state) = fixture("1.3.0");
        let _guard = rt.enter();
        state.load = Load::Ready;
        ctx.connection = ConnectionStatus::Disconnected {
            last_error: None,
            access_denied: false,
            retry_in_ms: 100,
        };
        assert_eq!(Availability::of(&ctx.connection), Availability::Offline);
        let _ = state.update(Message::Choose(ExcludedMode::Ignore), &mut ctx);
        assert!(!state.saving);
        assert!(matches!(
            state.note(Availability::Offline),
            Some(Note::Error(text)) if text == copy::NOT_CONNECTED
        ));
    }

    #[test]
    fn the_approval_note_shows_only_with_system_file_exclusions() {
        let (rt, mut ctx, mut state) = fixture("1.3.0");
        let _guard = rt.enter();
        let _ = state.update(Message::Loaded(Ok(EventSettings::default())), &mut ctx);
        assert!(state.note(Availability::Ready).is_none());
        state.needs_approval = true;
        assert!(matches!(
            state.note(Availability::Ready),
            Some(Note::Hint(_))
        ));
    }

    #[test]
    fn a_failed_load_shows_its_message_and_blocks_changes() {
        let (rt, mut ctx, mut state) = fixture("1.3.0");
        let _guard = rt.enter();
        let _ = state.update(Message::Loaded(Err(Failure::NotConnected)), &mut ctx);
        let _ = state.update(Message::Choose(ExcludedMode::Ignore), &mut ctx);
        assert_eq!(state.shows(), ExcludedMode::Log);
        assert!(matches!(
            state.note(Availability::Ready),
            Some(Note::Error(_))
        ));
    }
}
