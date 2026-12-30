//! Service tab, status half: connection and collector health, plus the service log level.

use std::time::{Duration, Instant};

use iced::widget::{column, row, text};
use iced::{Alignment, Element, Task};
use uplink_core::collector::{CollectorHealth, PrivilegeMode};
use uplink_proto::agent::{AgentStatus, LogLevel};
use uplink_proto::client::ConnectionStatus;

use super::client::{Failure, SettingsClient};
use super::form::{action, choices, error_line, field, hint, panel, Save};
use crate::copy;
use crate::kit::badge::{Badge, Tone};
use crate::kit::modal::{Modal, ModalSize};
use crate::kit::spinner::{Spinner, SpinnerSize};
use crate::kit::status_glyph::StatusGlyph;
use crate::kit::toast::ToastOptions;
use crate::motion::MotionClock;
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::shell::degraded::{
    DegradedReason, GuidanceBlocks, GuidanceKind, GuidanceMessage, Platform,
};
use crate::theme::ButtonKind;

const SAVE_FAILED: &str = "Could not save the logging detail";

/// After this long a restart is reported as slow, but the wait continues.
pub const RESTART_SLOW_SECS: u64 = 30;
/// After this long a restart is reported as failed.
pub const RESTART_TIMEOUT_SECS: u64 = 120;
/// How long a failed restart keeps being watched for a late return.
const RESTART_WATCH_SECS: u64 = 600;
/// Slack between a new service's uptime and the time since the restart was acknowledged.
const RESTART_UPTIME_SLACK_SECS: u64 = 2;
/// Seconds between probes once a restart is reported as failed.
const FAILED_PROBE_SECS: u64 = 5;
/// First service version that understands the restart command. A feature gate on the
/// service's release version, independent of the protocol version the handshake negotiates.
const RESTART_MIN_VERSION: ServiceVersion = ServiceVersion::new(0, 1, 0);
/// First service version that understands exclusion patterns and the excluded mode.
pub const EXCLUSION_PATTERNS_MIN_VERSION: ServiceVersion = ServiceVersion::new(1, 3, 0);
/// First service version that reads disk health through its root helper. An older one can claim
/// it is available without ever reading it.
pub const DISK_HEALTH_MIN_VERSION: ServiceVersion = ServiceVersion::new(1, 9, 0);

/// The release version a service reports, for feature gates that are independent of the
/// protocol version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ServiceVersion(u32, u32, u32);

impl ServiceVersion {
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self(major, minor, patch)
    }

    /// Reads `major.minor.patch`, ignoring any pre-release or build suffix; a part that does
    /// not parse counts as 0.
    pub fn parse(version: &str) -> Self {
        let mut parts = version
            .split(['-', '+'])
            .next()
            .unwrap_or_default()
            .split('.')
            .map(|part| part.parse::<u32>().unwrap_or(0));
        Self(
            parts.next().unwrap_or(0),
            parts.next().unwrap_or(0),
            parts.next().unwrap_or(0),
        )
    }

    pub fn at_least(self, minimum: Self) -> bool {
        self >= minimum
    }

    /// Whether a service reporting `agent_version` offers a feature first shipped in `minimum`.
    /// A service of this app's own build (same version string) always counts, so local builds
    /// whose workspace version predates the release keep the feature.
    pub fn supports(agent_version: &str, minimum: Self) -> bool {
        Self::supports_with(agent_version, minimum, env!("CARGO_PKG_VERSION"))
    }

    fn supports_with(agent_version: &str, minimum: Self, own_version: &str) -> bool {
        agent_version == own_version || Self::parse(agent_version).at_least(minimum)
    }
}

/// Whether the service offers exclusion patterns and the excluded events mode.
pub fn exclusion_patterns_supported(agent_version: &str) -> bool {
    ServiceVersion::supports(agent_version, EXCLUSION_PATTERNS_MIN_VERSION)
}

/// False only while connected to a service known to be too old for disk health.
pub fn disk_health_supported(connection: &ConnectionStatus) -> bool {
    match connection {
        ConnectionStatus::Connected { agent_version, .. } => {
            ServiceVersion::supports(agent_version, DISK_HEALTH_MIN_VERSION)
        }
        _ => true,
    }
}

