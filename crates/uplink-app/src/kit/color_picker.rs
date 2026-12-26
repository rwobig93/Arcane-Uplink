//! Kit component: an inline colour picker with quick-pick swatches, hue/saturation/value
//! sliders, a `#rrggbb` field, a preview chip and an optional Reset.
//!
//! The owner keeps a [`ColorPickerState`], maps [`ColorPickerEvent`]s into its own message and
//! feeds them back through [`ColorPickerState::update`], which reports what changed. Colours are
//! opaque: there is no alpha control and the field takes `#rrggbb` only.

use std::rc::Rc;

use iced::widget::{column, container, row, space, text, text_input, Row};
use iced::{Alignment, Color, Element, Length, Theme};

use crate::kit::focus_button::focus_button;
use crate::kit::slider::focus_slider;
use crate::kit::tooltip::Tooltip;
use crate::theme::color::{parse_opaque_hex, to_hex};
use crate::theme::hsv::{Channel, Hsv};
use crate::theme::{ButtonKind, Palette};

const SWATCH_SIZE: f32 = 22.0;
const SWATCH_RADIUS: f32 = 6.0;
const SLIDER_WIDTH: f32 = 140.0;
const CHANNELS: [Channel; 3] = [Channel::Hue, Channel::Saturation, Channel::Value];

/// What the picker's controls send.
#[derive(Debug, Clone, PartialEq)]
pub enum ColorPickerEvent {
    /// The hex field's text.
    Hex(String),
    /// A slider moved.
    Channel(Channel, f32),
    /// A slider was let go.
    Released,
    /// A quick-pick swatch was pressed.
    Pick(Color),
    Reset,
}

/// What an event means for the owner.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ColorPickerOutput {
    /// A settled choice: a valid hex, a quick pick or a released slider.
    Changed(Color),
    /// A slider is still being dragged; show it, but there is more to come.
    Dragging(Color),
    Reset,
}

/// The picker's draft: the hex text as typed and the slider position.
#[derive(Debug, Clone, PartialEq)]
pub struct ColorPickerState {
    hex: String,
    hsv: Hsv,
}

impl ColorPickerState {
    pub fn new(color: Color) -> Self {
        let color = opaque(color);
        Self {
            hex: to_hex(color),
            hsv: Hsv::from_color(color),
        }
    }

    pub fn hex(&self) -> &str {
        &self.hex
    }

    /// The colour the sliders show.
    pub fn color(&self) -> Color {
        self.hsv.to_color()
    }

    /// Whether the hex field holds a colour the picker accepts.
    pub fn is_valid(&self) -> bool {
        parse_input(&self.hex).is_some()
    }

    /// Applies one event. An invalid hex keeps the typed text and reports nothing.
    pub fn update(&mut self, event: ColorPickerEvent) -> Option<ColorPickerOutput> {
        match event {
            ColorPickerEvent::Hex(text) => {
                let parsed = parse_input(&text);
                self.hex = text;
                let color = parsed?;
                self.hsv = Hsv::from_color(color);
                Some(ColorPickerOutput::Changed(color))
            }
            ColorPickerEvent::Channel(Channel::Alpha, _) => None,
            ColorPickerEvent::Channel(channel, value) => {
                self.hsv = self.hsv.with(channel, value);
                self.hex = to_hex(self.color());
                Some(ColorPickerOutput::Dragging(self.color()))
            }
            ColorPickerEvent::Released => Some(ColorPickerOutput::Changed(self.color())),
            ColorPickerEvent::Pick(color) => {
                *self = Self::new(color);
                Some(ColorPickerOutput::Changed(self.color()))
            }
            ColorPickerEvent::Reset => Some(ColorPickerOutput::Reset),
        }
    }
}

/// Takes `#rrggbb` or `rrggbb`, ignoring surrounding spaces.
pub fn parse_input(text: &str) -> Option<Color> {
    let text = text.trim();
    if text.starts_with('#') {
        parse_opaque_hex(text)
    } else {
        parse_opaque_hex(&format!("#{text}"))
    }
}

