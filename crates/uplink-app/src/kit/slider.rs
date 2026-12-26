//! Kit component: a slider that takes part in Tab focus traversal.
//!
//! [`focus_slider`] is iced's slider in the palette style, made reachable by a [`KeyStop`]. While
//! focused, the arrow keys move it one step and Home and End jump to the ends of its range; the
//! release message follows when the key is let go, as it does after a drag. It mirrors the slider
//! builder.

use std::ops::RangeInclusive;
use std::rc::Rc;

use iced::advanced::widget::Id;
use iced::keyboard::key::Named;
use iced::widget::slider::{self, Slider};
use iced::{Element, Length, Pixels, Theme};

use crate::kit::key_stop::{KeyResponse, KeyStop, RING_OUTSET};
use crate::theme::Palette;

/// Values a slider can take from the keyboard: whole steps from the start of the range.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Steps {
    start: f32,
    end: f32,
    step: f32,
}

impl Steps {
    /// The value `key` moves to from `value`; `None` for keys a slider does not use.
    fn key(self, key: Named, value: f32) -> Option<f32> {
        match key {
            Named::ArrowRight | Named::ArrowUp => Some(self.next(value, 1.0)),
            Named::ArrowLeft | Named::ArrowDown => Some(self.next(value, -1.0)),
            Named::Home => Some(self.start),
            Named::End => Some(self.end),
            _ => None,
        }
    }

    /// One step on from `value` in `direction` (1 or -1), kept inside the range. A value between
    /// two steps counts as the nearest one, as in iced's own arrow keys, so an owner that rounds
    /// what it is given still sees every press move on.
    fn next(self, value: f32, direction: f64) -> f32 {
        let (start, step) = (f64::from(self.start), f64::from(self.step));
        if step <= 0.0 {
            return value;
        }
        let steps = ((f64::from(value) - start) / step).round() + direction;
        ((start + steps * step) as f32).clamp(self.start, self.end.max(self.start))
    }
}

pub struct FocusSlider<'a, M> {
    slider: Slider<'a, f32, M, Theme>,
    palette: Palette,
    id: Option<Id>,
    steps: Steps,
    value: f32,
    enabled: bool,
    ring_outset: f32,
    on_change: Rc<dyn Fn(f32) -> M + 'a>,
    on_release: Option<M>,
}

/// Shorthand for [`FocusSlider::new`].
pub fn focus_slider<'a, M: Clone + 'a>(
    p: Palette,
    range: RangeInclusive<f32>,
    value: f32,
    on_change: impl Fn(f32) -> M + 'a,
) -> FocusSlider<'a, M> {
    FocusSlider::new(p, range, value, on_change)
}

impl<'a, M: Clone + 'a> FocusSlider<'a, M> {
    pub fn new(
        p: Palette,
        range: RangeInclusive<f32>,
        value: f32,
        on_change: impl Fn(f32) -> M + 'a,
    ) -> Self {
        let on_change: Rc<dyn Fn(f32) -> M + 'a> = Rc::new(on_change);
        let pointer = Rc::clone(&on_change);
        let steps = Steps {
            start: *range.start(),
            end: *range.end(),
            step: 1.0,
        };
        Self {
            slider: Slider::new(range, value, move |v| pointer(v)).style(p.slider()),
            palette: p,
            id: None,
            steps,
            value: value.clamp(steps.start, steps.end.max(steps.start)),
            enabled: true,
            ring_outset: RING_OUTSET,
            on_change,
            on_release: None,
        }
    }

    pub fn step(mut self, step: f32) -> Self {
        self.steps.step = step;
        self.slider = self.slider.step(step);
        self
    }

    /// Published after a drag ends, and when a key that moved the slider is let go.
    pub fn on_release(mut self, message: M) -> Self {
        self.on_release = Some(message.clone());
        self.slider = self.slider.on_release(message);
        self
    }

    /// A slider that is not enabled takes no keyboard focus.
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn width(mut self, width: impl Into<Length>) -> Self {
        self.slider = self.slider.width(width);
        self
    }

    pub fn height(mut self, height: impl Into<Pixels>) -> Self {
        self.slider = self.slider.height(height);
        self
    }

    pub fn style(mut self, style: impl Fn(&Theme, slider::Status) -> slider::Style + 'a) -> Self {
        self.slider = self.slider.style(style);
        self
    }

    /// Lets `operation::focus(id)` target this slider.
    pub fn id(mut self, id: impl Into<Id>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// Draws the focus ring inside the slider bounds, for a slider whose container clips.
    pub fn ring_inside(mut self) -> Self {
        self.ring_outset = 0.0;
        self
    }
}

