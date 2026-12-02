//! Temperatures tab: CPU and motherboard sensors, and per-GPU readings.

use iced::widget::{button, column, row, space, text};
use iced::{Element, Length};
use uplink_proto::resources::{GpuStats, ResourceCapabilities, TemperatureReading};

use crate::kit::badge::{Badge, Tone};
use crate::kit::empty_state::EmptyState;
use crate::kit::panel::Panel;
use crate::theme::{ButtonKind, Palette};

/// What the CPU / motherboard panel shows.
#[derive(Debug, Clone, PartialEq)]
pub enum CpuSection {
    Readings(Vec<(String, String)>),
    /// Sensors need an extra component; `action_url` is where the user can get it.
    Requires {
        reason: String,
        action_url: Option<String>,
    },
    Unavailable,
}

impl CpuSection {
    pub fn of(temperatures: &[TemperatureReading], capabilities: &ResourceCapabilities) -> Self {
        if capabilities.temperatures_available && !temperatures.is_empty() {
            return Self::Readings(
                temperatures
                    .iter()
                    .map(|t| (t.label.clone(), format_celsius(t.celsius)))
                    .collect(),
            );
        }
        match &capabilities.cpu_temps_requires {
            Some(reason) => Self::Requires {
                reason: reason.clone(),
                action_url: capabilities
                    .cpu_temps_action_url
                    .clone()
                    .filter(|url| is_openable(url)),
            },
            None => Self::Unavailable,
        }
    }
}

/// Only web links the agent hands over are ever opened.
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
    open_url: fn(String) -> M,
    p: Palette,
) -> Element<'a, M> {
    let cpu = match CpuSection::of(temperatures, capabilities) {
        CpuSection::Readings(readings) => {
            let rows = readings.into_iter().map(|(label, value)| {
                reading_row(
                    text(label).size(13).color(p.text).into(),
                    text(value).size(13).color(p.text).into(),
                )
            });
            column(rows).spacing(4).into()
        }
        CpuSection::Requires { reason, action_url } => {
            let mut empty = EmptyState::new("CPU temperatures require an additional component")
                .description(reason);
            if let Some(url) = action_url {
                empty = empty.action(
                    button(text("Get PawnIO").size(13))
                        .padding([6, 12])
                        .style(p.button(ButtonKind::Primary))
                        .on_press(open_url(url)),
                );
            }
            empty.view(p)
        }
        CpuSection::Unavailable => {
            EmptyState::new("CPU temperatures are not available on this system").view(p)
        }
    };

    let gpu: Element<'a, M> = if gpus.is_empty() {
        EmptyState::new("No GPU detected").view(p)
    } else {
        let rows = gpus.iter().map(|g| {
            let value: Element<'a, M> = match g.temperature_c {
                Some(c) => text(format_celsius(c)).size(13).color(p.text).into(),
                None => Badge::new("unknown").tone(Tone::Neutral).view(p),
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

    fn caps() -> ResourceCapabilities {
        ResourceCapabilities::default()
    }

    fn reading(label: &str, celsius: f64) -> TemperatureReading {
        TemperatureReading {
            label: label.into(),
            celsius,
        }
    }

    #[test]
    fn requirement_offers_the_action_link() {
        let mut c = caps();
        c.cpu_temps_requires = Some("PawnIO is not installed".into());
        c.cpu_temps_action_url = Some("https://pawnio.eu/".into());
        assert_eq!(
            CpuSection::of(&[], &c),
            CpuSection::Requires {
                reason: "PawnIO is not installed".into(),
                action_url: Some("https://pawnio.eu/".into()),
            }
        );
    }

    #[test]
    fn no_requirement_is_shown_once_readings_exist() {
        let mut c = caps();
        c.temperatures_available = true;
        c.cpu_temps_requires = Some("PawnIO is not installed".into());
        assert_eq!(
            CpuSection::of(&[reading("Package", 55.2)], &c),
            CpuSection::Readings(vec![("Package".into(), "55\u{b0}C".into())])
        );
    }

    #[test]
    fn plain_unavailable_message_without_a_requirement() {
        assert_eq!(CpuSection::of(&[], &caps()), CpuSection::Unavailable);
        let mut c = caps();
        c.temperatures_available = true;
        assert_eq!(CpuSection::of(&[], &c), CpuSection::Unavailable);
    }

    #[test]
    fn non_web_action_urls_are_dropped() {
        let mut c = caps();
        c.cpu_temps_requires = Some("x".into());
        c.cpu_temps_action_url = Some("file:///c:/windows/system32/calc.exe".into());
        assert_eq!(
            CpuSection::of(&[], &c),
            CpuSection::Requires {
                reason: "x".into(),
                action_url: None
            }
        );
    }

    #[test]
    fn celsius_rounds_to_whole_degrees() {
        assert_eq!(format_celsius(62.4), "62\u{b0}C");
        assert_eq!(format_celsius(62.5), "63\u{b0}C");
    }
}
