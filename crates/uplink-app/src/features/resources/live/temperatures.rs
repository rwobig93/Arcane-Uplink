//! Temperatures tab: CPU and motherboard, GPU, drive and battery sensors, plus the one action
//! that brings back the CPU package sensor on Windows PCs without one, chosen by the agent's
//! diagnosis of PawnIO: install, repair, turn on or restart its device, start a legacy driver,
//! or show the manual steps.

use iced::widget::{column, row, space, text};
use iced::{Alignment, Element, Length, Task};
use uplink_core::SafeUrl;
use uplink_host::shell_actions::ShellActions;
use uplink_proto::resources::{
    CpuSensorRemedy, CpuSensorState, CpuSensorStatus, CpuTempCause, GpuStats, ResourceCapabilities,
    TemperatureKind, TemperatureReading,
};

use super::cpu_sensor_details::{CpuSensorDetails, DetailsMessage};
use super::cpu_sensor_repair::{
    is_valid_instance_id, CheckPhase, CpuSensorRepair, RemedyAction, RepairMessage,
};
use crate::format::time::format_time_of_day_local;
use crate::kit::badge::{Badge, Tone};
use crate::kit::command_block::{self, CommandBlock};
use crate::kit::empty_state::EmptyState;
use crate::kit::focus_button::focus_button;
use crate::kit::form::action_button;
use crate::kit::modal::{self, Modal};
use crate::kit::panel::Panel;
use crate::kit::toast::ToastOptions;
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
const SENSOR_WORKING: &str =
    "The CPU package sensor is working. The first reading appears in a moment.";
const HOW_TO_LABEL: &str = "How to enable";
const HOW_TO_TITLE: &str = "Enable the CPU temperature";
const DRIVER_BLOCKED_GUIDANCE: &str = "Arcane Uplink does not ask you to turn off Windows \
     security features, so the CPU temperature stays unavailable on this PC.";
const ACCESS_DENIED_GUIDANCE: &str = "The Arcane Uplink service could not open PawnIO. Make sure \
     the Arcane Uplink service is installed and running.";
const RESTART_GUIDANCE: &str = "Restart Windows to finish the PawnIO change.";

const WINGET_COMMAND: &str = "winget install namazso.PawnIO";
const SC_START_COMMAND: &str = "sc.exe start PawnIO";
const PAWNIO_URL: &str = "https://pawnio.eu";
const OPEN_URL_LABEL: &str = "Open pawnio.eu";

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
        /// The agent's structured status, when it sends one.
        status: Option<Box<CpuSensorStatus>>,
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
            Self::unavailable(capabilities)
        };
        Self {
            cpu,
            gpu: format_rows(&rows_of(|k| k == TemperatureKind::Gpu)),
            drives: format_rows(&rows_of(|k| k == TemperatureKind::Storage)),
            battery: format_rows(&rows_of(|k| k == TemperatureKind::Battery)),
        }
    }

    /// The CPU panel without a CPU or board reading: the agent's structured status first, its
    /// tagged reason text second.
    fn unavailable(capabilities: &ResourceCapabilities) -> CpuSection {
        let status = capabilities.cpu_sensor.clone();
        let reason = capabilities
            .cpu_temps_requires
            .as_deref()
            .map(str::trim)
            .filter(|reason| !reason.is_empty());
        let says_virtual_machine = reason
            .into_iter()
            .chain(status.as_ref().map(|s| s.detail.as_str()))
            .any(|text| text.starts_with(VIRTUAL_MACHINE_REASON_PREFIX));
        if says_virtual_machine {
            return CpuSection::Unavailable {
                title: VIRTUAL_MACHINE_TITLE,
                detail: reason
                    .map(str::to_owned)
                    .or_else(|| status.as_ref().map(|s| s.detail.clone()))
                    .unwrap_or_default(),
                check_again: false,
                cause: None,
                status: None,
            };
        }
        if status
            .as_ref()
            .is_some_and(|s| s.state == CpuSensorState::Reading)
        {
            return CpuSection::Unavailable {
                title: NO_SENSOR_TITLE,
                detail: SENSOR_WORKING.to_string(),
                check_again: false,
                cause: None,
                status: status.map(Box::new),
            };
        }
        let cause = status
            .as_ref()
            .and_then(CpuSensorStatus::cause)
            .or_else(|| reason.and_then(|r| CpuTempCause::parse(r).map(|(cause, _)| cause)));
        let line = cause
            .as_ref()
            .map(CpuTempCause::describe)
            .or_else(|| {
                status
                    .as_ref()
                    .map(|s| s.detail.clone())
                    .filter(|detail| !detail.is_empty())
            })
            .or_else(|| reason.map(str::to_owned));
        CpuSection::Unavailable {
            title: NO_SENSOR_TITLE,
            detail: match line {
                Some(line) => format!("{line}\n{NO_SENSOR_DETAIL}"),
                None => NO_SENSOR_DETAIL.to_string(),
            },
            check_again: true,
            cause,
            status: status.map(Box::new),
        }
    }
}

