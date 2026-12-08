//! Temperatures tab: CPU and motherboard, GPU, drive and battery sensors, plus the "Enable CPU
//! temperature" action that installs PawnIO on Windows PCs without a CPU sensor.

use std::path::PathBuf;
use std::sync::OnceLock;

use iced::widget::{column, row, space, text};
use iced::{Alignment, Element, Length, Task};
use uplink_proto::resources::{
    GpuStats, ResourceCapabilities, TemperatureKind, TemperatureReading,
};

use crate::kit::badge::{Badge, Tone};
use crate::kit::empty_state::EmptyState;
use crate::kit::form::action_button;
use crate::kit::panel::Panel;
use crate::platform::elevation::{ElevatedLaunch, Elevation, ElevationError};
use crate::theme::{ButtonKind, Palette};

const CHECK_AGAIN_LABEL: &str = "Check again";
const ZONE_LABEL_PREFIX: &str = "Thermal zone";
const ZONE_HINT: &str = "Approximate board temperature, not the CPU die temperature";
const NO_SENSOR_TITLE: &str = "No usable temperature sensor reported by this PC";
const NO_SENSOR_DETAIL: &str = "Windows reads the thermal zones the firmware reports.\nMany desktop boards do not report a CPU temperature.";
/// Start of the reason the agent sends on a virtual machine.
const VIRTUAL_MACHINE_REASON_PREFIX: &str = "This PC is a virtual machine";
const VIRTUAL_MACHINE_TITLE: &str = "No CPU temperature sensor in a virtual machine";
/// End of the reason the agent sends when PawnIO is all the CPU package sensor is missing.
const PAWNIO_MISSING_SUFFIX: &str = "; the CPU package sensor needs PawnIO, which is not installed";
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
/// The PawnIO installer the Arcane Uplink installer bundles next to the app.
const PAWNIO_SETUP: [&str; 2] = ["pawnio", "PawnIO_setup.exe"];
/// Exit code PawnIO's installer returns in silent mode when Windows needs a restart.
const ERROR_SUCCESS_REBOOT_REQUIRED: u32 = 3010;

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
        /// True when installing PawnIO would add the CPU package temperature.
        enable: bool,
    },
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
                        enable: false,
                    }
                }
                Some(reason) if !reason.is_empty() => {
                    let base = reason.strip_suffix(PAWNIO_MISSING_SUFFIX);
                    CpuSection::Unavailable {
                        title: NO_SENSOR_TITLE,
                        detail: format!("{}\n{NO_SENSOR_DETAIL}", base.unwrap_or(reason)),
                        check_again: true,
                        enable: base.is_some(),
                    }
                }
                _ => CpuSection::Unavailable {
                    title: NO_SENSOR_TITLE,
                    detail: NO_SENSOR_DETAIL.to_string(),
                    check_again: true,
                    enable: false,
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

/// The enable action and its message mapping, as the screen that owns the state passes it.
pub type EnableAction<'s, M> = (&'s EnableCpuTemperature, fn(EnableMessage) -> M);

