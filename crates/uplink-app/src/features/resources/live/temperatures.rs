//! Temperatures tab: CPU and motherboard, GPU, drive and battery sensors, plus the actions that
//! bring back the CPU package sensor on Windows PCs without one: install PawnIO, start its
//! stopped driver, repair it, or show the manual steps.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use iced::widget::{column, row, space, text};
use iced::{Alignment, Element, Length, Task};
use uplink_proto::resources::{
    CpuTempCause, GpuStats, ResourceCapabilities, TemperatureKind, TemperatureReading,
};

use crate::kit::badge::{Badge, Tone};
use crate::kit::command_block::{self, CommandBlock};
use crate::kit::empty_state::EmptyState;
use crate::kit::focus_button::focus_button;
use crate::kit::form::action_button;
use crate::kit::modal::Modal;
use crate::kit::panel::Panel;
use crate::platform::elevation::{ElevatedLaunch, Elevation, ElevationError};
use crate::shell::ctx::AppCtx;
use crate::theme::{ButtonKind, Palette};

const CHECK_AGAIN_LABEL: &str = "Check again";
const ZONE_LABEL_PREFIX: &str = "Thermal zone";
const ZONE_HINT: &str = "Approximate board temperature, not the CPU die temperature";
const NO_SENSOR_TITLE: &str = "No usable temperature sensor reported by this PC";
const NO_SENSOR_DETAIL: &str = "Windows reads the thermal zones the firmware reports.\nMany desktop boards do not report a CPU temperature.";
/// Start of the reason the agent sends on a virtual machine.
const VIRTUAL_MACHINE_REASON_PREFIX: &str = "This PC is a virtual machine";
const VIRTUAL_MACHINE_TITLE: &str = "No CPU temperature sensor in a virtual machine";
const ENABLE_LABEL: &str = "Enable CPU temperature";
const ENABLE_HELP: &str = "Installs the PawnIO driver, which reads the CPU's own temperature \
                           sensor. Windows asks for administrator approval.";
const ENABLE_INSTALLING: &str = "Installing PawnIO. Approve the Windows prompt to continue.";
const ENABLE_INSTALLED: &str = "PawnIO is installed. The CPU temperature appears in a few seconds.";
const ENABLE_RESTART: &str =
    "PawnIO is installed. Restart Windows if the CPU temperature does not appear.";
const ENABLE_DECLINED: &str =
    "PawnIO was not installed because administrator approval was declined. Select Enable CPU \
     temperature to try again.";
const ENABLE_MISSING_SETUP: &str =
    "The PawnIO installer is missing from this installation. Reinstall Arcane Uplink and try \
     again.";
const START_LABEL: &str = "Start PawnIO";
const START_HELP: &str = "Starts the PawnIO driver. Windows asks for administrator approval.";
const START_STARTING: &str = "Starting PawnIO. Approve the Windows prompt to continue.";
const START_WAITING: &str = "Starting...";
const START_DECLINED: &str =
    "PawnIO was not started because administrator approval was declined. Select Start PawnIO to \
     try again.";
const REPAIR_LABEL: &str = "Repair PawnIO";
const REPAIR_HELP: &str = "PawnIO still is not running. Repair reruns the PawnIO installer, which \
                           can restore its driver. Windows asks for administrator approval.";
const HOW_TO_LABEL: &str = "How to enable";
const HOW_TO_TITLE: &str = "Enable the CPU temperature";
/// The installer the Arcane Uplink installer bundles next to the app.
const PAWNIO_SETUP: [&str; 2] = ["pawnio", "PawnIO_setup.exe"];
/// Exit code PawnIO's installer returns in silent mode when Windows needs a restart.
const ERROR_SUCCESS_REBOOT_REQUIRED: u32 = 3010;
/// `sc.exe start` exit code when the service already runs; the goal is reached.
const ERROR_SERVICE_ALREADY_RUNNING: u32 = 1056;
/// How long after a start the agent needs to probe again (it retries a stopped driver every 5
/// seconds) before a still-stopped report counts as a failed start.
const START_SETTLE: Duration = Duration::from_secs(8);

const WINGET_COMMAND: &str = "winget install namazso.PawnIO";
const SC_START_COMMAND: &str = "sc.exe start PawnIO";
const PAWNIO_URL: &str = "https://pawnio.eu";

/// What the CPU / motherboard panel shows.
#[derive(Debug, Clone, PartialEq)]
pub enum CpuSection {
    Readings {
        rows: Vec<(String, String)>,
        /// Set when a reading is a firmware thermal zone rather than a CPU sensor.
        hint: Option<&'static str>,
    },
    Unavailable {
        title: &'static str,
        detail: String,
        /// False when rechecking cannot help, as on a virtual machine.
        check_again: bool,
        /// What the agent says keeps the CPU package sensor off, when it says.
        cause: Option<CpuTempCause>,
    },
}

/// Which resolve buttons the panel offers for a cause.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CpuActions {
    /// Install PawnIO with the bundled installer.
    pub enable: bool,
    /// Start the stopped PawnIO driver.
    pub start: bool,
    /// Rerun the bundled installer because the driver stayed stopped after a start.
    pub repair: bool,
    /// Show the manual steps, for when there is no bundled installer.
    pub how_to: bool,
}

impl CpuActions {
    pub fn of(cause: Option<&CpuTempCause>, installer_bundled: bool, still_stopped: bool) -> Self {
        match cause {
            Some(CpuTempCause::PawnioMissing) => Self {
                enable: installer_bundled,
                how_to: !installer_bundled,
                ..Self::default()
            },
            Some(CpuTempCause::DriverNotRunning { .. }) => Self {
                start: true,
                repair: installer_bundled && still_stopped,
                how_to: !installer_bundled,
                ..Self::default()
            },
            _ => Self::default(),
        }
    }

