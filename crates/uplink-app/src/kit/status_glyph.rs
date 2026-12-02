//! Small status dot with an optional label.

use std::time::Duration;

use iced::widget::{container, row, space, text};
use iced::{Alignment, Element};

use super::badge::Tone;
use super::spinner::{loop_phase, pulse_level};
use crate::motion::MotionClock;
use crate::theme::color::with_alpha;
use crate::theme::Palette;

#[derive(Debug, Clone)]
pub struct StatusGlyph {
    tone: Tone,
    label: Option<String>,
    pulse: Option<f32>,
}

impl StatusGlyph {
    const PERIOD: Duration = Duration::from_millis(1600);

    pub fn new(tone: Tone) -> Self {
        Self {
            tone,
            label: None,
            pulse: None,
        }
    }

    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Pulses to show an actively changing state; steady under reduced motion.
    pub fn pulse(mut self, clock: &MotionClock) -> Self {
        self.pulse = Some(if clock.reduced() {
            1.0
        } else {
            pulse_level(loop_phase(clock, Self::PERIOD))
        });
        self
    }

    pub fn view<'a, M: 'a>(self, p: Palette) -> Element<'a, M> {
        let color = self.tone.color(&p);
        let alpha = self.pulse.map_or(1.0, |level| 0.35 + 0.65 * level);
        let dot =
            container(space().width(9).height(9)).style(p.fill(with_alpha(color, alpha), 4.5));
        match self.label {
            Some(label) => row![dot, text(label).size(13).color(p.text)]
                .spacing(8)
                .align_y(Alignment::Center)
                .into(),
            None => dot.into(),
        }
    }
}
