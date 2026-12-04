//! Temperatures tab: CPU and motherboard sensors, and per-GPU readings.

use iced::widget::{column, row, space, text};
use iced::{Element, Length};
use uplink_proto::resources::{GpuStats, ResourceCapabilities, TemperatureReading};

use crate::kit::badge::{Badge, Tone};
use crate::kit::empty_state::EmptyState;
use crate::kit::panel::Panel;
use crate::theme::Palette;

const ZONE_LABEL_PREFIX: &str = "Thermal zone";
const ZONE_HINT: &str = "Approximate board temperature, not the CPU die temperature";
const NO_SENSOR_TITLE: &str = "No usable temperature sensor reported by this PC";
const NO_SENSOR_DETAIL: &str = "Windows reads the thermal zones the firmware reports.\nMany desktop boards do not report a CPU temperature.";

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
    },
}

impl CpuSection {
    pub fn of(temperatures: &[TemperatureReading], capabilities: &ResourceCapabilities) -> Self {
        if capabilities.temperatures_available && !temperatures.is_empty() {
            let hint = temperatures
                .iter()
                .any(|t| t.label.starts_with(ZONE_LABEL_PREFIX))
                .then_some(ZONE_HINT);
            return Self::Readings {
                rows: temperatures
                    .iter()
                    .map(|t| (t.label.clone(), format_celsius(t.celsius)))
                    .collect(),
                hint,
            };
        }
        let detail = match capabilities.cpu_temps_requires.as_deref() {
            Some(reason) if !reason.trim().is_empty() => format!("{reason}\n{NO_SENSOR_DETAIL}"),
            _ => NO_SENSOR_DETAIL.to_string(),
        };
        Self::Unavailable {
            title: NO_SENSOR_TITLE,
            detail,
        }
    }
}

/// Only web links are ever opened.
pub fn is_openable(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

pub fn format_celsius(celsius: f64) -> String {
    format!("{}\u{b0}C", celsius.round() as i64)
}

pub fn view<'a, M: Clone + 'a>(
    temperatures: &[TemperatureReading],
    gpus: &'a [GpuStats],
    capabilities: &ResourceCapabilities,
    _open_url: fn(String) -> M,
    p: Palette,
) -> Element<'a, M> {
    let cpu = match CpuSection::of(temperatures, capabilities) {
        CpuSection::Readings { rows, hint } => {
            let lines = rows.into_iter().map(|(label, value)| {
                reading_row(
                    text(label).size(13).color(p.text).into(),
                    text(value).size(13).color(p.text).into(),
                )
            });
            let mut body = column(lines).spacing(4);
            if let Some(hint) = hint {
                body = body.push(text(hint).size(12).color(p.text_muted));
            }
            body.into()
        }
        CpuSection::Unavailable { title, detail } => {
            EmptyState::new(title).description(detail).view(p)
        }
    };

    let gpu: Element<'a, M> = if gpus.is_empty() {
        EmptyState::new("No GPU detected").view(p)
    } else {
        let rows = gpus.iter().map(|g| {
            let value: Element<'a, M> = match g.temperature_c {
                Some(c) => text(format_celsius(c)).size(13).color(p.text).into(),
                None => Badge::new("Unknown").tone(Tone::Neutral).view(p),
            };
            reading_row(text(g.name.as_str()).size(13).color(p.text).into(), value)
        });
        column(rows).spacing(4).into()
    };

    row![
        Panel::new(cpu)
            .title("CPU / motherboard")
            .width(Length::FillPortion(1))
            .view(p),
        Panel::new(gpu)
            .title("GPU")
            .width(Length::FillPortion(1))
            .view(p),
    ]
    .spacing(16)
    .into()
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
        TemperatureReading {
            label: label.into(),
            celsius,
        }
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
            CpuSection::of(&[reading("Thermal zone (board)", 41.0)], &c),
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
            CpuSection::of(&[reading("Package", 55.2)], &c),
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
        let CpuSection::Unavailable { title, detail } = CpuSection::of(&[], &c) else {
            panic!("expected the unavailable panel");
        };
        assert_eq!(title, NO_SENSOR_TITLE);
        assert!(detail.contains(ZONE_REASON) && detail.contains(NO_SENSOR_DETAIL));
        assert!(!has_forbidden_wording(title) && !has_forbidden_wording(&detail));
    }

    #[test]
    fn unavailable_without_a_reason_uses_the_plain_explanation() {
        for available in [false, true] {
            let mut c = caps();
            c.temperatures_available = available;
            assert_eq!(
                CpuSection::of(&[], &c),
                CpuSection::Unavailable {
                    title: NO_SENSOR_TITLE,
                    detail: NO_SENSOR_DETAIL.into(),
                }
            );
        }
    }

    #[test]
    fn celsius_rounds_to_whole_degrees() {
        assert_eq!(format_celsius(62.4), "62\u{b0}C");
        assert_eq!(format_celsius(62.5), "63\u{b0}C");
    }
}