    fn any(self) -> bool {
        self.enable || self.start || self.repair || self.how_to
    }
}

/// `(label, formatted value)` rows of one panel.
type Rows = Vec<(String, String)>;

/// Every panel of the Temperatures tab, with readings bucketed by kind.
#[derive(Debug, Clone, PartialEq)]
pub struct TemperatureSections {
    pub cpu: CpuSection,
    /// `Gpu`-kind readings; the view lists them after the `GpuStats` rows.
    pub gpu: Rows,
    pub drives: Rows,
    pub battery: Rows,
}

impl TemperatureSections {
    pub fn of(temperatures: &[TemperatureReading], capabilities: &ResourceCapabilities) -> Self {
        let rows_of = |keep: fn(TemperatureKind) -> bool| -> Vec<&TemperatureReading> {
            temperatures.iter().filter(|t| keep(t.kind)).collect()
        };
        let format_rows = |readings: &[&TemperatureReading]| -> Rows {
            readings
                .iter()
                .map(|t| (t.label.clone(), format_celsius(t.celsius)))
                .collect()
        };
        let cpu_readings = rows_of(|k| {
            matches!(
                k,
                TemperatureKind::Cpu | TemperatureKind::Board | TemperatureKind::Other
            )
        });
        let cpu = if capabilities.temperatures_available && !cpu_readings.is_empty() {
            let hint = cpu_readings
                .iter()
                .any(|t| t.label.starts_with(ZONE_LABEL_PREFIX))
                .then_some(ZONE_HINT);
            CpuSection::Readings {
                rows: format_rows(&cpu_readings),
                hint,
            }
        } else {
            match capabilities.cpu_temps_requires.as_deref().map(str::trim) {
                Some(reason) if reason.starts_with(VIRTUAL_MACHINE_REASON_PREFIX) => {
                    CpuSection::Unavailable {
                        title: VIRTUAL_MACHINE_TITLE,
                        detail: reason.to_string(),
                        check_again: false,
                        cause: None,
                    }
                }
                Some(reason) if !reason.is_empty() => {
                    let cause = CpuTempCause::parse(reason).map(|(cause, _)| cause);
                    let line = cause
                        .as_ref()
                        .map_or_else(|| reason.to_string(), CpuTempCause::describe);
                    CpuSection::Unavailable {
                        title: NO_SENSOR_TITLE,
                        detail: format!("{line}\n{NO_SENSOR_DETAIL}"),
                        check_again: true,
                        cause,
                    }
                }
                _ => CpuSection::Unavailable {
                    title: NO_SENSOR_TITLE,
                    detail: NO_SENSOR_DETAIL.to_string(),
                    check_again: true,
                    cause: None,
                },
            }
        };
        Self {
            cpu,
            gpu: format_rows(&rows_of(|k| k == TemperatureKind::Gpu)),
            drives: format_rows(&rows_of(|k| k == TemperatureKind::Storage)),
            battery: format_rows(&rows_of(|k| k == TemperatureKind::Battery)),
        }
    }
}

pub fn format_celsius(celsius: f64) -> String {
    format!("{}\u{b0}C", celsius.round() as i64)
}

/// How a silent PawnIO install ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupOutcome {
    Installed,
    RestartRequired,
}

impl SetupOutcome {
    /// Exit codes 0 and 3010 (`ERROR_SUCCESS_REBOOT_REQUIRED`) are success; Windows is never
    /// restarted for the user.
    pub fn from_exit_code(code: u32) -> Result<Self, String> {
        match code {
            0 => Ok(Self::Installed),
            ERROR_SUCCESS_REBOOT_REQUIRED => Ok(Self::RestartRequired),
            code => Err(format!(
                "PawnIO setup failed with exit code {code}. Install PawnIO from pawnio.eu and \
                 try again."
            )),
        }
    }
}

/// The official PawnIO installer bundled next to the app executable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PawnIoSetup {
    path: PathBuf,
}

impl PawnIoSetup {
    /// The bundled installer, or `None` when this build does not carry it. Looked up once per
    /// process because the panel asks on every frame.
    pub fn bundled() -> Option<Self> {
        static BUNDLED: OnceLock<Option<PathBuf>> = OnceLock::new();
        BUNDLED
            .get_or_init(|| {
                if !cfg!(windows) {
                    return None;
                }
                let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
                let path = PAWNIO_SETUP.iter().fold(dir, |path, part| path.join(part));
                path.is_file().then_some(path)
            })
            .clone()
            .map(|path| Self { path })
    }

    /// Hidden, silent install; the installer elevates through the single UAC prompt.
    pub fn launch(&self) -> ElevatedLaunch {
        ElevatedLaunch::new(&self.path, &["-install".to_owned(), "-silent".to_owned()]).hidden()
    }

    /// Runs the installer elevated and waits for it. Blocks, so call it from a worker thread.
    fn run(&self) -> Result<SetupOutcome, String> {
        let child = Elevation::run_elevated(&self.launch()).map_err(|error| match error {
            ElevationError::Cancelled => ENABLE_DECLINED.to_string(),
            ElevationError::Failed(reason) => {
                format!("Could not start the PawnIO installer: {reason}. Try again.")
            }
        })?;
        match child.wait() {
            Some(code) => SetupOutcome::from_exit_code(code),
            None => Err("Could not tell whether PawnIO was installed. Select Check again.".into()),
        }
    }
}

