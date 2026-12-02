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
use super::form::{action, choices, error_line, field, hint, panel, text_field, Save};
use super::validation::parse_number;
use crate::config::NetworkRateUnit;
use crate::features::network::lib::live_activity::validate_idle_prune_secs;
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::theme::ButtonKind;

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
                self.save.finish(&result);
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
            "Open connections that stop moving data stay listed on the Network page with how long \
             they have been idle. Once idle for longer than this, they are removed from the live view.",
            p,
        )]
        .spacing(10);
        if self.unavailable || (self.settings.is_none() && !self.loading) {
            body = body.push(hint("Connect to the agent to change this setting.", p));
            return panel("Network live view", body, p);
        }
        let text = self.idle_text();
        let check = validate_idle_prune_secs(parse_number(&text));
        let label = format!(
            "Remove idle connections after (seconds, {MIN_LIVE_IDLE_PRUNE_SECS} to {MAX_LIVE_IDLE_PRUNE_SECS})"
        );
        let controls = row![
            text_field("15", &text, Some(Message::IdleInput), 120, p),
            action(
                if self.save.is_pending() {
                    "Applying..."
                } else {
                    "Apply"
                },
                (check.is_ok() && self.settings.is_some() && !self.save.is_pending())
                    .then_some(Message::ApplyIdle),
                ButtonKind::Primary,
                p,
            ),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        body = body.push(field(label, controls, p));
        if let Err(error) = check {
            body = body.push(error_line(error, p));
        }
        body = body.push(self.save.view("Applied", p));
        panel("Network live view", body, p)
    }

    pub fn view_unit<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        let p = ctx.palette;
        let unit = choices(
            &[
                (
                    NetworkRateUnit::Bits,
                    "Bits per second (Kbps / Mbps / Gbps)",
                ),
                (
                    NetworkRateUnit::Bytes,
                    "Bytes per second (KiB/s / MiB/s / GiB/s)",
                ),
            ],
            ctx.config.network_rate_unit,
            Message::Unit,
            p,
        );
        panel(
            "Network rate unit",
            column![
                field("Throughput display", unit, p),
                hint(
                    "Applies to network throughput only (Network In/Out, the live view, endpoints, \
                     host view and history charts) - byte totals and disk readings are unaffected.",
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
    fn a_rejected_save_keeps_the_input_and_shows_the_message() {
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
        assert_eq!(state.save, Save::Failed("refused".into()));
        assert_eq!(state.input.as_deref(), Some("45"));
    }
}