/// What the app currently sees of the restarting service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartStage {
    /// The old service still answers.
    Stopping,
    /// The service does not answer.
    WaitingForService,
    /// The service is back and the connection is being re-established.
    Reconnecting,
}

/// Where a restart of the service stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RestartPhase {
    #[default]
    Idle,
    Confirming,
    Sending,
    Restarting {
        started: Instant,
        stage: RestartStage,
        elapsed_secs: u64,
        seen_down: bool,
        slow: bool,
    },
    /// The service did not answer again in time; it is still watched for a late return.
    Failed {
        started: Instant,
        seen_down: bool,
        gave_up: bool,
    },
    /// The service cannot restart itself; the user restarts it from the system.
    Unsupported,
}

/// What a restart step means for the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartOutcome {
    Pending,
    /// The restart is taking longer than usual; reported once.
    Slow,
    Succeeded,
    TimedOut,
}

impl RestartPhase {
    /// Whether the connected service is new enough to restart itself.
    pub fn version_supported(agent_version: &str) -> bool {
        ServiceVersion::parse(agent_version).at_least(RESTART_MIN_VERSION)
    }

    /// Whether the restart button can be pressed.
    pub fn can_request(self, connected: bool) -> bool {
        connected && matches!(self, Self::Idle | Self::Failed { .. })
    }

    pub fn is_restarting(self) -> bool {
        matches!(self, Self::Sending | Self::Restarting { .. })
    }

    pub fn is_failed(self) -> bool {
        matches!(self, Self::Failed { .. })
    }

    /// Whether ticks and probes should keep running.
    pub fn is_watching(self) -> bool {
        matches!(
            self,
            Self::Restarting { .. } | Self::Failed { gave_up: false, .. }
        )
    }

    /// When the running restart was acknowledged; drives the shell banner.
    pub fn restarting_since(self) -> Option<Instant> {
        match self {
            Self::Restarting { started, .. } => Some(started),
            _ => None,
        }
    }