/// Progress of "Enable CPU temperature".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum EnablePhase {
    #[default]
    Idle,
    Installing,
    Done(SetupOutcome),
    Failed(String),
}

#[derive(Debug, Clone)]
pub enum EnableMessage {
    Start,
    Finished(Result<SetupOutcome, String>),
}

/// State of the "Enable CPU temperature" action. The agent notices the new driver on its own
/// within seconds, so a finished install needs no further request.
#[derive(Debug, Default)]
pub struct EnableCpuTemperature {
    phase: EnablePhase,
}

impl EnableCpuTemperature {
    pub fn phase(&self) -> &EnablePhase {
        &self.phase
    }

    pub fn update(&mut self, message: EnableMessage) -> Task<EnableMessage> {
        self.update_with(message, PawnIoSetup::bundled)
    }

    fn update_with(
        &mut self,
        message: EnableMessage,
        locate: impl FnOnce() -> Option<PawnIoSetup>,
    ) -> Task<EnableMessage> {
        match message {
            EnableMessage::Start => {
                if self.phase == EnablePhase::Installing {
                    return Task::none();
                }
                let Some(setup) = locate() else {
                    self.phase = EnablePhase::Failed(ENABLE_MISSING_SETUP.into());
                    return Task::none();
                };
                self.phase = EnablePhase::Installing;
                Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || setup.run())
                            .await
                            .unwrap_or_else(|error| Err(error.to_string()))
                    },
                    EnableMessage::Finished,
                )
            }
            EnableMessage::Finished(result) => {
                self.phase = match result {
                    Ok(outcome) => EnablePhase::Done(outcome),
                    Err(message) => EnablePhase::Failed(message),
                };
                Task::none()
            }
        }
    }

    /// The line under the buttons for the current phase.
    pub fn status(&self) -> &str {
        match &self.phase {
            EnablePhase::Idle => ENABLE_HELP,
            EnablePhase::Installing => ENABLE_INSTALLING,
            EnablePhase::Done(SetupOutcome::Installed) => ENABLE_INSTALLED,
            EnablePhase::Done(SetupOutcome::RestartRequired) => ENABLE_RESTART,
            EnablePhase::Failed(message) => message,
        }
    }
}

/// Progress of "Start PawnIO".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum StartPhase {
    #[default]
    Idle,
    /// Waiting for the elevated `sc.exe`.
    Starting,
    /// `sc.exe` finished at this time; waiting for the agent to report the driver.
    Started(Instant),
    /// The agent still reports the driver stopped after a start.
    StillStopped,
    Failed(String),
}

#[derive(Debug, Clone)]
pub enum StartMessage {
    Start,
    Finished(Result<(), String>),
}

/// The stopped-driver fix: `sc.exe start PawnIO` elevated. Nothing starts the driver without the
/// user's click; the agent notices a started driver on its own.
#[derive(Debug, Default)]
pub struct StartPawnIo {
    phase: StartPhase,
}

impl StartPawnIo {
    pub fn phase(&self) -> &StartPhase {
        &self.phase
    }

    /// True once a start did not bring the driver up, which is when Repair is offered.
    pub fn still_stopped(&self) -> bool {
        self.phase == StartPhase::StillStopped
    }

    /// The elevated `sc.exe start PawnIO`, by absolute path so nothing on `PATH` can stand in.
    pub fn launch() -> ElevatedLaunch {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let sc = PathBuf::from(root).join("System32").join("sc.exe");
        ElevatedLaunch::new(sc, &["start".to_owned(), "PawnIO".to_owned()]).hidden()
    }

    /// Success is `sc.exe` exiting 0, or 1056 when the driver already runs.
    pub fn outcome_of(exit_code: u32) -> Result<(), String> {
        match exit_code {
            0 | ERROR_SERVICE_ALREADY_RUNNING => Ok(()),
            code => Err(format!(
                "Windows could not start PawnIO (sc.exe exit code {code})."
            )),
        }
    }

    fn run() -> Result<(), String> {
        let child = Elevation::run_elevated(&Self::launch()).map_err(|error| match error {
            ElevationError::Cancelled => START_DECLINED.to_string(),
            ElevationError::Failed(reason) => {
                format!("Could not run sc.exe: {reason}. Try again.")
            }
        })?;
        match child.wait() {
            Some(code) => Self::outcome_of(code),
            None => Err("Could not tell whether PawnIO started. Select Check again.".into()),
        }
    }

    pub fn update(&mut self, message: StartMessage, now: Instant) -> Task<StartMessage> {
        match message {
            StartMessage::Start => {
                if self.phase == StartPhase::Starting {
                    return Task::none();
                }
                self.phase = StartPhase::Starting;
                Task::perform(
                    async {
                        tokio::task::spawn_blocking(Self::run)
                            .await
                            .unwrap_or_else(|error| Err(error.to_string()))
                    },
                    StartMessage::Finished,
                )
            }
            StartMessage::Finished(result) => {
                self.phase = match result {
                    Ok(()) => StartPhase::Started(now),
                    Err(message) => StartPhase::Failed(message),
                };
                Task::none()
            }
        }
    }

    /// Follows the agent's latest report: a driver that came up ends the action, one that is
    /// still stopped after the agent had time to probe again turns into [`StartPhase::StillStopped`].
    pub fn on_report(&mut self, cause: Option<&CpuTempCause>, now: Instant) {
        if !matches!(cause, Some(CpuTempCause::DriverNotRunning { .. })) {
            if self.phase != StartPhase::Starting {
                self.phase = StartPhase::Idle;
            }
            return;
        }
        if let StartPhase::Started(at) = self.phase {
            if now.duration_since(at) >= START_SETTLE {
                self.phase = StartPhase::StillStopped;
            }
        }
    }

