//! Service tab, local API half.
//!
//! The token is write-only: a freshly minted token is shown once, held only in this state and
//! dropped on dismiss. The agent has no command that returns a stored token and the view
//! reports only whether one is set, so nothing here can render a token that came from the
//! agent's view. The example request always carries a placeholder.

use iced::widget::{column, row, text};
use iced::{Alignment, Element, Task};
use uplink_proto::agent::{LocalApiConfig, LocalApiToken, LocalApiView, DEFAULT_LOCAL_API_PORT};

use super::client::{Failure, SettingsClient};
use super::form::{action, error_line, field, hint, panel, switch, text_field, Save};
use super::validation::{
    parse_number, validate_local_api_port, MAX_LOCAL_API_PORT, MIN_LOCAL_API_PORT,
};
use crate::kit::badge::{Badge, Tone};
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::theme::ButtonKind;

const SAVE_FAILED: &str = "Could not save the local API settings";
const ROTATE_FAILED: &str = "Could not create the access token";

#[derive(Debug, Clone)]
pub enum Message {
    Load,
    Loaded(Result<LocalApiView, Failure>),
    Enabled(bool),
    Port(String),
    Apply,
    Applied(Result<LocalApiView, Failure>),
    Rotate,
    Rotated(Result<LocalApiToken, Failure>),
    Copy(String),
    DismissToken,
}

#[derive(Debug, Default)]
pub struct State {
    view: Option<LocalApiView>,
    unavailable: bool,
    loading: bool,
    /// `None` follows the agent's value until the user edits it.
    enabled: Option<bool>,
    port: Option<String>,
    minted: Option<LocalApiToken>,
    copied: bool,
    save: Save,
    rotate: Save,
}

/// A copy-pasteable example call with a placeholder in place of the token.
pub fn example_request(port: u16) -> String {
    format!(
        "curl -H \"Authorization: Bearer <your token>\" http://127.0.0.1:{port}/v1/reachability"
    )
}

impl State {
    /// A save, unsaved values, or a new token that is only shown once.
    pub fn blocks_restart(&self) -> bool {
        self.save.is_pending()
            || self.rotate.is_pending()
            || self.enabled.is_some()
            || self.port.is_some()
            || self.minted.is_some()
    }

    pub fn load(&mut self, client: &SettingsClient) -> Task<Message> {
        self.loading = true;
        Task::perform(client.clone().local_api(), Message::Loaded)
    }

    fn adopt(&mut self, view: LocalApiView) {
        self.view = Some(view);
        self.unavailable = false;
    }

    fn enabled_value(&self) -> bool {
        self.enabled
            .or(self.view.as_ref().map(|v| v.config.enabled))
            .unwrap_or(false)
    }

    fn saved_port(&self) -> u16 {
        self.view
            .as_ref()
            .map_or(DEFAULT_LOCAL_API_PORT, |v| v.config.port)
    }

    fn port_text(&self) -> String {
        self.port
            .clone()
            .unwrap_or_else(|| self.saved_port().to_string())
    }

    pub fn update(
        &mut self,
        message: Message,
        client: &SettingsClient,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        match message {
            Message::Load => return self.load(client),
            Message::Loaded(result) => {
                self.loading = false;
                match result {
                    Ok(view) => self.adopt(view),
                    Err(failure) => self.unavailable = failure.is_unavailable(),
                }
            }
            Message::Enabled(enabled) => {
                self.enabled = Some(enabled);
                self.save = Save::Idle;
            }
            Message::Port(text) => {
                self.port = Some(text);
                self.save = Save::Idle;
            }
            Message::Apply => {
                let Ok(port) = validate_local_api_port(parse_number(&self.port_text())) else {
                    return Task::none();
                };
                if self.save.is_pending() {
                    return Task::none();
                }
                self.save = Save::Pending;
                let config = LocalApiConfig {
                    enabled: self.enabled_value(),
                    port,
                };
                return Task::perform(client.clone().set_local_api(config), Message::Applied);
            }
            Message::Applied(result) => {
                self.save.finish(SAVE_FAILED, &result, ctx);
                if let Ok(view) = result {
                    // The agent's own state is the source of truth from here on.
                    self.enabled = None;
                    self.port = None;
                    self.adopt(view);
                }
            }
            Message::Rotate => {
                if self.rotate.is_pending() {
                    return Task::none();
                }
                self.rotate = Save::Pending;
                return Task::perform(client.clone().rotate_local_api_token(), Message::Rotated);
            }
            Message::Rotated(result) => {
                self.rotate = Save::Idle;
                if let Err(failure) = &result {
                    ctx.toast_failure(ROTATE_FAILED, failure);
                }
                if let Ok(token) = result {
                    self.minted = Some(token);
                    self.copied = false;
                    if let Some(view) = &mut self.view {
                        view.token_set = true;
                    }
                    return self.load(client);
                }
            }
            Message::Copy(value) => {
                self.copied = true;
                return iced::clipboard::write(value);
            }
            Message::DismissToken => self.minted = None,
        }
        Task::none()
    }

    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        let p = ctx.palette;
        let mut body = column![hint(
            "A read-only web address that scripts and dashboards on this computer can use to \
             read your monitoring data. It is off by default and only reachable from this \
             computer.",
            p,
        )]
        .spacing(12);
        if self.unavailable || (self.view.is_none() && !self.loading) {
            body = body.push(hint(
                "Connect to the Arcane Uplink service to view or change the local API settings.",
                p,
            ));
            return panel("Local API", body, p);
        }

