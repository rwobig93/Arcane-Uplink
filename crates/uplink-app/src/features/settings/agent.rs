//! Service tab, status half: connection and collector health, plus the service log level.

use std::time::Duration;

use iced::widget::{column, row, text};
use iced::{Alignment, Element, Task};
use uplink_core::collector::{CollectorHealth, PrivilegeMode};
use uplink_proto::agent::{AgentStatus, LogLevel};
use uplink_proto::client::ConnectionStatus;

use super::client::{Failure, SettingsClient};
use super::form::{action, choices, error_line, field, hint, panel, Save};
use crate::copy;
use crate::kit::badge::{Badge, Tone};
use crate::kit::status_glyph::StatusGlyph;
use crate::kit::toast::ToastOptions;
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::shell::degraded::{
    DegradedReason, GuidanceBlocks, GuidanceKind, GuidanceMessage, Platform,
};
use crate::theme::ButtonKind;

const SAVE_FAILED: &str = "Could not save the logging detail";

/// How long a restart may take before the user is told it failed.
pub const RESTART_TIMEOUT_SECS: u32 = 30;
/// Seconds after which an answering service counts as restarted even if the outage was missed.
const RESTART_SETTLE_SECS: u32 = 3;
/// First service version that understands the restart command.
const RESTART_MIN_VERSION: (u32, u32, u32) = (0, 1, 0);

/// Where a restart of the service stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RestartPhase {
    #[default]
    Idle,
    Confirming,
    Sending,
    Restarting {
        elapsed: u32,
        seen_down: bool,
    },
    /// The service did not answer again within the timeout.
    Failed,
    /// The service cannot restart itself; the user restarts it from the system.
    Unsupported,
}

/// What a restart step means for the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartOutcome {
    Pending,
    Succeeded,
    TimedOut,
}

impl RestartPhase {
    /// Whether the connected service is new enough to restart itself.
    pub fn version_supported(agent_version: &str) -> bool {
        let mut parts = agent_version
            .split(['-', '+'])
            .next()
            .unwrap_or_default()
            .split('.')
            .map(|part| part.parse::<u32>().unwrap_or(0));
        let version = (
            parts.next().unwrap_or(0),
            parts.next().unwrap_or(0),
            parts.next().unwrap_or(0),
        );
        version >= RESTART_MIN_VERSION
    }

    /// Whether the restart button can be pressed.
    pub fn can_request(self, connected: bool) -> bool {
        connected && matches!(self, Self::Idle | Self::Failed)
    }

    pub fn is_restarting(self) -> bool {
        matches!(self, Self::Sending | Self::Restarting { .. })
    }

    pub fn request(&mut self, connected: bool) {
        if self.can_request(connected) {
            *self = Self::Confirming;
        }
    }

    pub fn cancel(&mut self) {
        if *self == Self::Confirming {
            *self = Self::Idle;
        }
    }

    /// Moves from confirming to sending; false when there was nothing to confirm.
    pub fn confirm(&mut self) -> bool {
        if *self == Self::Confirming {
            *self = Self::Sending;
            true
        } else {
            false
        }
    }

    /// Records the service's reply to the restart command.
    pub fn sent(&mut self, result: &Result<(), Failure>) {
        if *self != Self::Sending {
            return;
        }
        *self = match result {
            Ok(()) => Self::Restarting {
                elapsed: 0,
                seen_down: false,
            },
            Err(Failure::Unsupported { .. } | Failure::Failed(_) | Failure::UnexpectedReply) => {
                Self::Unsupported
            }
            Err(_) => Self::Idle,
        };
    }

    /// One second passed while waiting for the service.
    pub fn tick(&mut self) -> RestartOutcome {
        let Self::Restarting { elapsed, seen_down } = *self else {
            return RestartOutcome::Pending;
        };
        let elapsed = elapsed + 1;
        if elapsed >= RESTART_TIMEOUT_SECS {
            *self = Self::Failed;
            return RestartOutcome::TimedOut;
        }
        *self = Self::Restarting { elapsed, seen_down };
        RestartOutcome::Pending
    }

    /// A probe of the service finished; `answered` is whether it replied.
    pub fn probed(&mut self, answered: bool) -> RestartOutcome {
        let Self::Restarting { elapsed, seen_down } = *self else {
            return RestartOutcome::Pending;
        };
        if answered && (seen_down || elapsed >= RESTART_SETTLE_SECS) {
            *self = Self::Idle;
            return RestartOutcome::Succeeded;
        }
        *self = Self::Restarting {
            elapsed,
            seen_down: seen_down || !answered,
        };
        RestartOutcome::Pending
    }
}