impl<'a, M, Renderer> From<FocusSlider<'a, M>> for Element<'a, M, Theme, Renderer>
where
    M: Clone + 'a,
    Renderer: iced::advanced::Renderer + 'a,
{
    fn from(slider: FocusSlider<'a, M>) -> Self {
        let mut stop = KeyStop::new(slider.palette, slider.slider).id(slider.id);
        stop = if slider.ring_outset > 0.0 {
            stop.ring(|layout| layout.bounds().expand(RING_OUTSET), 6.0)
        } else {
            stop.ring(|layout| layout.bounds(), 6.0)
        };
        if slider.enabled {
            let (steps, value, on_change) = (slider.steps, slider.value, slider.on_change);
            stop = stop.on_key(move |press| {
                match press.named().and_then(|key| steps.key(key, value)) {
                    None => KeyResponse::Ignored,
                    Some(next) if next == value => KeyResponse::Captured,
                    Some(next) => KeyResponse::Publish(on_change(next)),
                }
            });
        }
        if let Some(message) = slider.on_release {
            stop = stop.on_settle(move || message.clone());
        }
        stop.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kit::test_screen::{key_press, key_release, Screen};
    use iced::advanced::mouse;
    use iced::event::Status;
    use iced::Point;

    #[derive(Debug, Clone, PartialEq)]
    enum Msg {
        Change(f32),
        Release,
    }

    fn view<'a>(value: f32) -> Element<'a, Msg> {
        focus_slider(Palette::default(), 2.0..=3.0, value, Msg::Change)
            .step(0.25)
            .on_release(Msg::Release)
            .width(200)
            .into()
    }

    #[test]
    fn arrows_step_and_home_and_end_jump_inside_the_range() {
        let mut screen = Screen::new(400.0, 100.0);
        assert_eq!(
            screen.press(view(2.5), Named::ArrowRight),
            (Status::Ignored, vec![])
        );
        screen.tab(view(2.5), false);
        for (key, value) in [
            (Named::ArrowRight, 2.75),
            (Named::ArrowUp, 2.75),
            (Named::ArrowLeft, 2.25),
            (Named::ArrowDown, 2.25),
            (Named::Home, 2.0),
            (Named::End, 3.0),
        ] {
            assert_eq!(
                screen.press(view(2.5), key),
                (Status::Captured, vec![Msg::Change(value)]),
                "{key:?}"
            );
            assert_eq!(
                screen.send(view(value), key_release(key)).1,
                vec![Msg::Release]
            );
        }
    }

    #[test]
    fn the_ends_hold_and_publish_nothing() {
        let mut screen = Screen::new(400.0, 100.0);
        screen.tab(view(3.0), false);
        assert_eq!(
            screen.press(view(3.0), Named::ArrowRight),
            (Status::Captured, vec![])
        );
        assert_eq!(
            screen.send(view(3.0), key_release(Named::ArrowRight)).1,
            vec![]
        );
    }

    #[test]
    fn a_held_key_keeps_moving_and_releases_once() {
        let mut screen = Screen::new(400.0, 100.0);
        screen.tab(view(2.0), false);
        let _ = screen.press(view(2.0), Named::ArrowRight);
        assert_eq!(
            screen
                .send(view(2.25), key_press(Named::ArrowRight, true))
                .1,
            vec![Msg::Change(2.5)]
        );
        let release = || key_release(Named::ArrowRight);
        assert_eq!(screen.send(view(2.5), release()).1, vec![Msg::Release]);
        assert_eq!(screen.send(view(2.5), release()).1, vec![]);
    }

    #[test]
    fn an_arrow_moves_a_focused_slider_under_the_pointer_once() {
        let mut screen = Screen::new(400.0, 100.0);
        screen.tab(view(2.5), false);
        screen.cursor = mouse::Cursor::Available(Point::new(50.0, 8.0));
        assert_eq!(
            screen.press(view(2.5), Named::ArrowUp).1,
            vec![Msg::Change(2.75)]
        );
    }

    #[test]
    fn a_value_between_steps_always_moves_the_right_way() {
        let steps = Steps {
            start: 0.0,
            end: 60.0,
            step: 1.0,
        };
        for value in [10.0, 10.4, 10.6] {
            assert!(steps.next(value, 1.0) > value + 0.4, "{value}");
            assert!(steps.next(value, -1.0) < value - 0.4, "{value}");
        }
        assert_eq!(steps.next(60.0, 1.0), 60.0);
        assert_eq!(steps.next(0.0, -1.0), 0.0);
    }

    #[test]
    fn a_disabled_slider_takes_no_focus() {
        let slider = || -> Element<'_, Msg> {
            focus_slider(Palette::default(), 0.0..=1.0, 0.0, Msg::Change)
                .enabled(false)
                .into()
        };
        let mut screen = Screen::new(400.0, 100.0);
        screen.tab(slider(), false);
        assert!(screen.survey(slider()).stops.is_empty());
        assert_eq!(screen.press(slider(), Named::End).1, vec![]);
    }
}