        let view = self.view.as_ref();
        let listening = view.is_some_and(|v| v.listening);
        let token_set = view.is_some_and(|v| v.token_set);
        body = body.push(
            row![
                Badge::new(if listening { "Running" } else { "Stopped" })
                    .tone(if listening {
                        Tone::Success
                    } else {
                        Tone::Neutral
                    })
                    .view(p),
                Badge::new(if token_set {
                    "Access token created"
                } else {
                    "No access token"
                })
                .tone(if token_set {
                    Tone::Success
                } else {
                    Tone::Warning
                })
                .view(p),
            ]
            .spacing(8),
        );
        if let Some(problem) = view.and_then(|v| v.problem.as_ref()) {
            body = body.push(error_line(problem.as_str(), p));
        }
        body = body.push(switch(
            "Turn on the local API",
            self.enabled_value(),
            Some(Message::Enabled),
            p,
        ));

        let port_text = self.port_text();
        let port_check = validate_local_api_port(parse_number(&port_text));
        body = body.push(field(
            format!(
                "Port ({MIN_LOCAL_API_PORT}-{MAX_LOCAL_API_PORT}, default {DEFAULT_LOCAL_API_PORT})"
            ),
            row![
                text_field("9713", &port_text, Some(Message::Port), 120, p),
                action(
                    if self.save.is_pending() {
                        "Saving..."
                    } else {
                        "Save"
                    },
                    (port_check.is_ok() && !self.save.is_pending()).then_some(Message::Apply),
                    ButtonKind::Primary,
                    p,
                ),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            p,
        ));
        if let Err(error) = &port_check {
            body = body.push(error_line(error.clone(), p));
        }
        body = body.push(self.save.view("Saved", p));

        body = body.push(self.token_block(token_set, p));

        let example = example_request(self.saved_port());
        body = body.push(field(
            "Example command",
            row![
                text(example.clone()).size(12).color(p.text_secondary),
                action("Copy", Some(Message::Copy(example)), ButtonKind::Ghost, p),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
            p,
        ));
        panel("Local API", body, p)
    }

    fn token_block<'a>(
        &'a self,
        token_set: bool,
        p: crate::theme::Palette,
    ) -> Element<'a, Message> {
        let mut block = column![].spacing(6);
        if let Some(token) = &self.minted {
            block = block
                .push(hint(
                    "Copy this access token now. It is shown only once. Creating a new token \
                     stops the old one working straight away.",
                    p,
                ))
                .push(
                    row![
                        text_field("", &token.0, None, 360, p),
                        action(
                            if self.copied { "Copied" } else { "Copy" },
                            Some(Message::Copy(token.0.clone())),
                            ButtonKind::Ghost,
                            p,
                        ),
                        action("Done", Some(Message::DismissToken), ButtonKind::Primary, p),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                );
        } else {
            let note = if token_set {
                "An access token exists but cannot be shown again. Create a new one to replace it."
            } else {
                "No access token yet. Create one before turning the API on."
            };
            let label = match (self.rotate.is_pending(), token_set) {
                (true, _) => "Creating...",
                (false, true) => "Create new access token",
                (false, false) => "Create access token",
            };
            block = block.push(
                row![
                    text(note).size(12).color(p.text_secondary),
                    action(
                        label,
                        (!self.rotate.is_pending()).then_some(Message::Rotate),
                        ButtonKind::Ghost,
                        p,
                    ),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            );
        }
        field("Access token", block, p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (tokio::runtime::Runtime, SettingsClient, AppCtx) {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let ctx = AppCtx::detached(runtime.handle().clone());
        let client = SettingsClient::new(ctx.host.clone());
        (runtime, client, ctx)
    }

    fn view(enabled: bool, port: u16) -> LocalApiView {
        LocalApiView {
            config: LocalApiConfig { enabled, port },
            ..LocalApiView::default()
        }
    }

    #[test]
    fn fields_follow_the_agent_until_edited() {
        let mut state = State::default();
        assert!(!state.enabled_value());
        assert_eq!(state.port_text(), DEFAULT_LOCAL_API_PORT.to_string());
        state.adopt(view(true, 9999));
        assert!(state.enabled_value());
        assert_eq!(state.port_text(), "9999");
        state.enabled = Some(false);
        assert!(!state.enabled_value());
    }

    #[test]
    fn an_invalid_port_is_not_sent() {
        let (rt, client, mut ctx) = fixture();
        let _guard = rt.enter();
        let mut state = State::default();
        for bad in ["80", "0", "70000", "abc", "9713.5"] {
            let _ = state.update(Message::Port(bad.into()), &client, &mut ctx);
            let _ = state.update(Message::Apply, &client, &mut ctx);
            assert_eq!(state.save, Save::Idle, "{bad}");
        }
    }

    #[test]
    fn a_valid_port_starts_a_save_and_the_reply_resets_the_edits() {
        let (rt, client, mut ctx) = fixture();
        let _guard = rt.enter();
        let mut state = State::default();
        let _ = state.update(Message::Enabled(true), &client, &mut ctx);
        let _ = state.update(Message::Port("9800".into()), &client, &mut ctx);
        let _ = state.update(Message::Apply, &client, &mut ctx);
        assert_eq!(state.save, Save::Pending);
        let _ = state.update(Message::Applied(Ok(view(true, 9800))), &client, &mut ctx);
        assert_eq!(state.save, Save::Done);
        assert_eq!((state.enabled, state.port.clone()), (None, None));
        assert_eq!(state.saved_port(), 9800);
    }

    #[test]
    fn a_rejected_save_toasts_the_agent_message_and_keeps_the_edits() {
        let (rt, client, mut ctx) = fixture();
        let _guard = rt.enter();
        let mut state = State::default();
        let _ = state.update(Message::Port("9800".into()), &client, &mut ctx);
        let _ = state.update(
            Message::Applied(Err(Failure::rejected("BadRequest", "port in use"))),
            &client,
            &mut ctx,
        );
        assert_eq!(state.save, Save::Idle);
        assert_eq!(state.port.as_deref(), Some("9800"));
        let toasts: Vec<_> = ctx.toasts.options().collect();
        assert_eq!(toasts.len(), 1);
        assert_eq!(toasts[0].title.as_deref(), Some(SAVE_FAILED));
        assert_eq!(toasts[0].message, "port in use");
        assert!(toasts[0].action.is_none());
    }

    #[test]
    fn a_denied_save_offers_elevation_when_the_process_can_request_it() {
        for can in [false, true] {
            let (rt, client, mut ctx) = fixture();
            ctx.can_request_elevation = can;
            let _guard = rt.enter();
            let mut state = State::default();
            let _ = state.update(Message::Applied(Err(Failure::Denied)), &client, &mut ctx);
            assert_eq!(state.save, Save::Idle);
            let toasts: Vec<_> = ctx.toasts.options().collect();
            assert_eq!(toasts.len(), 1);
            assert_eq!(toasts[0].action.is_some(), can);
        }
    }

    #[test]
    fn a_failed_token_rotation_toasts_and_goes_idle() {
        let (rt, client, mut ctx) = fixture();
        let _guard = rt.enter();
        let mut state = State::default();
        let _ = state.update(Message::Rotate, &client, &mut ctx);
        assert_eq!(state.rotate, Save::Pending);
        let _ = state.update(Message::Rotated(Err(Failure::Denied)), &client, &mut ctx);
        assert_eq!(state.rotate, Save::Idle);
        let toasts: Vec<_> = ctx.toasts.options().collect();
        assert_eq!(toasts.len(), 1);
        assert_eq!(toasts[0].title.as_deref(), Some(ROTATE_FAILED));
    }

    #[test]
    fn a_minted_token_is_held_once_and_dropped_on_dismiss() {
        let (rt, client, mut ctx) = fixture();
        let _guard = rt.enter();
        let mut state = State::default();
        let _ = state.update(
            Message::Rotated(Ok(LocalApiToken("secret-value".into()))),
            &client,
            &mut ctx,
        );
        assert!(state.minted.is_some());
        assert!(!format!("{state:?}").contains("secret-value"));
        let _ = state.update(Message::DismissToken, &client, &mut ctx);
        assert!(state.minted.is_none());
    }

    #[test]
    fn the_example_request_never_embeds_a_token() {
        let example = example_request(9713);
        assert!(example.contains("<your token>"));
        assert!(example.contains("127.0.0.1:9713"));
    }
}
