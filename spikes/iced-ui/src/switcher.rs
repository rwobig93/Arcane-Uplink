use std::time::Instant;

use iced::widget::{button, row, space, text};
use iced::{Alignment, Element, Length};

use crate::anim::{Tween, TRANSITION};
use crate::palette::{NeonPalette, Preset};

/// Active accent preset plus the cross-fade between the previous and current palette.
#[derive(Debug, Clone)]
pub struct ThemeState {
    preset: Preset,
    from: NeonPalette,
    mix: Tween,
}

impl ThemeState {
    pub fn new(preset: Preset) -> Self {
        Self {
            preset,
            from: NeonPalette::preset(preset),
            mix: Tween::new(1.0, TRANSITION),
        }
    }

    pub fn preset(&self) -> Preset {
        self.preset
    }

    pub fn select(&mut self, preset: Preset, now: Instant) {
        if preset == self.preset {
            return;
        }
        self.from = self.palette(now);
        self.preset = preset;
        self.mix.restart(0.0, 1.0, now);
    }

    /// Palette to render at `now`, interpolated while a preset change is in flight.
    pub fn palette(&self, now: Instant) -> NeonPalette {
        self.from
            .lerp(&NeonPalette::preset(self.preset), self.mix.value(now))
    }

    pub fn is_animating(&self, now: Instant) -> bool {
        self.mix.is_animating(now)
    }

    /// One swatch button per preset, the active one ringed and glowing.
    pub fn view<'a, M: Clone + 'a>(
        &self,
        now: Instant,
        on_select: impl Fn(Preset) -> M,
    ) -> Element<'a, M> {
        let p = self.palette(now);
        let mut swatches = row![text("Accent").size(13).color(p.text_dim), space().width(6)]
            .spacing(6)
            .align_y(Alignment::Center);
        for preset in Preset::ALL {
            let color = NeonPalette::preset(preset).accent;
            swatches = swatches.push(
                button(space().width(18).height(18))
                    .padding(2)
                    .width(Length::Shrink)
                    .on_press(on_select(preset))
                    .style(p.swatch(color, preset == self.preset)),
            );
        }
        swatches.into()
    }
}
