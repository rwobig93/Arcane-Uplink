//! Small status pill, plus the [`Tone`] vocabulary shared by every status-aware component.

use iced::alignment::Horizontal;
use iced::widget::{container, text};
use iced::{Background, Border, Color, Element, Length, Theme};

use crate::theme::color::with_alpha;
use crate::theme::Palette;

/// Semantic colour role; resolved against the live palette so theme fades carry through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tone {
    #[default]
    Neutral,
    Success,
    Warning,
    Danger,
    Info,
}

impl Tone {
    pub const ALL: [Self; 5] = [
        Self::Neutral,
        Self::Success,
        Self::Warning,
        Self::Danger,
        Self::Info,
    ];

    pub fn color(self, p: &Palette) -> Color {
        match self {
            Self::Neutral => p.text_secondary,
            Self::Success => p.success,
            Self::Warning => p.warning,
            Self::Danger => p.danger,
            Self::Info => p.info,
        }
    }

    /// Colour for emphasised readouts; neutral keeps the primary text colour.
    pub fn value_color(self, p: &Palette) -> Color {
        match self {
            Self::Neutral => p.text,
            other => other.color(p),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Badge {
    label: String,
    tone: Tone,
}

impl Badge {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            tone: Tone::Neutral,
        }
    }

    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }

    pub fn view<'a, M: 'a>(self, p: Palette) -> Element<'a, M> {
        self.build(p, Length::Shrink)
    }

    /// Pill of exactly `width` with a centred label, so a column of badges aligns.
    pub fn view_fixed<'a, M: 'a>(self, p: Palette, width: f32) -> Element<'a, M> {
        self.build(p, Length::Fixed(width))
    }

    fn build<'a, M: 'a>(self, p: Palette, width: Length) -> Element<'a, M> {
        let color = self.tone.color(&p);
        container(text(self.label).size(11).color(color))
            .width(width)
            .align_x(Horizontal::Center)
            .padding([2, 8])
            .style(move |_: &Theme| container::Style {
                background: Some(Background::Color(with_alpha(color, 0.14))),
                border: Border {
                    color: with_alpha(color, 0.55),
                    width: 1.0,
                    radius: 10.0.into(),
                },
                ..Default::default()
            })
            .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tones_resolve_from_the_palette() {
        let p = Palette::default();
        assert_eq!(Tone::Success.color(&p), p.success);
        assert_eq!(Tone::Neutral.color(&p), p.text_secondary);
        assert_eq!(Tone::Neutral.value_color(&p), p.text);
        assert_eq!(Tone::Danger.value_color(&p), p.danger);
    }

    #[test]
    fn fixed_badges_share_the_requested_width() {
        for tone in Tone::ALL {
            let el: Element<'_, ()> = Badge::new(format!("{tone:?}"))
                .tone(tone)
                .view_fixed(Palette::default(), 88.0);
            assert_eq!(el.as_widget().size().width, Length::Fixed(88.0));
        }
    }
}