#[derive(Debug, Clone)]
pub enum Message {
    Level(LogLevel),
    Apply,
    Applied(Result<(), Failure>),
    Command(GuidanceMessage),
    RestartAsk,
    RestartCancel,
    RestartConfirm,
    RestartSent(Result<(), Failure>),
    RestartTick,
    RestartProbed(bool),
}

#[derive(Debug)]
pub struct State {
    level: LogLevel,
    save: Save,
    guidance: GuidanceBlocks,
    restart: RestartPhase,
}

impl Default for State {
    fn default() -> Self {
        Self {
            level: LogLevel::Info,
            save: Save::Idle,
            guidance: GuidanceBlocks::for_platform(Platform::current()),
            restart: RestartPhase::Idle,
        }
    }
}

fn next_tick() -> Task<Message> {
    Task::perform(tokio::time::sleep(Duration::from_secs(1)), |()| {
        Message::RestartTick
    })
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
            Message::Applied(result) => self.save.finish(SAVE_FAILED, &result, ctx),
            Message::Command(message) => {
                return self.guidance.update(message, ctx).map(Message::Command);
            }
            Message::RestartAsk => {
                let connected = matches!(ctx.connection, ConnectionStatus::Connected { .. });
                let supported = ctx
                    .agent
                    .as_ref()
                    .is_none_or(|status| RestartPhase::version_supported(&status.agent_version));
                if !supported {
                    self.restart = RestartPhase::Unsupported;
                } else {
                    self.restart.request(connected);
                }
            }
            Message::RestartCancel => self.restart.cancel(),
            Message::RestartConfirm => {
                if self.restart.confirm() {
                    return Task::perform(client.clone().restart_agent(), Message::RestartSent);
                }
            }
            Message::RestartSent(result) => {
                self.restart.sent(&result);
                match (&self.restart, &result) {
                    (RestartPhase::Restarting { .. }, _) => return next_tick(),
                    (RestartPhase::Idle, Err(failure)) => {
                        ctx.toast_failure(copy::RESTART_SERVICE, failure);
                    }
                    _ => {}
                }
            }
            Message::RestartTick => {
                if !matches!(self.restart, RestartPhase::Restarting { .. }) {
                    return Task::none();
                }
                match self.restart.tick() {
                    RestartOutcome::TimedOut => {
                        ctx.toast(ToastOptions::error(copy::RESTART_TIMED_OUT));
                    }
                    _ => {
                        return Task::batch([
                            Task::perform(client.clone().probe_agent(), |result| {
                                Message::RestartProbed(result.is_ok())
                            }),
                            next_tick(),
                        ]);
                    }
                }
            }
            Message::RestartProbed(answered) => {
                if self.restart.probed(answered) == RestartOutcome::Succeeded {
                    ctx.toast(ToastOptions::success(copy::RESTART_DONE));
                }
            }
        }
        Task::none()
    }

    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        let p = ctx.palette;
        if ctx.degraded.degraded {
            let heading = |title| text(title).size(14).color(p.text);
            let body: Element<'a, Message> = match ctx.degraded.reason {
                _ if self.restart.is_restarting() => column![
                    heading(copy::RESTARTING),
                    hint("Monitoring resumes when the service is back.", p),
                ]
                .spacing(6)
                .into(),
                _ if self.restart == RestartPhase::Failed => column![
                    error_line(copy::RESTART_TIMED_OUT, p),
                    self.guidance
                        .view(GuidanceKind::NotRunning, p.text_secondary, p)
                        .map(Message::Command),
                ]
                .spacing(6)
                .into(),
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

        body = body.push(self.restart_view(p));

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

impl State {
    /// The restart button with its hint, or the confirmation or fallback that replaces it.
    fn restart_view<'a>(&'a self, p: crate::theme::Palette) -> Element<'a, Message> {
        match self.restart {
            RestartPhase::Confirming => column![
                text(copy::RESTART_CONFIRM_TITLE).size(13).color(p.text),
                hint(copy::RESTART_CONFIRM_BODY, p),
                row![
                    action(
                        copy::RESTART_SERVICE,
                        Some(Message::RestartConfirm),
                        ButtonKind::Primary,
                        p
                    ),
                    action("Cancel", Some(Message::RestartCancel), ButtonKind::Ghost, p),
                ]
                .spacing(8),
            ]
            .spacing(6)
            .into(),
            RestartPhase::Unsupported => column![
                hint(copy::RESTART_UNSUPPORTED, p),
                self.guidance
                    .view(GuidanceKind::NotRunning, p.text_secondary, p)
                    .map(Message::Command),
            ]
            .spacing(6)
            .into(),
            phase => {
                let label = if phase.is_restarting() {
                    copy::RESTARTING
                } else {
                    copy::RESTART_SERVICE
                };
                row![
                    action(
                        label,
                        phase.can_request(true).then_some(Message::RestartAsk),
                        ButtonKind::Ghost,
                        p
                    ),
                    hint(copy::RESTART_HINT, p),
                ]
                .spacing(12)
                .align_y(Alignment::Center)
                .into()
            }
        }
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

    fn restarting() -> RestartPhase {
        let mut phase = RestartPhase::Idle;
        phase.request(true);
        assert_eq!(phase, RestartPhase::Confirming);
        assert!(phase.confirm());
        assert_eq!(phase, RestartPhase::Sending);
        phase.sent(&Ok(()));
        phase
    }

    #[test]
    fn restart_goes_from_idle_through_confirming_to_success_on_reconnect() {
        let mut phase = restarting();
        assert!(phase.is_restarting());
        assert_eq!(phase.probed(false), RestartOutcome::Pending);
        assert_eq!(phase.tick(), RestartOutcome::Pending);
        assert_eq!(phase.probed(true), RestartOutcome::Succeeded);
        assert_eq!(phase, RestartPhase::Idle);
    }

    #[test]
    fn an_early_answer_is_not_a_reconnect() {
        let mut phase = restarting();
        assert_eq!(phase.probed(true), RestartOutcome::Pending);
        for _ in 0..RESTART_SETTLE_SECS {
            phase.tick();
        }
        assert_eq!(phase.probed(true), RestartOutcome::Succeeded);
    }

    #[test]
    fn restart_fails_after_the_timeout() {
        let mut phase = restarting();
        for _ in 0..RESTART_TIMEOUT_SECS - 1 {
            assert_eq!(phase.tick(), RestartOutcome::Pending);
        }
        assert_eq!(phase.tick(), RestartOutcome::TimedOut);
        assert_eq!(phase, RestartPhase::Failed);
        assert!(phase.can_request(true));
    }

    #[test]
    fn the_button_is_disabled_while_disconnected_or_busy() {
        assert!(RestartPhase::Idle.can_request(true));
        assert!(!RestartPhase::Idle.can_request(false));
        assert!(!restarting().can_request(true));
        let mut phase = RestartPhase::Idle;
        phase.request(false);
        assert_eq!(phase, RestartPhase::Idle);
    }

    #[test]
    fn cancelling_returns_to_idle() {
        let mut phase = RestartPhase::Confirming;
        phase.cancel();
        assert_eq!(phase, RestartPhase::Idle);
        assert!(!phase.confirm());
    }

    #[test]
    fn an_old_service_gets_the_guidance_fallback() {
        let mut phase = RestartPhase::Sending;
        phase.sent(&Err(Failure::Failed("unknown variant".into())));
        assert_eq!(phase, RestartPhase::Unsupported);
        assert!(RestartPhase::version_supported("0.1.0"));
        assert!(RestartPhase::version_supported("1.2.3-beta+5"));
        assert!(!RestartPhase::version_supported("0.0.9"));
    }

    #[test]
    fn a_refused_restart_goes_back_to_idle() {
        let mut phase = RestartPhase::Sending;
        phase.sent(&Err(Failure::Denied));
        assert_eq!(phase, RestartPhase::Idle);
    }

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
    fn a_denied_apply_toasts_the_permission_text_with_the_elevation_action() {
        let mut state = State::default();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut ctx = crate::shell::ctx::AppCtx::detached(runtime.handle().clone());
        ctx.can_request_elevation = true;
        let _guard = runtime.enter();
        let client = SettingsClient::new(ctx.host.clone());
        let _ = state.update(Message::Applied(Err(Failure::Denied)), &client, &mut ctx);
        assert_eq!(state.save, Save::Idle);
        let toasts: Vec<_> = ctx.toasts.options().collect();
        assert_eq!(toasts.len(), 1);
        assert_eq!(toasts[0].title.as_deref(), Some(SAVE_FAILED));
        assert_eq!(toasts[0].message, crate::copy::permission_denied());
        assert!(toasts[0].action.is_some());
    }
}
