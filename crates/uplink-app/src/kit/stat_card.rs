//! A single labelled metric readout.

use iced::widget::{column, row, text};
use iced::{Alignment, Element, Length};

use super::badge::Tone;
use super::panel::Panel;
use super::skeleton::Skeleton;
use crate::motion::MotionClock;
use crate::theme::Palette;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrendDirection {
    Up,
    Down,
    Flat,
}

impl TrendDirection {
    pub fn glyph(self) -> &'static str {
        match self {
            Self::Up => "\u{2191}",
            Self::Down => "\u{2193}",
            Self::Flat => "\u{2192}",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Trend {
    pub direction: TrendDirection,
    pub label: Option<String>,
}

#[derive(Debug, Clone)]
pub struct StatCard {
    label: String,
    value: Option<String>,
    unit: Option<String>,
    detail: Option<String>,
    trend: Option<Trend>,
    tone: Tone,
    loading: bool,
    glow: bool,
    intensity: f32,
}

impl StatCard {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: None,
            unit: None,
            detail: None,
            trend: None,
            tone: Tone::Neutral,
            loading: false,
            glow: false,
            intensity: 1.0,
        }
    }

    pub fn value(mut self, value: impl Into<String>) -> Self {
        self.value = Some(value.into());
        self
    }

    pub fn unit(mut self, unit: impl Into<String>) -> Self {
        self.unit = Some(unit.into());
        self
    }

    /// Secondary line beneath the value, e.g. used and total behind a percentage.
    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn trend(mut self, direction: TrendDirection, label: Option<String>) -> Self {
        self.trend = Some(Trend { direction, label });
        self
    }

    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }

    pub fn loading(mut self, loading: bool) -> Self {
        self.loading = loading;
        self
    }

    pub fn glow(mut self, glow: bool) -> Self {
        self.glow = glow;
        self
    }

    pub fn intensity(mut self, intensity: f32) -> Self {
        self.intensity = intensity;
        self
    }

    /// Text shown for the value; a dash stands in while nothing has arrived.
    pub fn value_text(&self) -> &str {
        self.value.as_deref().unwrap_or("-")
    }

    pub fn view<'a, M: 'a>(self, p: Palette, clock: &MotionClock) -> Element<'a, M> {
        let value_color = self.tone.value_color(&p);
        let mut body =
            column![text(self.label.clone()).size(12).color(p.text_secondary)].spacing(4);
        if self.loading {
            body = body.push(Skeleton::block(Length::Fill, 28.0).view(p, clock));
        } else {
            let mut line = row![text(self.value_text().to_owned())
                .size(26)
                .color(value_color)]
            .spacing(4)
            .align_y(Alignment::End);
            if let Some(unit) = &self.unit {
                line = line.push(text(unit.clone()).size(13).color(p.text_secondary));
            }
            body = body.push(line);
            if let Some(detail) = &self.detail {
                body = body.push(text(detail.clone()).size(12).color(p.text_muted));
            }
            if let Some(trend) = &self.trend {
                let tone = match trend.direction {
                    TrendDirection::Up => Tone::Success,
                    TrendDirection::Down => Tone::Danger,
                    TrendDirection::Flat => Tone::Neutral,
                };
                let label = match &trend.label {
                    Some(label) => format!("{} {label}", trend.direction.glyph()),
                    None => trend.direction.glyph().to_owned(),
                };
                body = body.push(text(label).size(12).color(tone.color(&p)));
            }
        }
        let mut panel = Panel::new(body).intensity(self.intensity);
        if self.glow {
            panel = panel.glow(if self.tone == Tone::Neutral {
                p.glow
            } else {
                self.tone.color(&p)
            });
        }
        panel.view(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_value_shows_a_dash() {
        assert_eq!(StatCard::new("CPU").value_text(), "-");
        assert_eq!(StatCard::new("CPU").value("42").value_text(), "42");
    }
}