pub fn format_celsius(celsius: f64) -> String {
    format!("{}\u{b0}C", celsius.round() as i64)
}

/// The sentence that stands in for a button when nothing the app can run fixes the cause.
fn guidance(cause: Option<&CpuTempCause>, remedy: Option<&CpuSensorRemedy>) -> Option<String> {
    match (cause, remedy) {
        (_, Some(CpuSensorRemedy::RestartWindows)) => Some(RESTART_GUIDANCE.to_owned()),
        (Some(CpuTempCause::DriverBlocked { code }), _) => Some(format!(
            "Windows blocked the PawnIO driver (code {code}). {DRIVER_BLOCKED_GUIDANCE}"
        )),
        (Some(CpuTempCause::AccessDenied), _) => Some(ACCESS_DENIED_GUIDANCE.to_owned()),
        _ => None,
    }
}

/// The manual steps for a remedy: a sentence and the commands to copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManualSteps {
    prose: &'static str,
    commands: Vec<String>,
}

impl ManualSteps {
    /// `None` for remedies with nothing to type, and for a device id that is not PawnIO's.
    pub fn of(remedy: &CpuSensorRemedy) -> Option<Self> {
        let device = |verb: &str, id: &str| {
            is_valid_instance_id(id).then(|| vec![format!("pnputil /{verb}-device \"{id}\"")])
        };
        let (prose, commands) = match remedy {
            CpuSensorRemedy::InstallPawnIo | CpuSensorRemedy::RepairPawnIo => (
                "PawnIO reads the CPU's own temperature sensor. Install or repair it from the \
                 link, or in a terminal run the command, then select Check again.",
                vec![WINGET_COMMAND.to_owned()],
            ),
            CpuSensorRemedy::EnableDevice { instance_id } => (
                "PawnIO's device is turned off. In a PowerShell window opened as administrator, \
                 run the command, then select Check again.",
                device("enable", instance_id)?,
            ),
            CpuSensorRemedy::RestartDevice { instance_id } => (
                "PawnIO's device needs a restart. In a PowerShell window opened as administrator, \
                 run the command, then select Check again.",
                device("restart", instance_id)?,
            ),
            CpuSensorRemedy::StartDriver => (
                "PawnIO is installed but its driver is not running. In a PowerShell window opened \
                 as administrator, run the command. If it does not help, install PawnIO again \
                 from the link.",
                vec![SC_START_COMMAND.to_owned()],
            ),
            CpuSensorRemedy::RestartWindows | CpuSensorRemedy::ReinstallArcaneUplink => {
                return None
            }
        };
        Some(Self { prose, commands })
    }
}

#[derive(Debug, Clone)]
pub enum HowToMessage {
    Open,
    Close,
    Block(usize, command_block::Message),
    OpenUrl,
}