    /// The line under the buttons, `None` when there is nothing to report yet.
    pub fn status(&self) -> Option<&str> {
        match &self.phase {
            StartPhase::Idle => None,
            StartPhase::Starting => Some(START_STARTING),
            StartPhase::Started(_) => Some(START_WAITING),
            StartPhase::StillStopped => Some(REPAIR_HELP),
            StartPhase::Failed(message) => Some(message),
        }
    }
}

#[derive(Debug, Clone)]
pub enum HowToMessage {
    Open,
    Close,
    Block(usize, command_block::Message),
}

/// The "How to enable" dialog: the manual steps for the cause, as copyable commands.
#[derive(Debug)]
pub struct HowToEnable {
    open: bool,
    blocks: [CommandBlock; 3],
}

impl Default for HowToEnable {
    fn default() -> Self {
        Self {
            open: false,
            blocks: [WINGET_COMMAND, SC_START_COMMAND, PAWNIO_URL].map(CommandBlock::new),
        }
    }
}

impl HowToEnable {
    /// Positions in the block list and the sentence that introduces them, per cause.
    fn steps(cause: Option<&CpuTempCause>) -> (&'static str, &'static [usize]) {
        match cause {
            Some(CpuTempCause::DriverNotRunning { .. }) => (
                "PawnIO is installed but its driver is not running. In a PowerShell window opened \
                 as administrator, run the first command. If it does not help, install PawnIO \
                 again from the link.",
                &[1, 2],
            ),
            _ => (
                "PawnIO reads the CPU's own temperature sensor. Install it from the link, or in a \
                 terminal run the first command, then select Check again.",
                &[0, 2],
            ),
        }
    }

    pub fn update(&mut self, message: HowToMessage, ctx: &mut AppCtx) -> Task<HowToMessage> {
        match message {
            HowToMessage::Open => self.open = true,
            HowToMessage::Close => self.open = false,
            HowToMessage::Block(index, message) => {
                let copied = self
                    .blocks
                    .get_mut(index)
                    .and_then(|block| block.update(message));
                if let Some(copied) = copied {
                    ctx.toast(copied.toast());
                    return copied.write();
                }
            }
        }
        Task::none()
    }

    /// `base` with the dialog over it while it is open.
    pub fn view<'a, M: Clone + 'a>(
        &'a self,
        base: Element<'a, M>,
        cause: Option<&CpuTempCause>,
        wrap: fn(HowToMessage) -> M,
        p: Palette,
    ) -> Element<'a, M> {
        if !self.open {
            return base;
        }
        let (prose, steps) = Self::steps(cause);
        let mut body = column![text(prose).size(13).color(p.text_secondary)].spacing(8);
        for &index in steps {
            body = body.push(
                self.blocks[index]
                    .view(p)
                    .map(move |message| wrap(HowToMessage::Block(index, message))),
            );
        }
        let close = wrap(HowToMessage::Close);
        let footer = row![
            space().width(Length::Fill),
            focus_button(p, text("Close").size(13))
                .padding([5, 14])
                .style(p.button(ButtonKind::Ghost))
                .on_press(close.clone()),
        ];
        Modal::new(base, body, close)
            .title(HOW_TO_TITLE)
            .footer(footer)
            .view(p)
    }
}

/// What the Temperatures tab needs from the screen that owns the action state.
pub struct CpuControls<'s, M> {
    pub enable: &'s EnableCpuTemperature,
    pub on_enable: fn(EnableMessage) -> M,
    pub start: &'s StartPawnIo,
    pub on_start: fn(StartMessage) -> M,
    /// Sent when "How to enable" is pressed.
    pub open_how_to: M,
}

/// The temperatures panel plus the buttons that resolve a missing CPU sensor.
pub fn view_with_enable<'a, M: Clone + 'a>(
    temperatures: &[TemperatureReading],
    gpus: &'a [GpuStats],
    capabilities: &ResourceCapabilities,
    check_again: M,
    controls: Option<CpuControls<'_, M>>,
    p: Palette,
) -> Element<'a, M> {
    let sections = TemperatureSections::of(temperatures, capabilities);
    let cpu = match sections.cpu {
        CpuSection::Readings { rows, hint } => {
            let mut body = rows_column(rows, p);
            if let Some(hint) = hint {
                body = body.push(text(hint).size(12).color(p.text_muted));
            }
            body.into()
        }
        CpuSection::Unavailable {
            title,
            detail,
            check_again: recheck,
            cause,
        } => {
            let empty = EmptyState::new(title).description(detail);
            let offered = controls.as_ref().map(|c| {
                CpuActions::of(
                    cause.as_ref(),
                    PawnIoSetup::bundled().is_some(),
                    c.start.still_stopped(),
                )
            });
            match (controls, offered) {
                (Some(controls), Some(actions)) if actions.any() => empty
                    .action(resolve_actions(&controls, actions, check_again, p))
                    .view(p),
                _ if recheck => empty
                    .action_button(CHECK_AGAIN_LABEL, ButtonKind::Ghost, check_again)
                    .view(p),
                _ => empty.view(p),
            }
        }
    };

    let gpu: Element<'a, M> = if gpus.is_empty() && sections.gpu.is_empty() {
        EmptyState::new("No GPU detected").view(p)
    } else {
        let adapters = gpus.iter().map(|g| {
            let value: Element<'a, M> = match g.temperature_c {
                Some(c) => text(format_celsius(c)).size(13).color(p.text).into(),
                None => Badge::new("Unknown").tone(Tone::Neutral).view(p),
            };
            reading_row(text(g.name.as_str()).size(13).color(p.text).into(), value)
        });
        let sensors = sections.gpu.into_iter().map(|(label, value)| {
            reading_row(
                text(label).size(13).color(p.text).into(),
                text(value).size(13).color(p.text).into(),
            )
        });
        column(adapters.chain(sensors)).spacing(4).into()
    };

    let top = row![
        Panel::new(cpu)
            .title("CPU / motherboard")
            .width(Length::FillPortion(1))
            .view(p),
        Panel::new(gpu)
            .title("GPU")
            .width(Length::FillPortion(1))
            .view(p),
    ]
    .spacing(16);
    let mut extra = Vec::new();
    for (title, rows) in [("Drives", sections.drives), ("Battery", sections.battery)] {
        if !rows.is_empty() {
            extra.push(
                Panel::new(rows_column(rows, p))
                    .title(title)
                    .width(Length::FillPortion(1))
                    .view(p),
            );
        }
    }
    if extra.is_empty() {
        return top.into();
    }
    // Keeps a lone Drives or Battery panel the same width as the panels above.
    let single = extra.len() == 1;
    let mut lower = row(extra).spacing(16);
    if single {
        lower = lower.push(space().width(Length::FillPortion(1)));
    }
    column![top, lower].spacing(16).into()
}

