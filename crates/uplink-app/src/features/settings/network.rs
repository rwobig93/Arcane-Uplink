//! Network tab: the live view idle threshold (agent-backed) and the throughput display unit
//! (a UI preference).
//!
//! `SetSettings` replaces every network setting, so the agent's current settings are loaded
//! first and only the idle threshold changes.

use iced::widget::{column, row};
use iced::{Alignment, Element, Task};
use uplink_proto::network::{
    NetworkSettings, DEFAULT_LIVE_IDLE_PRUNE_SECS, MAX_LIVE_IDLE_PRUNE_SECS,
    MIN_LIVE_IDLE_PRUNE_SECS,
};

use super::client::{Failure, SettingsClient};
use super::form::{error_line, field, hint, panel, text_field, Save};
use super::validation::parse_number;
use crate::config::NetworkRateUnit;
use crate::features::network::lib::live_activity::validate_idle_prune_secs;
use crate::kit::form::{action_button, chip};
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::theme::ButtonKind;

const SAVE_FAILED: &str = "Could not save the idle connection setting";

#[derive(Debug, Clone)]
pub enum Message {
    Load,
    Loaded(Result<NetworkSettings, Failure>),
    IdleInput(String),
    ApplyIdle,
    IdleSaved(Result<NetworkSettings, Failure>),
    Unit(NetworkRateUnit),
}

#[derive(Debug, Default)]
pub struct State {
    settings: Option<NetworkSettings>,
    unavailable: bool,
    loading: bool,
    /// `None` follows the agent's value until the user edits it.
    input: Option<String>,
    save: Save,
}

impl State {
    /// A value is being saved or is typed and not saved.
    pub fn blocks_restart(&self) -> bool {
        self.save.is_pending() || self.input.is_some()
    }

    pub fn load(&mut self, client: &SettingsClient) -> Task<Message> {
        self.loading = true;
        Task::perform(client.clone().network_settings(), Message::Loaded)
    }

    pub fn update(
        &mut self,
        message: Message,
        ctx: &mut AppCtx,
        client: &SettingsClient,
    ) -> Task<Message> {
        match message {
            Message::Load => return self.load(client),
            Message::Loaded(result) => {
                self.loading = false;
                match result {
                    Ok(settings) => {
                        self.settings = Some(settings);
                        self.unavailable = false;
                    }
                    Err(failure) => self.unavailable = failure.is_unavailable(),
                }
            }
            Message::IdleInput(text) => {
                self.input = Some(text);
                self.save = Save::Idle;
            }
            Message::ApplyIdle => {
                let Some(mut settings) = self.settings.clone() else {
                    return Task::none();
                };
                let value = parse_number(&self.idle_text());
                if validate_idle_prune_secs(value).is_err() || self.save.is_pending() {
                    return Task::none();
                }
                settings.live_idle_prune_secs = value as u32;
                self.save = Save::Pending;
                return Task::perform(
                    client.clone().save_network_settings(settings),
                    Message::IdleSaved,
                );
            }
            Message::IdleSaved(result) => {
                self.save.finish(SAVE_FAILED, &result, ctx);
                if let Ok(saved) = result {
                    self.settings = Some(saved);
                    self.input = None;
                }
            }
            Message::Unit(unit) => ctx.update_config(|c| c.network_rate_unit = unit),
        }
        Task::none()
    }

    fn idle_text(&self) -> String {
        self.input.clone().unwrap_or_else(|| {
            self.settings
                .as_ref()
                .map_or(DEFAULT_LIVE_IDLE_PRUNE_SECS, |s| s.live_idle_prune_secs)
                .to_string()
        })
    }

    pub fn view_idle<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        let p = ctx.palette;
        let mut body = column![hint(
            format!(
                "Connections that stop sending data stay on the Live tab and show how long they have \
                 been idle. After this time they are hidden. Allowed: {MIN_LIVE_IDLE_PRUNE_SECS} to \
                 {MAX_LIVE_IDLE_PRUNE_SECS}."
            ),
            p,
        )]
        .spacing(10);
        if self.unavailable || (self.settings.is_none() && !self.loading) {
            body = body.push(hint(crate::copy::NOT_CONNECTED, p));
            return panel("Network live view", body, p);
        }
        let text = self.idle_text();
        let check = validate_idle_prune_secs(parse_number(&text));
        let label = "Hide idle connections after (seconds)";
        let controls = row![
            text_field("15", &text, Some(Message::IdleInput), 120, p),
            action_button(
                p,
                if self.save.is_pending() {
                    "Saving..."
                } else {
                    "Save"
                },
                ButtonKind::Primary,
                (check.is_ok() && self.settings.is_some() && !self.save.is_pending())
                    .then_some(Message::ApplyIdle),
            ),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        body = body.push(field(label, controls, p));
        if let Err(error) = check {
            body = body.push(error_line(error, p));
        }
        body = body.push(self.save.view("Saved", p));
        panel("Network live view", body, p)
    }

