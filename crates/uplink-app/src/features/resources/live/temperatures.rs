//! Temperatures tab: CPU and motherboard, GPU, drive and battery sensors.

use iced::widget::{column, row, space, text};
use iced::{Element, Length};
use uplink_proto::resources::{
    GpuStats, ResourceCapabilities, TemperatureKind, TemperatureReading,
};

use crate::kit::badge::{Badge, Tone};
use crate::kit::empty_state::EmptyState;
use crate::kit::panel::Panel;
use crate::theme::{ButtonKind, Palette};

const CHECK_AGAIN_LABEL: &str = "Check again";
const ZONE_LABEL_PREFIX: &str = "Thermal zone";
const ZONE_HINT: &str = "Approximate board temperature, not the CPU die temperature";
const NO_SENSOR_TITLE: &str = "No usable temperature sensor reported by this PC";
const NO_SENSOR_DETAIL: &str = "Windows reads the thermal zones the firmware reports.\nMany desktop boards do not report a CPU temperature.";
/// Start of the reason the agent sends on a virtual machine.
const VIRTUAL_MACHINE_REASON_PREFIX: &str = "This PC is a virtual machine";
const VIRTUAL_MACHINE_TITLE: &str = "No CPU temperature sensor in a virtual machine";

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
                    }
                }
                Some(reason) if !reason.is_empty() => CpuSection::Unavailable {
                    title: NO_SENSOR_TITLE,
                    detail: format!("{reason}\n{NO_SENSOR_DETAIL}"),
                    check_again: true,
                },
                _ => CpuSection::Unavailable {
                    title: NO_SENSOR_TITLE,
                    detail: NO_SENSOR_DETAIL.to_string(),
                    check_again: true,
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

pub fn view<'a, M: Clone + 'a>(
    temperatures: &[TemperatureReading],
    gpus: &'a [GpuStats],
    capabilities: &ResourceCapabilities,
    check_again: M,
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
        } => {
            let empty = EmptyState::new(title).description(detail);
            if recheck {
                empty
                    .action_button(CHECK_AGAIN_LABEL, ButtonKind::Ghost, check_again)
                    .view(p)
            } else {
                empty.view(p)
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

    #[test]
    fn celsius_rounds_to_whole_degrees() {
        assert_eq!(format_celsius(62.4), "62\u{b0}C");
        assert_eq!(format_celsius(62.5), "63\u{b0}C");
    }
}