/// The "How to enable" dialog: the manual steps for the remedy, as copyable commands.
#[derive(Debug, Default)]
pub struct HowToEnable {
    open: bool,
    steps: Option<ManualSteps>,
    blocks: Vec<CommandBlock>,
}

impl HowToEnable {
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// `remedy` is the one the panel offers when the dialog opens.
    pub fn update(
        &mut self,
        message: HowToMessage,
        remedy: Option<&CpuSensorRemedy>,
        ctx: &mut AppCtx,
    ) -> Task<HowToMessage> {
        match message {
            HowToMessage::Open => {
                self.steps = remedy.and_then(ManualSteps::of);
                self.blocks = self
                    .steps
                    .iter()
                    .flat_map(|steps| steps.commands.iter().cloned().map(CommandBlock::new))
                    .collect();
                self.open = self.steps.is_some();
            }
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
            HowToMessage::OpenUrl => {
                let opened = SafeUrl::parse(PAWNIO_URL, false)
                    .map_err(|error| error.to_string())
                    .and_then(|url| {
                        ShellActions::open_url(&url)
                            .map_err(|error| crate::copy::shell_action_failed(&error))
                    });
                if let Err(error) = opened {
                    tracing::warn!(%error, "could not open the PawnIO link");
                    ctx.toast(ToastOptions::error(error).title("Could not open the link"));
                }
            }
        }
        Task::none()
    }

    /// The dialog while it is open.
    pub fn dialog<'a, M: Clone + 'a>(
        &'a self,
        wrap: fn(HowToMessage) -> M,
        p: Palette,
    ) -> Option<Element<'a, M>> {
        let steps = self.steps.as_ref().filter(|_| self.open)?;
        let mut body = column![text(steps.prose).size(13).color(p.text_secondary)].spacing(8);
        for (index, block) in self.blocks.iter().enumerate() {
            body = body.push(
                block
                    .view(p)
                    .map(move |message| wrap(HowToMessage::Block(index, message))),
            );
        }
        let close = wrap(HowToMessage::Close);
        let footer = row![
            focus_button(p, text(OPEN_URL_LABEL).size(13))
                .padding([5, 14])
                .style(p.button(ButtonKind::Ghost))
                .on_press(wrap(HowToMessage::OpenUrl)),
            space().width(Length::Fill),
            focus_button(p, text("Close").size(13))
                .padding([5, 14])
                .style(p.button(ButtonKind::Ghost))
                .on_press(close.clone()),
        ];
        Some(
            Modal::new(modal::blank(), body, close)
                .title(HOW_TO_TITLE)
                .footer(footer)
                .view(p),
        )
    }

    #[cfg(test)]
    pub fn open_test_dialog(&mut self) -> HowToMessage {
        self.steps = Some(ManualSteps {
            prose: "",
            commands: Vec::new(),
        });
        self.open = true;
        HowToMessage::Close
    }
}

/// What the Temperatures tab needs from the screen that owns the action state.
pub struct CpuControls<'s, M> {
    pub repair: &'s CpuSensorRepair,
    pub on_repair: fn(RepairMessage) -> M,
    pub check: &'s CheckPhase,
    pub details: &'s CpuSensorDetails,
    pub on_details: fn(DetailsMessage) -> M,
    /// Sent when "How to enable" is pressed.
    pub open_how_to: M,
}