/// The buttons under the CPU panel's explanation and the line below them.
fn resolve_actions<'a, M: Clone + 'a>(
    controls: &CpuControls<'_, M>,
    actions: CpuActions,
    check_again: M,
    p: Palette,
) -> Element<'a, M> {
    let installing = controls.enable.phase() == &EnablePhase::Installing;
    let starting = matches!(
        controls.start.phase(),
        StartPhase::Starting | StartPhase::Started(_)
    );
    let mut buttons = row![].spacing(8);
    if actions.enable {
        buttons = buttons.push(action_button(
            p,
            ENABLE_LABEL,
            ButtonKind::Primary,
            (!installing).then(|| (controls.on_enable)(EnableMessage::Start)),
        ));
    }
    if actions.start {
        buttons = buttons.push(action_button(
            p,
            START_LABEL,
            ButtonKind::Primary,
            (!starting).then(|| (controls.on_start)(StartMessage::Start)),
        ));
    }
    if actions.repair {
        buttons = buttons.push(action_button(
            p,
            REPAIR_LABEL,
            ButtonKind::Primary,
            (!installing).then(|| (controls.on_enable)(EnableMessage::Start)),
        ));
    }
    if actions.how_to {
        buttons = buttons.push(action_button(
            p,
            HOW_TO_LABEL,
            ButtonKind::Primary,
            Some(controls.open_how_to.clone()),
        ));
    }
    buttons = buttons.push(action_button(
        p,
        CHECK_AGAIN_LABEL,
        ButtonKind::Ghost,
        Some(check_again),
    ));
    let status = resolve_status(controls, actions);
    column![buttons, text(status).size(12).color(p.text_muted)]
        .spacing(8)
        .align_x(Alignment::Center)
        .into()
}

/// The line under the buttons: what the install or start in progress reports, else what the
/// offered action does.
fn resolve_status<M>(controls: &CpuControls<'_, M>, actions: CpuActions) -> String {
    if controls.enable.phase() != &EnablePhase::Idle {
        return controls.enable.status().to_owned();
    }
    if let Some(status) = controls.start.status() {
        return status.to_owned();
    }
    if actions.start {
        START_HELP.to_owned()
    } else if actions.enable {
        ENABLE_HELP.to_owned()
    } else {
        String::new()
    }
}

fn rows_column<'a, M: 'a>(rows: Vec<(String, String)>, p: Palette) -> iced::widget::Column<'a, M> {
    column(rows.into_iter().map(|(label, value)| {
        reading_row(
            text(label).size(13).color(p.text).into(),
            text(value).size(13).color(p.text).into(),
        )
    }))
    .spacing(4)
}

