//! Kit component: an on/off switch that takes part in Tab focus traversal.
//!
//! [`toggle`] is iced's toggler in the palette style, made reachable by a [`KeyStop`]: Space or
//! Enter flips it while it is focused. It mirrors the toggler builder.

use std::rc::Rc;

use iced::advanced::text;
use iced::widget::toggler::Toggler;
use iced::{Element, Length, Pixels, Theme};

use crate::kit::key_stop::{KeyResponse, KeyStop, RING_OUTSET};
use crate::theme::Palette;

type Handler<'a, M> = Rc<dyn Fn(bool) -> M + 'a>;

pub struct Toggle<'a, M, Renderer = iced::Renderer>
where
    Renderer: text::Renderer,
{
    toggler: Toggler<'a, M, Theme, Renderer>,
    palette: Palette,
    is_on: bool,
    size: f32,
    on_toggle: Option<Handler<'a, M>>,
}

/// Shorthand for [`Toggle::new`].
pub fn toggle<'a, M, Renderer>(p: Palette, is_on: bool) -> Toggle<'a, M, Renderer>
where
    M: 'a,
    Renderer: text::Renderer,
{
    Toggle::new(p, is_on)
}

impl<'a, M, Renderer> Toggle<'a, M, Renderer>
where
    M: 'a,
    Renderer: text::Renderer,
{
    pub fn new(p: Palette, is_on: bool) -> Self {
        Self {
            toggler: Toggler::new(is_on).style(p.toggler()),
            palette: p,
            is_on,
            size: Toggler::<M, Theme, Renderer>::DEFAULT_SIZE,
            on_toggle: None,
        }
    }

    pub fn label(mut self, label: impl text::IntoFragment<'a>) -> Self {
        self.toggler = self.toggler.label(label);
        self
    }

    pub fn on_toggle(self, on_toggle: impl Fn(bool) -> M + 'a) -> Self {
        self.on_toggle_maybe(Some(on_toggle))
    }

    /// Without a handler the switch is disabled and focus traversal skips it.
    pub fn on_toggle_maybe(mut self, on_toggle: Option<impl Fn(bool) -> M + 'a>) -> Self {
        self.on_toggle = on_toggle.map(|f| Rc::new(f) as Handler<'a, M>);
        let pointer = self.on_toggle.clone();
        self.toggler = self
            .toggler
            .on_toggle_maybe(pointer.map(|f| move |on: bool| f(on)));
        self
    }

    pub fn size(mut self, size: impl Into<Pixels>) -> Self {
        self.size = size.into().0;
        self.toggler = self.toggler.size(self.size);
        self
    }

    pub fn text_size(mut self, size: impl Into<Pixels>) -> Self {
        self.toggler = self.toggler.text_size(size);
        self
    }

    pub fn width(mut self, width: impl Into<Length>) -> Self {
        self.toggler = self.toggler.width(width);
        self
    }
}

impl<'a, M, Renderer> From<Toggle<'a, M, Renderer>> for Element<'a, M, Theme, Renderer>
where
    M: 'a,
    Renderer: text::Renderer + 'a,
{
    fn from(toggle: Toggle<'a, M, Renderer>) -> Self {
        let next = !toggle.is_on;
        let mut stop = KeyStop::new(toggle.palette, toggle.toggler).ring(
            // The switch itself, without its label.
            |layout| {
                let switch = layout.children().next().unwrap_or(layout);
                switch.bounds().expand(RING_OUTSET)
            },
            toggle.size / 2.0 + RING_OUTSET,
        );
        if let Some(on_toggle) = toggle.on_toggle {
            stop = stop.on_key(move |press| {
                if !press.activates() {
                    KeyResponse::Ignored
                } else if press.repeat {
                    KeyResponse::Captured
                } else {
                    KeyResponse::Publish(on_toggle(next))
                }
            });
        }
        stop.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kit::test_screen::{key_press, Screen};
    use iced::event::Status;
    use iced::keyboard::key::Named;
    use iced::widget::column;
    use iced::Point;

    fn view<'a>(is_on: bool) -> Element<'a, (usize, bool)> {
        let p = Palette::default();
        column![
            toggle(p, is_on)
                .label("first")
                .size(18)
                .on_toggle(|on| (0, on)),
            toggle(p, is_on).size(18),
            toggle(p, is_on).size(18).on_toggle(|on| (2, on)),
        ]
        .spacing(10)
        .into()
    }

    #[test]
    fn tab_reaches_enabled_toggles_and_space_and_enter_flip_them() {
        let mut screen = Screen::new(400.0, 300.0);
        assert_eq!(screen.press(view(false), Named::Space).1, vec![]);
        screen.tab(view(false), false);
        assert_eq!(
            screen.press(view(false), Named::Space),
            (Status::Captured, vec![(0, true)])
        );
        assert_eq!(screen.press(view(true), Named::Enter).1, vec![(0, false)]);
        screen.tab(view(true), false);
        assert_eq!(screen.press(view(true), Named::Space).1, vec![(2, false)]);
        assert_eq!(screen.survey(view(true)).stops.len(), 2, "one is disabled");
    }

    #[test]
    fn a_held_key_flips_once_and_other_keys_stay_with_the_page() {
        let mut screen = Screen::new(400.0, 300.0);
        screen.tab(view(false), false);
        assert_eq!(
            screen.send(view(false), key_press(Named::Space, true)),
            (Status::Captured, vec![])
        );
        assert_eq!(
            screen.press(view(false), Named::ArrowDown),
            (Status::Ignored, vec![])
        );
    }

    #[test]
    fn a_click_flips_and_clears_the_focus() {
        let mut screen = Screen::new(400.0, 300.0);
        screen.tab(view(false), false);
        assert_eq!(
            screen.click(view(false), Point::new(10.0, 9.0)),
            (Status::Captured, vec![(0, true)])
        );
        assert!(screen.survey(view(false)).focused.is_empty());
    }
}