    pub fn view_unit<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        let p = ctx.palette;
        let current = ctx.config.network_rate_unit;
        let unit = row![
            chip(
                p,
                "Bits per second (Kbps, Mbps, Gbps)",
                current == NetworkRateUnit::Bits,
                Message::Unit(NetworkRateUnit::Bits),
            ),
            chip(
                p,
                "Bytes per second (KiB/s, MiB/s, GiB/s)",
                current == NetworkRateUnit::Bytes,
                Message::Unit(NetworkRateUnit::Bytes),
            ),
        ]
        .spacing(8);
        panel(
            "Network speed units",
            column![
                field("Show network speeds in", unit, p),
                hint(
                    "Used for network speeds throughout the app. Byte units are binary (1 MiB/s is \
                     1,048,576 bytes per second). Data totals and disk speeds are not affected.",
                    p,
                ),
            ]
            .spacing(8),
            p,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::settings::testing::ctx;

    #[test]
    fn idle_text_follows_the_agent_until_edited() {
        let mut state = State::default();
        assert_eq!(state.idle_text(), DEFAULT_LIVE_IDLE_PRUNE_SECS.to_string());
        state.settings = Some(NetworkSettings {
            live_idle_prune_secs: 60,
            ..NetworkSettings::default()
        });
        assert_eq!(state.idle_text(), "60");
        state.input = Some("90".into());
        assert_eq!(state.idle_text(), "90");
    }

    #[test]
    fn rate_unit_writes_its_field() {
        let (rt, mut ctx) = ctx();
        let _guard = rt.enter();
        let client = SettingsClient::new(ctx.host.clone());
        let mut state = State::default();
        let _ = state.update(Message::Unit(NetworkRateUnit::Bytes), &mut ctx, &client);
        assert_eq!(ctx.ui.network_rate_unit, NetworkRateUnit::Bytes);
        let _ = state.update(Message::Unit(NetworkRateUnit::Bits), &mut ctx, &client);
        assert_eq!(ctx.ui.network_rate_unit, NetworkRateUnit::Bits);
    }

    #[test]
    fn invalid_idle_values_are_not_sent() {
        let (rt, mut ctx) = ctx();
        let _guard = rt.enter();
        let client = SettingsClient::new(ctx.host.clone());
        let mut state = State {
            settings: Some(NetworkSettings::default()),
            ..State::default()
        };
        for bad in ["4", "301", "1.5", "abc", ""] {
            let _ = state.update(Message::IdleInput(bad.into()), &mut ctx, &client);
            let _ = state.update(Message::ApplyIdle, &mut ctx, &client);
            assert_eq!(state.save, Save::Idle, "{bad}");
        }
    }

    #[test]
    fn a_valid_idle_value_starts_a_save_and_a_saved_reply_adopts_it() {
        let (rt, mut ctx) = ctx();
        let _guard = rt.enter();
        let client = SettingsClient::new(ctx.host.clone());
        let mut state = State {
            settings: Some(NetworkSettings::default()),
            ..State::default()
        };
        let _ = state.update(Message::IdleInput("45".into()), &mut ctx, &client);
        let _ = state.update(Message::ApplyIdle, &mut ctx, &client);
        assert_eq!(state.save, Save::Pending);
        let saved = NetworkSettings {
            live_idle_prune_secs: 45,
            ..NetworkSettings::default()
        };
        let _ = state.update(Message::IdleSaved(Ok(saved)), &mut ctx, &client);
        assert_eq!(state.save, Save::Done);
        assert_eq!(state.input, None);
        assert_eq!(state.idle_text(), "45");
    }

    #[test]
    fn a_rejected_save_keeps_the_input_and_toasts_the_message() {
        let (rt, mut ctx) = ctx();
        let _guard = rt.enter();
        let client = SettingsClient::new(ctx.host.clone());
        let mut state = State {
            settings: Some(NetworkSettings::default()),
            input: Some("45".into()),
            save: Save::Pending,
            ..State::default()
        };
        let _ = state.update(
            Message::IdleSaved(Err(Failure::rejected("BadRequest", "refused"))),
            &mut ctx,
            &client,
        );
        assert_eq!(state.save, Save::Idle);
        assert_eq!(state.input.as_deref(), Some("45"));
        let toasts: Vec<_> = ctx.toasts.options().collect();
        assert_eq!(toasts.len(), 1);
        assert_eq!(toasts[0].title.as_deref(), Some(SAVE_FAILED));
        assert_eq!(toasts[0].message, "refused");
        assert!(toasts[0].action.is_none());
    }

    #[test]
    fn a_denied_save_offers_elevation_when_the_process_can_request_it() {
        let (rt, mut ctx) = ctx();
        ctx.can_request_elevation = true;
        let _guard = rt.enter();
        let client = SettingsClient::new(ctx.host.clone());
        let mut state = State {
            save: Save::Pending,
            ..State::default()
        };
        let _ = state.update(Message::IdleSaved(Err(Failure::Denied)), &mut ctx, &client);
        assert_eq!(state.save, Save::Idle);
        let toasts: Vec<_> = ctx.toasts.options().collect();
        assert_eq!(toasts.len(), 1);
        assert!(toasts[0].action.is_some());
    }
}