fn reading_row<'a, M: 'a>(label: Element<'a, M>, value: Element<'a, M>) -> Element<'a, M> {
    row![label, space().width(Length::Fill), value]
        .spacing(12)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ZONE_REASON: &str = "No usable thermal zone";

    fn caps() -> ResourceCapabilities {
        ResourceCapabilities::default()
    }

    fn reading(label: &str, celsius: f64) -> TemperatureReading {
        kinded(label, celsius, TemperatureKind::Other)
    }

    fn kinded(label: &str, celsius: f64, kind: TemperatureKind) -> TemperatureReading {
        TemperatureReading {
            label: label.into(),
            celsius,
            kind,
        }
    }

    fn cpu_of(temperatures: &[TemperatureReading], c: &ResourceCapabilities) -> CpuSection {
        TemperatureSections::of(temperatures, c).cpu
    }

    fn has_forbidden_wording(text: &str) -> bool {
        let lower = text.to_lowercase();
        ["pawn", "driver", "elevated agent"]
            .iter()
            .any(|w| lower.contains(w))
    }

    #[test]
    fn zone_readings_carry_the_approximation_hint() {
        let mut c = caps();
        c.temperatures_available = true;
        assert_eq!(
            cpu_of(&[reading("Thermal zone (board)", 41.0)], &c),
            CpuSection::Readings {
                rows: vec![("Thermal zone (board)".into(), "41\u{b0}C".into())],
                hint: Some(ZONE_HINT),
            }
        );
    }

    #[test]
    fn other_readings_have_no_hint_and_hide_the_reason() {
        let mut c = caps();
        c.temperatures_available = true;
        c.cpu_temps_requires = Some(ZONE_REASON.into());
        assert_eq!(
            cpu_of(&[reading("Package", 55.2)], &c),
            CpuSection::Readings {
                rows: vec![("Package".into(), "55\u{b0}C".into())],
                hint: None,
            }
        );
    }

    #[test]
    fn unavailable_with_a_reason_explains_it_without_driver_wording() {
        let mut c = caps();
        c.cpu_temps_requires = Some(ZONE_REASON.into());
        let CpuSection::Unavailable { title, detail, .. } = cpu_of(&[], &c) else {
            panic!("expected the unavailable panel");
        };
        assert_eq!(title, NO_SENSOR_TITLE);
        assert!(detail.contains(ZONE_REASON) && detail.contains(NO_SENSOR_DETAIL));
        assert!(!has_forbidden_wording(title) && !has_forbidden_wording(&detail));
    }

    #[test]
    fn a_virtual_machine_reason_is_shown_alone_without_a_check_again_action() {
        let reason = "This PC is a virtual machine (QEMU); virtual machines do not pass the \
                      host's temperature sensors through";
        let mut c = caps();
        c.temperatures_available = true;
        c.cpu_temps_requires = Some(reason.into());
        let sections =
            TemperatureSections::of(&[kinded("ssd", 35.0, TemperatureKind::Storage)], &c);
        assert_eq!(
            sections.cpu,
            CpuSection::Unavailable {
                title: VIRTUAL_MACHINE_TITLE,
                detail: reason.into(),
                check_again: false,
                cause: None,
            }
        );
        assert_eq!(sections.drives.len(), 1);
    }

    #[test]
    fn a_firmware_reason_keeps_the_check_again_action() {
        let mut c = caps();
        c.cpu_temps_requires = Some(ZONE_REASON.into());
        let CpuSection::Unavailable { check_again, .. } = cpu_of(&[], &c) else {
            panic!("expected the unavailable panel");
        };
        assert!(check_again);
    }

    #[test]
    fn unavailable_without_a_reason_uses_the_plain_explanation() {
        for available in [false, true] {
            let mut c = caps();
            c.temperatures_available = available;
            assert_eq!(
                cpu_of(&[], &c),
                CpuSection::Unavailable {
                    title: NO_SENSOR_TITLE,
                    detail: NO_SENSOR_DETAIL.into(),
                    check_again: true,
                    cause: None,
                }
            );
        }
    }

    #[test]
    fn readings_are_bucketed_by_kind() {
        let mut c = caps();
        c.temperatures_available = true;
        let sections = TemperatureSections::of(
            &[
                kinded("cpu", 50.0, TemperatureKind::Cpu),
                kinded("board", 40.0, TemperatureKind::Board),
                kinded("legacy", 41.0, TemperatureKind::Other),
                kinded("gpu", 60.0, TemperatureKind::Gpu),
                kinded("ssd", 35.0, TemperatureKind::Storage),
                kinded("pack", 30.0, TemperatureKind::Battery),
            ],
            &c,
        );
        let CpuSection::Readings { rows, .. } = sections.cpu else {
            panic!("expected CPU readings");
        };
        let labels: Vec<_> = rows.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(labels, ["cpu", "board", "legacy"]);
        assert_eq!(sections.gpu, vec![("gpu".to_string(), "60\u{b0}C".into())]);
        assert_eq!(
            sections.drives,
            vec![("ssd".to_string(), "35\u{b0}C".into())]
        );
        assert_eq!(
            sections.battery,
            vec![("pack".to_string(), "30\u{b0}C".into())]
        );
    }

    #[test]
    fn only_drive_readings_leave_the_cpu_panel_empty_with_its_reason() {
        let mut c = caps();
        c.temperatures_available = true;
        c.cpu_temps_requires = Some(ZONE_REASON.into());
        let sections =
            TemperatureSections::of(&[kinded("ssd", 35.0, TemperatureKind::Storage)], &c);
        let CpuSection::Unavailable { title, detail, .. } = sections.cpu else {
            panic!("expected the unavailable panel");
        };
        assert_eq!(title, NO_SENSOR_TITLE);
        assert!(detail.contains(ZONE_REASON));
        assert_eq!(sections.drives.len(), 1);
        assert!(sections.gpu.is_empty() && sections.battery.is_empty());
    }

    #[test]
    fn reason_is_hidden_once_a_cpu_or_board_reading_exists() {
        let mut c = caps();
        c.temperatures_available = true;
        c.cpu_temps_requires = Some(ZONE_REASON.into());
        let sections = TemperatureSections::of(
            &[
                kinded("ssd", 35.0, TemperatureKind::Storage),
                kinded("board", 40.0, TemperatureKind::Board),
            ],
            &c,
        );
        assert!(matches!(sections.cpu, CpuSection::Readings { .. }));
    }

    fn cause_caps(cause: &CpuTempCause) -> ResourceCapabilities {
        let mut c = caps();
        c.cpu_temps_requires = Some(cause.reason());
        c
    }

    fn pawnio_missing() -> ResourceCapabilities {
        cause_caps(&CpuTempCause::PawnioMissing)
    }

    fn stopped(exit_code: Option<u32>) -> CpuTempCause {
        CpuTempCause::DriverNotRunning { exit_code }
    }

    fn cause_of_panel(c: &ResourceCapabilities) -> Option<CpuTempCause> {
        match cpu_of(&[], c) {
            CpuSection::Unavailable { cause, .. } => cause,
            CpuSection::Readings { .. } => panic!("expected the unavailable panel"),
        }
    }

    #[test]
    fn every_cause_gets_its_own_line_above_the_generic_detail() {
        let causes = [
            CpuTempCause::PawnioMissing,
            CpuTempCause::AgentNotPrivileged,
            CpuTempCause::ModuleMissing,
            CpuTempCause::ModuleMismatch,
            CpuTempCause::UnsupportedCpu,
            CpuTempCause::KernelSigningUntrusted,
            stopped(Some(1077)),
            CpuTempCause::DeviceError {
                step: "module load".into(),
            },
        ];
        for cause in causes {
            let CpuSection::Unavailable {
                title,
                detail,
                check_again,
                cause: parsed,
            } = cpu_of(
                &[kinded("ssd", 35.0, TemperatureKind::Storage)],
                &cause_caps(&cause),
            )
            else {
                panic!("expected the unavailable panel");
            };
            assert_eq!(title, NO_SENSOR_TITLE);
            assert_eq!(detail, format!("{}\n{NO_SENSOR_DETAIL}", cause.describe()));
            assert!(check_again);
            assert_eq!(parsed, Some(cause));
        }
    }

    #[test]
    fn a_cause_is_found_despite_trailing_whitespace() {
        let mut c = pawnio_missing();
        c.cpu_temps_requires = c.cpu_temps_requires.map(|reason| format!("{reason}  \n"));
        assert_eq!(cause_of_panel(&c), Some(CpuTempCause::PawnioMissing));
    }

    #[test]
    fn the_stopped_driver_line_shows_the_service_exit_code() {
        let CpuSection::Unavailable { detail, .. } = cpu_of(&[], &cause_caps(&stopped(Some(1077))))
        else {
            panic!("expected the unavailable panel");
        };
        assert!(detail.contains("never started"), "{detail}");
        let CpuSection::Unavailable { detail, .. } = cpu_of(&[], &cause_caps(&stopped(Some(1066))))
        else {
            panic!("expected the unavailable panel");
        };
        assert!(detail.contains("1066"), "{detail}");
    }

    #[test]
    fn a_cause_never_shows_once_a_cpu_reading_exists() {
        let mut c = pawnio_missing();
        c.temperatures_available = true;
        assert!(matches!(
            cpu_of(&[kinded("CPU package", 50.0, TemperatureKind::Cpu)], &c),
            CpuSection::Readings { .. }
        ));
        assert!(matches!(
            cpu_of(&[kinded("board", 40.0, TemperatureKind::Board)], &c),
            CpuSection::Readings { .. }
        ));
    }

    #[test]
    fn a_virtual_machine_reason_has_no_cause_or_action() {
        let c = {
            let mut c = caps();
            c.cpu_temps_requires = Some(
                "This PC is a virtual machine (QEMU); virtual machines do not pass the host's \
                 temperature sensors through"
                    .into(),
            );
            c
        };
        assert_eq!(cause_of_panel(&c), None);
    }

    #[test]
    fn an_untagged_reason_has_no_cause() {
        let mut c = caps();
        c.cpu_temps_requires = Some(ZONE_REASON.into());
        assert_eq!(cause_of_panel(&c), None);
        assert_eq!(cause_of_panel(&caps()), None);
    }

    #[test]
    fn actions_follow_the_cause_and_the_bundled_installer() {
        let none = CpuActions::default();
        // Missing PawnIO: install when bundled, else show the manual steps.
        let missing = Some(&CpuTempCause::PawnioMissing);
        assert_eq!(
            CpuActions::of(missing, true, false),
            CpuActions {
                enable: true,
                ..none
            }
        );
        assert_eq!(
            CpuActions::of(missing, false, false),
            CpuActions {
                how_to: true,
                ..none
            }
        );
        // Stopped driver: Start always, Repair only after a start failed and when bundled.
        let cause = stopped(Some(1077));
        let driver = Some(&cause);
        assert_eq!(
            CpuActions::of(driver, true, false),
            CpuActions {
                start: true,
                ..none
            }
        );
        assert_eq!(
            CpuActions::of(driver, true, true),
            CpuActions {
                start: true,
                repair: true,
                ..none
            }
        );
        assert_eq!(
            CpuActions::of(driver, false, true),
            CpuActions {
                start: true,
                how_to: true,
                ..none
            }
        );
        // Every other cause only explains; an install is never offered for an installed PawnIO.
        for cause in [
            CpuTempCause::AgentNotPrivileged,
            CpuTempCause::ModuleMissing,
            CpuTempCause::ModuleMismatch,
            CpuTempCause::UnsupportedCpu,
            CpuTempCause::KernelSigningUntrusted,
            CpuTempCause::DeviceError {
                step: "open".into(),
            },
        ] {
            for bundled in [true, false] {
                assert_eq!(
                    CpuActions::of(Some(&cause), bundled, true),
                    none,
                    "{cause:?}"
                );
            }
        }
        assert_eq!(CpuActions::of(None, true, true), none);
    }

    #[test]
    #[cfg(windows)]
    fn start_runs_sc_exe_by_absolute_path_hidden() {
        let launch = StartPawnIo::launch();
        assert!(launch.program().is_absolute());
        assert!(launch.program().ends_with(r"System32\sc.exe"));
        assert_eq!(launch.parameters(), "start PawnIO");
        assert!(!launch.visible());
    }

    #[test]
    fn start_succeeds_on_exit_codes_0_and_1056_only() {
        assert_eq!(StartPawnIo::outcome_of(0), Ok(()));
        assert_eq!(StartPawnIo::outcome_of(1056), Ok(()));
        assert!(StartPawnIo::outcome_of(1058).unwrap_err().contains("1058"));
    }

    #[test]
    fn a_start_waits_for_the_agent_then_offers_repair_when_the_driver_stays_stopped() {
        let t0 = Instant::now();
        let mut state = StartPawnIo::default();
        let _ = state.update(StartMessage::Start, t0);
        assert_eq!(state.status(), Some(START_STARTING));
        let _ = state.update(StartMessage::Finished(Ok(())), t0);
        assert_eq!(state.status(), Some(START_WAITING));

        let cause = stopped(Some(1077));
        state.on_report(Some(&cause), t0 + Duration::from_secs(2));
        assert_eq!(state.phase(), &StartPhase::Started(t0));
        assert!(!state.still_stopped());

        state.on_report(Some(&cause), t0 + START_SETTLE);
        assert!(state.still_stopped());
        assert_eq!(state.status(), Some(REPAIR_HELP));
    }

    #[test]
    fn a_driver_that_comes_up_ends_the_start() {
        let t0 = Instant::now();
        let mut state = StartPawnIo::default();
        let _ = state.update(StartMessage::Finished(Ok(())), t0);
        state.on_report(None, t0 + Duration::from_secs(3));
        assert_eq!(state.phase(), &StartPhase::Idle);
        assert_eq!(state.status(), None);
    }

    #[test]
    fn a_failed_start_keeps_its_message_while_the_driver_stays_stopped() {
        let t0 = Instant::now();
        let mut state = StartPawnIo::default();
        let _ = state.update(StartMessage::Finished(Err(START_DECLINED.into())), t0);
        state.on_report(Some(&stopped(None)), t0);
        assert_eq!(state.status(), Some(START_DECLINED));
        assert!(!state.still_stopped());
    }

    #[test]
    fn setup_exit_codes_0_and_3010_succeed() {
        assert_eq!(SetupOutcome::from_exit_code(0), Ok(SetupOutcome::Installed));
        assert_eq!(
            SetupOutcome::from_exit_code(3010),
            Ok(SetupOutcome::RestartRequired)
        );
        let failed = SetupOutcome::from_exit_code(1603).unwrap_err();
        assert!(failed.contains("1603"), "{failed}");
    }

    #[test]
    fn the_setup_runs_hidden_and_silent() {
        let setup = PawnIoSetup {
            path: PathBuf::from(r"C:\Program Files\Arcane Uplink\pawnio\PawnIO_setup.exe"),
        };
        let launch = setup.launch();
        assert_eq!(launch.program(), setup.path.as_path());
        assert_eq!(launch.parameters(), "-install -silent");
        assert!(!launch.visible());
    }

    #[test]
    fn enabling_without_a_bundled_setup_explains_it() {
        let mut state = EnableCpuTemperature::default();
        let _ = state.update_with(EnableMessage::Start, || None);
        assert_eq!(
            state.phase(),
            &EnablePhase::Failed(ENABLE_MISSING_SETUP.into())
        );
    }

    #[test]
    fn a_declined_prompt_keeps_the_action_available_with_a_message() {
        let mut state = EnableCpuTemperature::default();
        let _ = state.update_with(EnableMessage::Finished(Err(ENABLE_DECLINED.into())), || {
            None
        });
        assert_eq!(state.status(), ENABLE_DECLINED);
        assert_ne!(state.phase(), &EnablePhase::Installing);
    }

    #[test]
    fn a_finished_install_reports_its_outcome() {
        let mut state = EnableCpuTemperature::default();
        assert_eq!(state.status(), ENABLE_HELP);
        let _ = state.update_with(
            EnableMessage::Finished(Ok(SetupOutcome::RestartRequired)),
            || None,
        );
        assert_eq!(state.status(), ENABLE_RESTART);
        let _ = state.update_with(EnableMessage::Finished(Ok(SetupOutcome::Installed)), || {
            None
        });
        assert_eq!(state.status(), ENABLE_INSTALLED);
    }

    #[derive(Debug, Clone)]
    enum ScreenMessage {
        CheckAgain,
        Enable(EnableMessage),
        Start(StartMessage),
        HowTo,
    }

    #[test]
    fn the_panel_builds_for_every_action_state() {
        let enable = EnableCpuTemperature::default();
        let start = StartPawnIo::default();
        let causes = [
            CpuTempCause::PawnioMissing,
            stopped(Some(1077)),
            CpuTempCause::ModuleMismatch,
        ];
        for cause in causes {
            let c = cause_caps(&cause);
            let _: Element<'_, ScreenMessage> = view_with_enable(
                &[],
                &[],
                &c,
                ScreenMessage::CheckAgain,
                Some(CpuControls {
                    enable: &enable,
                    on_enable: ScreenMessage::Enable,
                    start: &start,
                    on_start: ScreenMessage::Start,
                    open_how_to: ScreenMessage::HowTo,
                }),
                Palette::default(),
            );
            let _: Element<'_, ScreenMessage> = view_with_enable(
                &[],
                &[],
                &c,
                ScreenMessage::CheckAgain,
                None,
                Palette::default(),
            );
        }
        let enable: fn(EnableMessage) -> ScreenMessage = ScreenMessage::Enable;
        let start: fn(StartMessage) -> ScreenMessage = ScreenMessage::Start;
        assert!(matches!(
            enable(EnableMessage::Start),
            ScreenMessage::Enable(EnableMessage::Start)
        ));
        assert!(matches!(
            start(StartMessage::Start),
            ScreenMessage::Start(StartMessage::Start)
        ));
    }

    #[test]
    fn celsius_rounds_to_whole_degrees() {
        assert_eq!(format_celsius(62.4), "62\u{b0}C");
        assert_eq!(format_celsius(62.5), "63\u{b0}C");
    }
}