    /// Time to wait before the next tick.
    pub fn tick_interval(self) -> Duration {
        match self {
            Self::Failed { .. } => Duration::from_secs(FAILED_PROBE_SECS),
            _ => Duration::from_secs(1),
        }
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
    pub fn sent(&mut self, result: &Result<(), Failure>, now: Instant) {
        if *self != Self::Sending {
            return;
        }
        *self = match result {
            // An unanswered restart most likely runs; watching for the service tells.
            Ok(()) | Err(Failure::Unconfirmed) => Self::Restarting {
                started: now,
                stage: RestartStage::Stopping,
                elapsed_secs: 0,
                seen_down: false,
                slow: false,
            },
            Err(Failure::Unsupported { .. } | Failure::Failed(_) | Failure::UnexpectedReply) => {
                Self::Unsupported
            }
            Err(_) => Self::Idle,
        };
    }

    /// Time passed while waiting for the service; `connection` is the app's link to it.
    pub fn tick(&mut self, now: Instant, connection: &ConnectionStatus) -> RestartOutcome {
        let link_down = !matches!(connection, ConnectionStatus::Connected { .. });
        let reconnecting = matches!(connection, ConnectionStatus::Connecting { .. });
        match self {
            Self::Restarting {
                started,
                stage,
                elapsed_secs,
                seen_down,
                slow,
            } => {
                *elapsed_secs = now.saturating_duration_since(*started).as_secs();
                *seen_down |= link_down;
                *stage = stage_of(*seen_down, reconnecting);
                if *elapsed_secs >= RESTART_TIMEOUT_SECS {
                    *self = Self::Failed {
                        started: *started,
                        seen_down: *seen_down,
                        gave_up: false,
                    };
                    return RestartOutcome::TimedOut;
                }
                if *elapsed_secs >= RESTART_SLOW_SECS && !*slow {
                    *slow = true;
                    return RestartOutcome::Slow;
                }
                RestartOutcome::Pending
            }
            Self::Failed {
                started,
                seen_down,
                gave_up,
            } => {
                *seen_down |= link_down;
                let elapsed = now.saturating_duration_since(*started).as_secs();
                *gave_up = elapsed >= RESTART_TIMEOUT_SECS + RESTART_WATCH_SECS;
                RestartOutcome::Pending
            }
            _ => RestartOutcome::Pending,
        }
    }

    /// A probe of the service finished; `uptime_secs` is its reply, `None` when it did not answer.
    pub fn probed(&mut self, uptime_secs: Option<u64>, now: Instant) -> RestartOutcome {
        let (started, seen_down) = match self {
            Self::Restarting {
                started, seen_down, ..
            }
            | Self::Failed {
                started, seen_down, ..
            } => (*started, seen_down),
            _ => return RestartOutcome::Pending,
        };
        let Some(uptime) = uptime_secs else {
            *seen_down = true;
            if let Self::Restarting { stage, .. } = self {
                *stage = RestartStage::WaitingForService;
            }
            return RestartOutcome::Pending;
        };
        let elapsed = now.saturating_duration_since(started).as_secs();
        if *seen_down || uptime <= elapsed + RESTART_UPTIME_SLACK_SECS {
            *self = Self::Idle;
            return RestartOutcome::Succeeded;
        }
        RestartOutcome::Pending
    }
}

fn stage_of(seen_down: bool, reconnecting: bool) -> RestartStage {
    if reconnecting {
        RestartStage::Reconnecting
    } else if seen_down {
        RestartStage::WaitingForService
    } else {
        RestartStage::Stopping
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
    RestartProbed(Option<u64>),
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

fn next_tick(after: Duration) -> Task<Message> {
    Task::perform(tokio::time::sleep(after), |()| Message::RestartTick)
}

pub fn health_tone(health: &CollectorHealth) -> Tone {
    match health {
        CollectorHealth::Healthy => Tone::Success,
        CollectorHealth::Starting => Tone::Info,
        CollectorHealth::Degraded { .. } => Tone::Warning,
        CollectorHealth::Unavailable { .. } => Tone::Danger,
        CollectorHealth::Unsupported { .. } => Tone::Neutral,
    }
}

pub fn health_label(health: &CollectorHealth) -> String {
    match health {
        CollectorHealth::Healthy => "Working".into(),
        CollectorHealth::Starting => "Starting".into(),
        CollectorHealth::Degraded { reason } => format!("Limited: {reason}"),
        CollectorHealth::Unavailable { reason } => format!("Not available: {reason}"),
        CollectorHealth::Unsupported { reason } => format!("Not supported here: {reason}"),
    }
}

impl State {
    /// The restart confirmation, a service restart or a save in progress.
    pub fn blocks_restart(&self) -> bool {
        self.confirm_dialog() || self.restart.is_restarting() || self.save.is_pending()
    }

    /// Tells the shell whether a restart is running so its banner can say so.
    fn sync_restart(&self, ctx: &mut AppCtx) {
        ctx.service_restart_since = self.restart.restarting_since();
    }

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
                self.restart.sent(&result, Instant::now());
                self.sync_restart(ctx);
                match (&self.restart, &result) {
                    (RestartPhase::Restarting { .. }, _) => {
                        ctx.toast(ToastOptions::info(copy::RESTART_STARTED));
                        return next_tick(self.restart.tick_interval());
                    }
                    (RestartPhase::Idle, Err(failure)) => {
                        ctx.toast_failure(copy::RESTART_SERVICE, failure);
                    }
                    _ => {}
                }
            }
            Message::RestartTick => {
                if !self.restart.is_watching() {
                    return Task::none();
                }
                match self.restart.tick(Instant::now(), &ctx.connection) {
                    RestartOutcome::TimedOut => {
                        ctx.toast(ToastOptions::error(copy::RESTART_TIMED_OUT));
                    }
                    RestartOutcome::Slow => {
                        ctx.toast(ToastOptions::info(copy::RESTART_SLOW));
                    }
                    _ => {}
                }
                self.sync_restart(ctx);
                if self.restart.is_watching() {
                    return Task::batch([
                        Task::perform(client.clone().probe_agent(), |result| {
                            Message::RestartProbed(result.ok())
                        }),
                        next_tick(self.restart.tick_interval()),
                    ]);
                }
            }
            Message::RestartProbed(uptime) => {
                if self.restart.probed(uptime, Instant::now()) == RestartOutcome::Succeeded {
                    ctx.toast(ToastOptions::success(copy::RESTART_DONE));
                }
                self.sync_restart(ctx);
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
                    self.progress(ctx.clock, p),
                    hint(copy::RESTART_MONITORING_RESUMES, p),
                ]
                .spacing(6)
                .into(),
                _ if self.restart.is_failed() => column![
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

        body = body.push(self.restart_view(p, ctx.clock));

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
    /// Whether the restart confirmation is open.
    pub fn confirm_dialog(&self) -> bool {
        matches!(self.restart, RestartPhase::Confirming)
    }

    /// The restart confirmation as a dialog over `page`; `wrap` lifts this screen's messages
    /// into the caller's message type.
    pub fn confirm_modal<'a, M: Clone + 'a>(
        &self,
        page: Element<'a, M>,
        p: crate::theme::Palette,
        wrap: fn(Message) -> M,
    ) -> Element<'a, M> {
        let footer: Element<'a, Message> = row![
            action(
                copy::RESTART_SERVICE,
                Some(Message::RestartConfirm),
                ButtonKind::Primary,
                p
            ),
            action("Cancel", Some(Message::RestartCancel), ButtonKind::Ghost, p),
        ]
        .spacing(8)
        .into();
        Modal::new(
            page,
            hint(copy::RESTART_CONFIRM_BODY, p),
            wrap(Message::RestartCancel),
        )
        .title(copy::RESTART_CONFIRM_TITLE)
        .footer(footer.map(wrap))
        .size(ModalSize::Narrow)
        .view(p)
    }

    /// The restart button with its hint, or the fallback that replaces it.
    fn restart_view<'a>(
        &'a self,
        p: crate::theme::Palette,
        clock: &MotionClock,
    ) -> Element<'a, Message> {
        match self.restart {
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
                let controls = row![
                    action(
                        label,
                        phase.can_request(true).then_some(Message::RestartAsk),
                        ButtonKind::Ghost,
                        p
                    ),
                    hint(copy::RESTART_HINT, p),
                ]
                .spacing(12)
                .align_y(Alignment::Center);
                if phase.is_restarting() {
                    column![controls, self.progress(clock, p)].spacing(8).into()
                } else {
                    controls.into()
                }
            }
        }
    }

    /// Spinner with the current stage of the running restart and the seconds spent so far.
    fn progress<'a>(&self, clock: &MotionClock, p: crate::theme::Palette) -> Element<'a, Message> {
        let line = match self.restart {
            RestartPhase::Restarting {
                stage,
                elapsed_secs,
                slow,
                ..
            } => {
                let stage = match (slow, stage) {
                    (true, _) => copy::RESTART_STAGE_SLOW,
                    (_, RestartStage::Stopping) => copy::RESTART_STAGE_STOPPING,
                    (_, RestartStage::WaitingForService) => copy::RESTART_STAGE_WAITING,
                    (_, RestartStage::Reconnecting) => copy::RESTART_STAGE_RECONNECTING,
                };
                copy::restart_progress(stage, elapsed_secs)
            }
            _ => copy::RESTARTING.to_string(),
        };
        row![
            Spinner::new().size(SpinnerSize::Small).view(p, clock),
            text(line).size(13).color(p.text)
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .into()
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
impl State {
    /// Opens a dialog and returns the message that closes it.
    pub fn open_test_dialog(&mut self) -> Message {
        self.restart = RestartPhase::Confirming;
        Message::RestartCancel
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn up() -> ConnectionStatus {
        ConnectionStatus::Connected {
            protocol_version: 1,
            agent_version: "0.1.0".into(),
        }
    }

    fn down() -> ConnectionStatus {
        ConnectionStatus::Disconnected {
            last_error: None,
            access_denied: false,
            retry_in_ms: 100,
        }
    }

    fn at(origin: Instant, secs: u64) -> Instant {
        origin + Duration::from_secs(secs)
    }

    fn restarting(origin: Instant) -> RestartPhase {
        let mut phase = RestartPhase::Idle;
        phase.request(true);
        assert_eq!(phase, RestartPhase::Confirming);
        assert!(phase.confirm());
        assert_eq!(phase, RestartPhase::Sending);
        phase.sent(&Ok(()), origin);
        phase
    }

    #[test]
    fn restart_goes_from_idle_through_confirming_to_success_on_reconnect() {
        let t0 = Instant::now();
        let mut phase = restarting(t0);
        assert!(phase.is_restarting());
        assert_eq!(phase.probed(None, at(t0, 1)), RestartOutcome::Pending);
        assert_eq!(phase.tick(at(t0, 2), &down()), RestartOutcome::Pending);
        assert!(matches!(
            phase,
            RestartPhase::Restarting {
                stage: RestartStage::WaitingForService,
                ..
            }
        ));
        assert_eq!(
            phase.probed(Some(300), at(t0, 4)),
            RestartOutcome::Succeeded
        );
        assert_eq!(phase, RestartPhase::Idle);
    }

    #[test]
    fn the_stage_follows_the_connection() {
        let t0 = Instant::now();
        let mut phase = restarting(t0);
        phase.tick(at(t0, 1), &up());
        assert!(matches!(
            phase,
            RestartPhase::Restarting {
                stage: RestartStage::Stopping,
                elapsed_secs: 1,
                ..
            }
        ));
        phase.tick(at(t0, 5), &ConnectionStatus::Connecting { attempt: 1 });
        assert!(matches!(
            phase,
            RestartPhase::Restarting {
                stage: RestartStage::Reconnecting,
                elapsed_secs: 5,
                ..
            }
        ));
    }

    #[test]
    fn an_old_agent_answering_is_not_success() {
        let t0 = Instant::now();
        let mut phase = restarting(t0);
        assert_eq!(
            phase.probed(Some(4000), at(t0, 10)),
            RestartOutcome::Pending
        );
        assert!(phase.is_restarting());
    }

    #[test]
    fn a_new_agent_uptime_is_success_without_a_seen_outage() {
        let t0 = Instant::now();
        let mut phase = restarting(t0);
        assert_eq!(phase.probed(Some(3), at(t0, 4)), RestartOutcome::Succeeded);
        assert_eq!(phase, RestartPhase::Idle);
    }

    #[test]
    fn the_soft_deadline_keeps_waiting_and_notes_slowness() {
        let t0 = Instant::now();
        let mut phase = restarting(t0);
        assert_eq!(
            phase.tick(at(t0, RESTART_SLOW_SECS - 1), &down()),
            RestartOutcome::Pending
        );
        assert_eq!(
            phase.tick(at(t0, RESTART_SLOW_SECS), &down()),
            RestartOutcome::Slow
        );
        assert_eq!(
            phase.tick(at(t0, RESTART_SLOW_SECS + 1), &down()),
            RestartOutcome::Pending
        );
        assert!(phase.is_restarting());
        assert_eq!(phase.probed(Some(5), at(t0, 70)), RestartOutcome::Succeeded);
    }

    #[test]
    fn the_hard_deadline_fails_once() {
        let t0 = Instant::now();
        let mut phase = restarting(t0);
        assert_eq!(
            phase.tick(at(t0, RESTART_TIMEOUT_SECS), &down()),
            RestartOutcome::TimedOut
        );
        assert!(phase.is_failed());
        assert!(phase.can_request(true));
        assert_eq!(
            phase.tick(at(t0, RESTART_TIMEOUT_SECS + 5), &down()),
            RestartOutcome::Pending
        );
        assert!(phase.is_watching());
    }

    #[test]
    fn a_late_return_after_failure_succeeds() {
        let t0 = Instant::now();
        let mut phase = restarting(t0);
        phase.tick(at(t0, RESTART_TIMEOUT_SECS), &down());
        assert_eq!(
            phase.probed(None, at(t0, RESTART_TIMEOUT_SECS + 5)),
            RestartOutcome::Pending
        );
        assert!(phase.is_failed());
        assert_eq!(
            phase.probed(Some(1), at(t0, RESTART_TIMEOUT_SECS + 10)),
            RestartOutcome::Succeeded
        );
        assert_eq!(phase, RestartPhase::Idle);
    }

    #[test]
    fn a_failed_restart_is_watched_for_ten_minutes_then_dropped() {
        let t0 = Instant::now();
        let mut phase = restarting(t0);
        phase.tick(at(t0, RESTART_TIMEOUT_SECS), &down());
        phase.tick(
            at(t0, RESTART_TIMEOUT_SECS + RESTART_WATCH_SECS - 1),
            &down(),
        );
        assert!(phase.is_watching());
        phase.tick(at(t0, RESTART_TIMEOUT_SECS + RESTART_WATCH_SECS), &down());
        assert!(!phase.is_watching());
        assert!(phase.is_failed());
    }

    #[test]
    fn only_a_running_restart_drives_the_banner() {
        let t0 = Instant::now();
        let mut phase = restarting(t0);
        assert_eq!(phase.restarting_since(), Some(t0));
        phase.tick(at(t0, RESTART_TIMEOUT_SECS), &down());
        assert_eq!(phase.restarting_since(), None);
    }

    #[test]
    fn the_button_is_disabled_while_disconnected_or_busy() {
        assert!(RestartPhase::Idle.can_request(true));
        assert!(!RestartPhase::Idle.can_request(false));
        assert!(!restarting(Instant::now()).can_request(true));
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
    fn the_confirm_dialog_shows_only_while_confirming() {
        let mut state = State::default();
        assert!(!state.confirm_dialog());
        state.restart = RestartPhase::Confirming;
        assert!(state.confirm_dialog());
        state.restart = RestartPhase::Sending;
        assert!(!state.confirm_dialog());
    }

    #[test]
    fn escape_cancels_the_restart_confirm() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut ctx = crate::shell::ctx::AppCtx::detached(runtime.handle().clone());
        let _guard = runtime.enter();
        let client = SettingsClient::new(ctx.host.clone());
        let mut state = State {
            restart: RestartPhase::Confirming,
            ..State::default()
        };
        let _ = state.update(Message::RestartCancel, &client, &mut ctx);
        assert_eq!(state.restart, RestartPhase::Idle);
        assert!(!state.confirm_dialog());
    }

    #[test]
    fn a_restart_without_an_answer_waits_for_the_service() {
        let mut phase = RestartPhase::Sending;
        phase.sent(&Err(Failure::Unconfirmed), Instant::now());
        assert!(phase.is_restarting());
    }

    #[test]
    fn an_old_service_gets_the_guidance_fallback() {
        let mut phase = RestartPhase::Sending;
        phase.sent(
            &Err(Failure::Failed("unknown variant".into())),
            Instant::now(),
        );
        assert_eq!(phase, RestartPhase::Unsupported);
        assert!(RestartPhase::version_supported("0.1.0"));
        assert!(ServiceVersion::parse("1.3.0-rc.1+build").at_least(ServiceVersion::new(1, 3, 0)));
        assert!(!ServiceVersion::parse("1.2.9").at_least(ServiceVersion::new(1, 3, 0)));
        assert!(ServiceVersion::parse("2").at_least(ServiceVersion::new(1, 3, 0)));
    }

    #[test]
    fn a_service_of_the_same_build_passes_a_gate_above_its_version() {
        let minimum = ServiceVersion::new(1, 3, 0);
        assert!(!ServiceVersion::supports_with("0.5.0", minimum, "0.6.0"));
        assert!(ServiceVersion::supports_with("0.5.0", minimum, "0.5.0"));
        assert!(ServiceVersion::supports_with("1.3.0", minimum, "0.5.0"));
        assert!(!ServiceVersion::supports_with("1.2.9", minimum, "0.5.0"));
        assert!(ServiceVersion::supports(env!("CARGO_PKG_VERSION"), minimum));
        assert!(exclusion_patterns_supported(env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn restart_version_gate_follows_the_minimum() {
        assert!(RestartPhase::version_supported("1.2.3-beta+5"));
        assert!(!RestartPhase::version_supported("0.0.9"));
    }

    #[test]
    fn a_refused_restart_goes_back_to_idle() {
        let mut phase = RestartPhase::Sending;
        phase.sent(&Err(Failure::Denied), Instant::now());
        assert_eq!(phase, RestartPhase::Idle);
    }

    fn toast_kinds(ctx: &crate::shell::ctx::AppCtx) -> Vec<crate::kit::toast::ToastKind> {
        ctx.toasts.options().map(|toast| toast.kind).collect()
    }

    #[test]
    fn a_restart_toasts_start_slow_and_success_then_clears_the_banner_flag() {
        use crate::kit::toast::ToastKind;
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut ctx = crate::shell::ctx::AppCtx::detached(runtime.handle().clone());
        let _guard = runtime.enter();
        let client = SettingsClient::new(ctx.host.clone());
        let t0 = Instant::now();
        let mut state = State {
            restart: RestartPhase::Sending,
            ..State::default()
        };
        let _ = state.update(Message::RestartSent(Ok(())), &client, &mut ctx);
        assert_eq!(toast_kinds(&ctx), [ToastKind::Info]);
        assert!(ctx.service_restart_since.is_some());

        state.restart.tick(at(t0, 0), &down());
        let _ = state.update(Message::RestartProbed(None), &client, &mut ctx);
        let _ = state.update(Message::RestartProbed(Some(2)), &client, &mut ctx);
        assert_eq!(toast_kinds(&ctx), [ToastKind::Info, ToastKind::Success]);
        assert_eq!(state.restart, RestartPhase::Idle);
        assert!(ctx.service_restart_since.is_none());
    }

    #[test]
    fn a_restart_that_never_returns_toasts_one_failure_and_a_late_return_succeeds() {
        use crate::kit::toast::ToastKind;
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut ctx = crate::shell::ctx::AppCtx::detached(runtime.handle().clone());
        let _guard = runtime.enter();
        let client = SettingsClient::new(ctx.host.clone());
        let past = Instant::now() - Duration::from_secs(RESTART_TIMEOUT_SECS + 1);
        let mut state = State {
            restart: RestartPhase::Restarting {
                started: past,
                stage: RestartStage::WaitingForService,
                elapsed_secs: 0,
                seen_down: true,
                slow: true,
            },
            ..State::default()
        };
        let _ = state.update(Message::RestartTick, &client, &mut ctx);
        assert_eq!(toast_kinds(&ctx), [ToastKind::Error]);
        assert!(state.restart.is_failed());
        assert!(ctx.service_restart_since.is_none());

        let _ = state.update(Message::RestartTick, &client, &mut ctx);
        assert_eq!(toast_kinds(&ctx), [ToastKind::Error]);

        let _ = state.update(Message::RestartProbed(Some(1)), &client, &mut ctx);
        assert_eq!(toast_kinds(&ctx), [ToastKind::Error, ToastKind::Success]);
        assert_eq!(state.restart, RestartPhase::Idle);
    }

    #[test]
    fn a_slow_restart_toasts_once_and_keeps_waiting() {
        use crate::kit::toast::ToastKind;
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut ctx = crate::shell::ctx::AppCtx::detached(runtime.handle().clone());
        let _guard = runtime.enter();
        let client = SettingsClient::new(ctx.host.clone());
        let past = Instant::now() - Duration::from_secs(RESTART_SLOW_SECS + 1);
        let mut state = State {
            restart: RestartPhase::Restarting {
                started: past,
                stage: RestartStage::WaitingForService,
                elapsed_secs: 0,
                seen_down: true,
                slow: false,
            },
            ..State::default()
        };
        let _ = state.update(Message::RestartTick, &client, &mut ctx);
        let _ = state.update(Message::RestartTick, &client, &mut ctx);
        assert_eq!(toast_kinds(&ctx), [ToastKind::Info]);
        assert!(state.restart.is_restarting());
        assert!(ctx.service_restart_since.is_some());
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
        let unsupported = CollectorHealth::unsupported("no eBPF on this kernel");
        assert_eq!(health_tone(&unsupported), Tone::Neutral);
        assert_eq!(
            health_label(&unsupported),
            "Not supported here: no eBPF on this kernel"
        );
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