/// The temperatures panel plus the "Enable CPU temperature" action, shown only when the agent reports that
/// PawnIO is missing and this installation bundles its installer.
pub fn view_with_enable<'a, M: Clone + 'a>(
    temperatures: &[TemperatureReading],
    gpus: &'a [GpuStats],
    capabilities: &ResourceCapabilities,
    check_again: M,
    enable: Option<EnableAction<'_, M>>,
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
            enable: offered,
        } => {
            let empty = EmptyState::new(title).description(detail);
            match enable.filter(|_| offered && PawnIoSetup::bundled().is_some()) {
                Some((state, map)) => empty
                    .action(enable_actions(state, map, check_again, p))
                    .view(p),
                None if recheck => empty
                    .action_button(CHECK_AGAIN_LABEL, ButtonKind::Ghost, check_again)
                    .view(p),
                None => empty.view(p),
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

fn enable_actions<'a, M: Clone + 'a>(
    state: &EnableCpuTemperature,
    map: fn(EnableMessage) -> M,
    check_again: M,
    p: Palette,
) -> Element<'a, M> {
    let installing = state.phase() == &EnablePhase::Installing;
    let buttons = row![
        action_button(
            p,
            ENABLE_LABEL,
            ButtonKind::Primary,
            (!installing).then(|| map(EnableMessage::Start)),
        ),
        action_button(p, CHECK_AGAIN_LABEL, ButtonKind::Ghost, Some(check_again)),
    ]
    .spacing(8);
    column![
        buttons,
        text(state.status().to_owned()).size(12).color(p.text_muted)
    ]
    .spacing(8)
    .align_x(Alignment::Center)
    .into()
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
                enable: false,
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
                    enable: false,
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

    fn pawnio_missing() -> ResourceCapabilities {
        let mut c = caps();
        c.cpu_temps_requires = Some(format!("{ZONE_REASON}{PAWNIO_MISSING_SUFFIX}"));
        c
    }

    fn enable_of(temperatures: &[TemperatureReading], c: &ResourceCapabilities) -> bool {
        matches!(
            cpu_of(temperatures, c),
            CpuSection::Unavailable { enable: true, .. }
        )
    }

    #[test]
    fn the_enable_action_shows_when_only_pawnio_is_missing() {
        let c = pawnio_missing();
        let CpuSection::Unavailable {
            title,
            detail,
            check_again,
            enable,
        } = cpu_of(&[kinded("ssd", 35.0, TemperatureKind::Storage)], &c)
        else {
            panic!("expected the unavailable panel");
        };
        assert!(enable && check_again);
        assert_eq!(title, NO_SENSOR_TITLE);
        assert_eq!(detail, format!("{ZONE_REASON}\n{NO_SENSOR_DETAIL}"));
        assert!(!has_forbidden_wording(title) && !has_forbidden_wording(&detail));
    }

    #[test]
    fn the_enable_action_hides_once_a_cpu_reading_exists() {
        let mut c = pawnio_missing();
        c.temperatures_available = true;
        assert!(!enable_of(
            &[kinded("CPU package", 50.0, TemperatureKind::Cpu)],
            &c
        ));
        assert!(!enable_of(
            &[kinded("board", 40.0, TemperatureKind::Board)],
            &c
        ));
    }

    #[test]
    fn the_enable_action_never_shows_in_a_virtual_machine() {
        let mut c = caps();
        c.cpu_temps_requires = Some(format!(
            "This PC is a virtual machine (QEMU); virtual machines do not pass the host's \
             temperature sensors through{PAWNIO_MISSING_SUFFIX}"
        ));
        assert!(!enable_of(&[], &c));
    }

    #[test]
    fn the_enable_action_needs_the_pawnio_missing_reason() {
        let mut c = caps();
        c.cpu_temps_requires = Some(ZONE_REASON.into());
        assert!(!enable_of(&[], &c));
        assert!(!enable_of(&[], &caps()));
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
    }

    #[test]
    fn the_panel_builds_with_the_enable_action_wired() {
        let state = EnableCpuTemperature::default();
        let c = pawnio_missing();
        let _: Element<'_, ScreenMessage> = view_with_enable(
            &[],
            &[],
            &c,
            ScreenMessage::CheckAgain,
            Some((&state, ScreenMessage::Enable)),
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
        let map: fn(EnableMessage) -> ScreenMessage = ScreenMessage::Enable;
        assert!(matches!(
            map(EnableMessage::Start),
            ScreenMessage::Enable(EnableMessage::Start)
        ));
    }

    #[test]
    fn celsius_rounds_to_whole_degrees() {
        assert_eq!(format_celsius(62.4), "62\u{b0}C");
        assert_eq!(format_celsius(62.5), "63\u{b0}C");
    }
}
