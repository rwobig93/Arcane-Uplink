//! Service tab, status half: connection and collector health, plus the service log level.

use iced::widget::{column, row, text};
use iced::{Alignment, Element, Task};
use uplink_core::collector::{CollectorHealth, PrivilegeMode};
use uplink_proto::agent::{AgentStatus, LogLevel};

use super::client::{Failure, SettingsClient};
use super::form::{action, choices, field, hint, panel, Save};
use crate::kit::badge::{Badge, Tone};
use crate::kit::status_glyph::StatusGlyph;
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::shell::degraded::{DegradedReason, GuidanceBlocks, GuidanceMessage, Platform};
use crate::theme::ButtonKind;

#[derive(Debug, Clone)]
pub enum Message {
    Level(LogLevel),
    Apply,
    Applied(Result<(), Failure>),
    Command(GuidanceMessage),
}

#[derive(Debug)]
pub struct State {
    level: LogLevel,
    save: Save,
    guidance: GuidanceBlocks,
}

impl Default for State {
    fn default() -> Self {
        Self {
            level: LogLevel::Info,
            save: Save::Idle,
            guidance: GuidanceBlocks::for_platform(Platform::current()),
        }
    }
}

pub fn health_tone(health: &CollectorHealth) -> Tone {
    match health {
        CollectorHealth::Healthy => Tone::Success,
        CollectorHealth::Starting => Tone::Info,
        CollectorHealth::Degraded { .. } => Tone::Warning,
        CollectorHealth::Unavailable { .. } => Tone::Danger,
    }
}

pub fn health_label(health: &CollectorHealth) -> String {
    match health {
        CollectorHealth::Healthy => "Working".into(),
        CollectorHealth::Starting => "Starting".into(),
        CollectorHealth::Degraded { reason } => format!("Limited: {reason}"),
        CollectorHealth::Unavailable { reason } => format!("Not available: {reason}"),
    }
}

impl State {
    pub fn update(
        &mut self,
        message: Message,
        client: &SettingsClient,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        match message {
            Message::Level(level) => {
                self.level = level;
                self.save = Save::Idle;
            }
            Message::Apply => {
                if self.save.is_pending() {
                    return Task::none();
                }
                self.save = Save::Pending;
                return Task::perform(client.clone().set_log_level(self.level), Message::Applied);
            }
            Message::Applied(result) => self.save.finish(&result),
            Message::Command(message) => {
                return self.guidance.update(message, ctx).map(Message::Command);
            }
        }
        Task::none()
    }

    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        let p = ctx.palette;
        if ctx.degraded.degraded {
            let heading = |title| text(title).size(14).color(p.text);
            let body: Element<'a, Message> = match ctx.degraded.reason {
                Some(DegradedReason::Connecting) => column![
                    heading("Connecting to the Arcane Uplink service..."),
                    hint("Service status and some settings appear once connected.", p),
                ]
                .spacing(6)
                .into(),
                _ => column![
                    heading("Not connected to the service"),
                    self.guidance
                        .view(ctx.degraded.guidance_kind(), p.text_secondary, p)
                        .map(Message::Command),
                ]
                .spacing(6)
                .into(),
            };
            return panel("Service", body, p);
        }

        let mut body = column![].spacing(12);
        let summary = match ctx.agent {
            Some(status) => status_line(status),
            None => String::new(),
        };
        body = body.push(
            row![
                Badge::new("Connected").tone(Tone::Success).view(p),
                text(summary).size(13).color(p.text)
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        );
        if let Some(status) = ctx.agent {
            let mut collectors = column![].spacing(6);
            for collector in &status.collectors {
                let mut glyph = StatusGlyph::new(health_tone(&collector.health)).label(format!(
                    "{}: {}",
                    collector.name,
                    health_label(&collector.health)
                ));
                if collector.health == CollectorHealth::Starting {
                    glyph = glyph.pulse(ctx.clock);
                }
                collectors = collectors.push(glyph.view(p));
            }
            body = body.push(collectors);
        }

        let levels = choices(
            &[
                (LogLevel::Error, "Errors only"),
                (LogLevel::Warn, "Warnings"),
                (LogLevel::Info, "Normal"),
                (LogLevel::Debug, "Detailed"),
                (LogLevel::Trace, "Very detailed"),
            ],
            self.level,
            Message::Level,
            p,
        );
        body = body
            .push(field(
                "Logging detail",
                row![
                    levels,
                    action(
                        if self.save.is_pending() {
                            "Saving..."
                        } else {
                            "Save"
                        },
                        (!self.save.is_pending()).then_some(Message::Apply),
                        ButtonKind::Primary,
                        p,
                    ),
                ]
                .spacing(12)
                .align_y(Alignment::Center),
                p,
            ))
            .push(hint(
                "Use Detailed only when support asks; it writes more to the log.",
                p,
            ))
            .push(self.save.view("Saved", p));
        panel("Service", body, p)
    }
}

fn status_line(status: &AgentStatus) -> String {
    let access = match status.privilege_mode {
        PrivilegeMode::Privileged => "full access",
        PrivilegeMode::Degraded => "limited access",
    };
    format!(
        "Version {} - {access} - running for {} minutes",
        status.agent_version,
        status.uptime_secs / 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_maps_to_tone_and_label() {
        assert_eq!(health_tone(&CollectorHealth::Healthy), Tone::Success);
        assert_eq!(health_tone(&CollectorHealth::Starting), Tone::Info);
        let degraded = CollectorHealth::Degraded {
            reason: "slow".into(),
        };
        assert_eq!(health_tone(&degraded), Tone::Warning);
        assert_eq!(health_label(&degraded), "Limited: slow");
        let gone = CollectorHealth::Unavailable {
            reason: "no driver".into(),
        };
        assert_eq!(health_tone(&gone), Tone::Danger);
        assert_eq!(health_label(&gone), "Not available: no driver");
        assert_eq!(health_label(&CollectorHealth::Starting), "Starting");
    }

    #[test]
    fn choosing_a_level_clears_the_previous_result() {
        let mut state = State {
            save: Save::Done,
            ..State::default()
        };
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut ctx = crate::shell::ctx::AppCtx::detached(runtime.handle().clone());
        let _guard = runtime.enter();
        let client = SettingsClient::new(ctx.host.clone());
        let _ = state.update(Message::Level(LogLevel::Debug), &client, &mut ctx);
        assert_eq!(state.level, LogLevel::Debug);
        assert_eq!(state.save, Save::Idle);
    }

    #[test]
    fn a_denied_apply_shows_the_permission_text() {
        let mut state = State::default();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut ctx = crate::shell::ctx::AppCtx::detached(runtime.handle().clone());
        let _guard = runtime.enter();
        let client = SettingsClient::new(ctx.host.clone());
        let _ = state.update(Message::Applied(Err(Failure::Denied)), &client, &mut ctx);
        let Save::Failed(message) = &state.save else {
            panic!("expected a failure");
        };
        assert_eq!(message, crate::copy::permission_denied());
    }
}