/// The temperatures panel plus the buttons that resolve a missing CPU sensor.
pub fn view_with_enable<'a, M: Clone + 'a>(
    temperatures: &[TemperatureReading],
    gpus: &'a [GpuStats],
    capabilities: &ResourceCapabilities,
    check_again: M,
    controls: Option<CpuControls<'a, M>>,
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
            status,
        } => {
            let empty = EmptyState::new(title).description(detail);
            match controls {
                Some(controls) if recheck => empty
                    .action(resolve_actions(
                        &controls,
                        cause.as_ref(),
                        status.as_deref(),
                        check_again,
                        p,
                    ))
                    .view(p),
                None if recheck => empty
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

/// The buttons under the CPU panel's explanation and the lines below them.
fn resolve_actions<'a, M: Clone + 'a>(
    controls: &CpuControls<'a, M>,
    cause: Option<&CpuTempCause>,
    status: Option<&CpuSensorStatus>,
    check_again: M,
    p: Palette,
) -> Element<'a, M> {
    let remedy = status.and_then(|status| controls.repair.remedy_for(status));
    let (action, refusal) = match remedy.as_ref().map(RemedyAction::of) {
        Some(Ok(action)) => (action, None),
        Some(Err(refusal)) => (None, Some(refusal)),
        None => (None, None),
    };
    let has_steps = remedy
        .as_ref()
        .is_some_and(|r| ManualSteps::of(r).is_some());

    let mut buttons = row![].spacing(8);
    if let Some(action) = &action {
        buttons = buttons.push(action_button(
            p,
            action.label(),
            ButtonKind::Primary,
            (!controls.repair.busy()).then(|| (controls.on_repair)(RepairMessage::Run)),
        ));
    }
    if has_steps {
        let kind = if action.is_some() {
            ButtonKind::Ghost
        } else {
            ButtonKind::Primary
        };
        buttons = buttons.push(action_button(
            p,
            HOW_TO_LABEL,
            kind,
            Some(controls.open_how_to.clone()),
        ));
    }
    buttons = buttons.push(action_button(
        p,
        CHECK_AGAIN_LABEL,
        ButtonKind::Ghost,
        (!controls.check.checking()).then_some(check_again),
    ));

    let note = |content: String, failed: bool| {
        text(content)
            .size(12)
            .color(if failed { p.danger } else { p.text_muted })
    };
    let repair_line = controls.repair.line(status);
    let mut lines = column![].spacing(4).align_x(Alignment::Center);
    if let Some(sentence) = guidance(cause, remedy.as_ref()) {
        lines = lines.push(note(sentence, false));
    }
    if let Some(refusal) = refusal {
        lines = lines.push(note(refusal.clone(), true));
    }
    match (&repair_line, &action) {
        (Some((line, failed)), _) => lines = lines.push(note(line.clone(), *failed)),
        (None, Some(action)) => lines = lines.push(note(action.help().to_owned(), false)),
        (None, None) => {}
    }
    if let Some((line, failed)) = controls.check.line(format_time_of_day_local) {
        lines = lines.push(note(line, failed));
    }

    let mut content = column![buttons, lines]
        .spacing(8)
        .align_x(Alignment::Center);
    if let Some(details) = status.and_then(|s| controls.details.view(s, controls.on_details, p)) {
        content = content.push(details);
    }
    content.into()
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
    const ID: &str = r"ROOT\PAWNIO\0000";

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
                status: None,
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
                    status: None,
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

    fn cause_of_panel(c: &ResourceCapabilities) -> Option<CpuTempCause> {
        match cpu_of(&[], c) {
            CpuSection::Unavailable { cause, .. } => cause,
            CpuSection::Readings { .. } => panic!("expected the unavailable panel"),
        }
    }

    fn status_of(cause: &CpuTempCause, remedy: Option<&CpuSensorRemedy>) -> CpuSensorStatus {
        CpuSensorStatus {
            state: CpuSensorState::Waiting,
            cause: Some(cause.tag()),
            remedy: remedy.map(CpuSensorRemedy::tag),
            detail: cause.describe(),
            ..CpuSensorStatus::default()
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
            CpuTempCause::DriverNotRunning {
                exit_code: Some(1077),
            },
            CpuTempCause::DeviceError {
                step: "module load".into(),
                code: Some(2),
            },
            CpuTempCause::DeviceMissing,
            CpuTempCause::DeviceDisabled,
            CpuTempCause::DeviceProblem { code: 10 },
            CpuTempCause::DriverBlocked { code: 48 },
            CpuTempCause::RestartPending,
            CpuTempCause::AccessDenied,
            CpuTempCause::DriverOutdated {
                version: "1.0.0".into(),
            },
        ];
        for cause in causes {
            for caps in [cause_caps(&cause), {
                let mut c = caps();
                c.cpu_sensor = Some(status_of(&cause, None));
                c
            }] {
                let CpuSection::Unavailable {
                    title,
                    detail,
                    check_again,
                    cause: parsed,
                    ..
                } = cpu_of(&[kinded("ssd", 35.0, TemperatureKind::Storage)], &caps)
                else {
                    panic!("expected the unavailable panel");
                };
                assert_eq!(title, NO_SENSOR_TITLE);
                assert_eq!(detail, format!("{}\n{NO_SENSOR_DETAIL}", cause.describe()));
                assert!(check_again);
                assert_eq!(parsed, Some(cause.clone()));
            }
        }
    }

    #[test]
    fn a_status_with_an_unknown_cause_shows_its_own_detail() {
        let mut c = caps();
        c.cpu_sensor = Some(CpuSensorStatus {
            cause: Some("from_the_future".into()),
            detail: "Something new is wrong.".into(),
            ..CpuSensorStatus::default()
        });
        let CpuSection::Unavailable { detail, cause, .. } = cpu_of(&[], &c) else {
            panic!("expected the unavailable panel");
        };
        assert_eq!(cause, None);
        assert!(detail.starts_with("Something new is wrong."));
    }

    #[test]
    fn a_reading_status_without_a_reading_yet_says_the_sensor_works() {
        let mut c = caps();
        c.cpu_temps_requires = Some(CpuTempCause::DeviceMissing.reason());
        c.cpu_sensor = Some(CpuSensorStatus {
            state: CpuSensorState::Reading,
            ..CpuSensorStatus::default()
        });
        let CpuSection::Unavailable {
            detail,
            check_again,
            cause,
            ..
        } = cpu_of(&[], &c)
        else {
            panic!("expected the unavailable panel");
        };
        assert_eq!(detail, SENSOR_WORKING);
        assert!(!check_again && cause.is_none());
    }

    #[test]
    fn a_virtual_machine_status_hides_the_actions() {
        let mut c = caps();
        c.cpu_sensor = Some(CpuSensorStatus {
            detail: "This PC is a virtual machine; its host does not pass CPU sensors through."
                .into(),
            ..CpuSensorStatus::default()
        });
        let CpuSection::Unavailable {
            title, check_again, ..
        } = cpu_of(&[], &c)
        else {
            panic!("expected the unavailable panel");
        };
        assert_eq!(title, VIRTUAL_MACHINE_TITLE);
        assert!(!check_again);
    }

    #[test]
    fn a_cause_is_found_despite_trailing_whitespace() {
        let mut c = pawnio_missing();
        c.cpu_temps_requires = c.cpu_temps_requires.map(|reason| format!("{reason}  \n"));
        assert_eq!(cause_of_panel(&c), Some(CpuTempCause::PawnioMissing));
    }

    #[test]
    fn the_stopped_driver_line_shows_the_service_exit_code() {
        let stopped = |exit_code| CpuTempCause::DriverNotRunning { exit_code };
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
    fn guidance_covers_the_causes_no_button_fixes() {
        let blocked = guidance(Some(&CpuTempCause::DriverBlocked { code: 48 }), None).unwrap();
        assert!(blocked.starts_with("Windows blocked the PawnIO driver (code 48)."));
        assert!(blocked.contains("does not ask you to turn off Windows security features"));
        let denied = guidance(Some(&CpuTempCause::AccessDenied), None).unwrap();
        assert!(denied.contains("service is installed and running"));
        assert_eq!(
            guidance(
                Some(&CpuTempCause::RestartPending),
                Some(&CpuSensorRemedy::RestartWindows)
            )
            .as_deref(),
            Some(RESTART_GUIDANCE)
        );
        assert_eq!(guidance(Some(&CpuTempCause::DeviceMissing), None), None);
        assert_eq!(guidance(None, None), None);
    }

    #[test]
    fn manual_steps_follow_the_remedy_and_only_carry_pawnio_device_ids() {
        let commands = |remedy: &CpuSensorRemedy| ManualSteps::of(remedy).map(|s| s.commands);
        assert_eq!(
            commands(&CpuSensorRemedy::InstallPawnIo),
            Some(vec![WINGET_COMMAND.to_owned()])
        );
        assert_eq!(
            commands(&CpuSensorRemedy::RepairPawnIo),
            Some(vec![WINGET_COMMAND.to_owned()])
        );
        assert_eq!(
            commands(&CpuSensorRemedy::EnableDevice {
                instance_id: ID.into()
            }),
            Some(vec![format!("pnputil /enable-device \"{ID}\"")])
        );
        assert_eq!(
            commands(&CpuSensorRemedy::RestartDevice {
                instance_id: ID.into()
            }),
            Some(vec![format!("pnputil /restart-device \"{ID}\"")])
        );
        assert_eq!(
            commands(&CpuSensorRemedy::StartDriver),
            Some(vec![SC_START_COMMAND.to_owned()])
        );
        assert_eq!(
            commands(&CpuSensorRemedy::EnableDevice {
                instance_id: r#"ROOT\X\0000" /x"#.into()
            }),
            None
        );
        assert_eq!(commands(&CpuSensorRemedy::RestartWindows), None);
        assert_eq!(commands(&CpuSensorRemedy::ReinstallArcaneUplink), None);
    }

    #[derive(Debug, Clone)]
    #[allow(dead_code)]
    enum ScreenMessage {
        CheckAgain,
        Repair(RepairMessage),
        Details(DetailsMessage),
        HowTo,
    }

    #[test]
    fn the_panel_builds_for_every_cause_and_action_state() {
        let repair = CpuSensorRepair::default();
        let check = CheckPhase::default();
        let details = CpuSensorDetails::default();
        let id = |instance_id: &str| instance_id.to_string();
        let cases = [
            (
                CpuTempCause::PawnioMissing,
                Some(CpuSensorRemedy::InstallPawnIo),
            ),
            (
                CpuTempCause::DeviceMissing,
                Some(CpuSensorRemedy::RepairPawnIo),
            ),
            (
                CpuTempCause::DeviceDisabled,
                Some(CpuSensorRemedy::EnableDevice {
                    instance_id: id(ID),
                }),
            ),
            (
                CpuTempCause::DeviceProblem { code: 10 },
                Some(CpuSensorRemedy::RestartDevice {
                    instance_id: id(r#"bad" id"#),
                }),
            ),
            (
                CpuTempCause::DriverNotRunning { exit_code: None },
                Some(CpuSensorRemedy::StartDriver),
            ),
            (
                CpuTempCause::RestartPending,
                Some(CpuSensorRemedy::RestartWindows),
            ),
            (CpuTempCause::DriverBlocked { code: 48 }, None),
            (CpuTempCause::ModuleMismatch, None),
        ];
        for (cause, remedy) in cases {
            let mut c = caps();
            c.cpu_temps_requires = Some(cause.reason());
            c.cpu_sensor = Some(status_of(&cause, remedy.as_ref()));
            let _: Element<'_, ScreenMessage> = view_with_enable(
                &[],
                &[],
                &c,
                ScreenMessage::CheckAgain,
                Some(CpuControls {
                    repair: &repair,
                    on_repair: ScreenMessage::Repair,
                    check: &check,
                    details: &details,
                    on_details: ScreenMessage::Details,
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
    }

    #[test]
    fn celsius_rounds_to_whole_degrees() {
        assert_eq!(format_celsius(62.4), "62\u{b0}C");
        assert_eq!(format_celsius(62.5), "63\u{b0}C");
    }
}