fn opaque(color: Color) -> Color {
    Color { a: 1.0, ..color }
}

fn same_color(a: Color, b: Color) -> bool {
    to_hex(opaque(a)) == to_hex(opaque(b))
}

/// A focusable colour chip, ringed while `selected`; disabled without `on_press`.
pub fn swatch_button<'a, M: Clone + 'a>(
    color: Color,
    selected: bool,
    on_press: Option<M>,
    p: Palette,
) -> Element<'a, M> {
    focus_button(p, space())
        .width(Length::Fixed(SWATCH_SIZE))
        .height(Length::Fixed(SWATCH_SIZE))
        .ring_radius(SWATCH_RADIUS)
        .on_press_maybe(on_press)
        .style(p.swatch(color, selected))
        .into()
}

/// The picker view over a [`ColorPickerState`].
pub struct ColorPicker<'a, M> {
    state: &'a ColorPickerState,
    on_event: Rc<dyn Fn(ColorPickerEvent) -> M + 'a>,
    quick_picks: Vec<(String, Color)>,
    reset: Option<bool>,
}

impl<'a, M: Clone + 'a> ColorPicker<'a, M> {
    pub fn new(state: &'a ColorPickerState, on_event: impl Fn(ColorPickerEvent) -> M + 'a) -> Self {
        Self {
            state,
            on_event: Rc::new(on_event),
            quick_picks: Vec::new(),
            reset: None,
        }
    }

    /// Named colours offered as one-press swatches.
    pub fn quick_picks<L: Into<String>>(
        mut self,
        picks: impl IntoIterator<Item = (L, Color)>,
    ) -> Self {
        self.quick_picks = picks
            .into_iter()
            .map(|(label, color)| (label.into(), color))
            .collect();
        self
    }

    /// Shows a Reset button, enabled when `enabled` (there is a choice to clear).
    pub fn reset(mut self, enabled: bool) -> Self {
        self.reset = Some(enabled);
        self
    }

    pub fn view(self, p: Palette) -> Element<'a, M> {
        let current = parse_input(&self.state.hex);
        let mut content = column![].spacing(8);

        if !self.quick_picks.is_empty() {
            let mut swatches = Row::new().spacing(6).align_y(Alignment::Center);
            for (label, color) in &self.quick_picks {
                let selected = current.is_some_and(|c| same_color(c, *color));
                let chip = swatch_button(
                    *color,
                    selected,
                    Some((self.on_event)(ColorPickerEvent::Pick(*color))),
                    p,
                );
                swatches = swatches.push(Tooltip::new(chip, label.clone()).view(p));
            }
            content = content.push(swatches);
        }

        let mut sliders = Row::new().spacing(14).align_y(Alignment::Center);
        for channel in CHANNELS {
            let on_event = Rc::clone(&self.on_event);
            let step: f32 = if channel == Channel::Hue { 1.0 } else { 0.01 };
            sliders = sliders.push(
                row![
                    text(channel.label()).size(12).color(p.text_secondary),
                    focus_slider(
                        p,
                        0.0..=channel.max(),
                        self.state.hsv.get(channel),
                        move |value| on_event(ColorPickerEvent::Channel(channel, value)),
                    )
                    .on_release((self.on_event)(ColorPickerEvent::Released))
                    .step(step)
                    .width(Length::Fixed(SLIDER_WIDTH)),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            );
        }
        content = content.push(sliders.wrap());

        let valid = current.is_some();
        let preview = container(space())
            .width(Length::Fixed(SWATCH_SIZE * 1.5))
            .height(Length::Fixed(SWATCH_SIZE))
            .style(p.fill(current.unwrap_or(self.state.color()), SWATCH_RADIUS));
        let on_input = Rc::clone(&self.on_event);
        let input = text_input("#rrggbb", &self.state.hex)
            .on_input(move |text| on_input(ColorPickerEvent::Hex(text)))
            .size(13)
            .width(Length::Fixed(110.0))
            .style(move |theme: &Theme, status| {
                let mut style = p.text_input()(theme, status);
                if !valid {
                    style.border.color = p.danger;
                }
                style
            });
        let mut field = row![preview, input].spacing(10).align_y(Alignment::Center);
        if !valid {
            field = field.push(text("Use #rrggbb").size(12).color(p.danger));
        }
        if let Some(enabled) = self.reset {
            field = field.push(
                focus_button(p, text("Reset").size(13))
                    .padding([5, 12])
                    .on_press_maybe(enabled.then(|| (self.on_event)(ColorPickerEvent::Reset)))
                    .style(p.button(ButtonKind::Ghost)),
            );
        }
        content.push(field).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_valid_hex_reports_a_change_with_or_without_the_hash() {
        let mut state = ColorPickerState::new(Color::BLACK);
        assert_eq!(
            state.update(ColorPickerEvent::Hex("#ff8800".into())),
            Some(ColorPickerOutput::Changed(Color::from_rgb8(255, 136, 0)))
        );
        assert_eq!(to_hex(state.color()), "#ff8800");
        assert_eq!(
            state.update(ColorPickerEvent::Hex(" 00ff00 ".into())),
            Some(ColorPickerOutput::Changed(Color::from_rgb8(0, 255, 0)))
        );
        assert_eq!(state.hex(), " 00ff00 ");
        assert!(state.is_valid());
    }

    #[test]
    fn an_invalid_hex_keeps_the_draft_and_reports_nothing() {
        let mut state = ColorPickerState::new(Color::from_rgb8(255, 136, 0));
        for bad in ["#ff88", "#ff880080", "orange", "#gg8800"] {
            assert_eq!(
                state.update(ColorPickerEvent::Hex(bad.into())),
                None,
                "{bad}"
            );
            assert_eq!(state.hex(), bad);
            assert!(!state.is_valid());
            assert_eq!(to_hex(state.color()), "#ff8800");
        }
    }

    #[test]
    fn a_slider_drags_then_settles_on_release_and_updates_the_hex() {
        let mut state = ColorPickerState::new(Color::from_rgb8(255, 0, 0));
        let dragged = state.update(ColorPickerEvent::Channel(Channel::Hue, 120.0));
        assert_eq!(
            dragged,
            Some(ColorPickerOutput::Dragging(Color::from_rgb8(0, 255, 0)))
        );
        assert_eq!(state.hex(), "#00ff00");
        state.update(ColorPickerEvent::Channel(Channel::Value, 0.5));
        assert_eq!(state.hex(), "#008000");
        assert_eq!(
            state.update(ColorPickerEvent::Released),
            Some(ColorPickerOutput::Changed(state.color()))
        );
    }

    #[test]
    fn alpha_is_not_offered() {
        let mut state = ColorPickerState::new(Color::from_rgba8(10, 20, 30, 0.5));
        assert_eq!(state.hex(), "#0a141e");
        assert_eq!(
            state.update(ColorPickerEvent::Channel(Channel::Alpha, 0.0)),
            None
        );
        assert_eq!(state.color().a, 1.0);
    }

    #[test]
    fn a_quick_pick_replaces_the_draft_and_reset_is_reported() {
        let mut state = ColorPickerState::new(Color::BLACK);
        state.update(ColorPickerEvent::Hex("nonsense".into()));
        let teal = Color::from_rgb8(0, 128, 128);
        assert_eq!(
            state.update(ColorPickerEvent::Pick(teal)),
            Some(ColorPickerOutput::Changed(state.color()))
        );
        assert_eq!(state.hex(), "#008080");
        assert_eq!(
            state.update(ColorPickerEvent::Reset),
            Some(ColorPickerOutput::Reset)
        );
    }
}
