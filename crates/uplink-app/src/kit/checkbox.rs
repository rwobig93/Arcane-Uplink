//! Kit component: a themed checkbox that takes part in Tab focus traversal.
//!
//! The iced 0.14 checkbox never reports itself to focus operations, so [`checkbox`] wraps it in a
//! [`FocusButton`]: the pointer toggles through the inner checkbox, and Tab / Space / Enter reach
//! it through the button. "Some selected" in a select-all header is shown unchecked; the caller
//! computes the bool.

use std::rc::Rc;

use iced::widget::checkbox::{self, Status, Style};
use iced::widget::{button, row, Id};
use iced::{Background, Border, Color, Element};

use crate::kit::focus_button::focus_button;
use crate::theme::color::with_alpha;
use crate::theme::glass::contrast_ratio;
use crate::theme::Palette;

/// Edge length of the box in logical pixels.
pub const SIZE: f32 = 16.0;
const RADIUS: f32 = 4.0;

/// A checkbox emitting the negated value on toggle.
pub fn checkbox<'a, M: Clone + 'a>(
    p: &Palette,
    checked: bool,
    on_toggle: impl Fn(bool) -> M + 'a,
) -> Element<'a, M> {
    build(p, None, checked, None, Some(Rc::new(on_toggle)))
}

/// A checkbox with a label beside the box.
pub fn labelled<'a, M: Clone + 'a>(
    p: &Palette,
    label: impl Into<String>,
    checked: bool,
    on_toggle: impl Fn(bool) -> M + 'a,
) -> Element<'a, M> {
    build(
        p,
        None,
        checked,
        Some(label.into()),
        Some(Rc::new(on_toggle)),
    )
}

/// [`labelled`] with an id that `operation::focus` can target.
pub fn labelled_with_id<'a, M: Clone + 'a>(
    p: &Palette,
    id: Id,
    label: impl Into<String>,
    checked: bool,
    on_toggle: impl Fn(bool) -> M + 'a,
) -> Element<'a, M> {
    let on_toggle = Some(Rc::new(on_toggle) as Handler<'a, M>);
    build(p, Some(id), checked, Some(label.into()), on_toggle)
}

/// A checkbox that ignores input.
pub fn disabled<'a, M: Clone + 'a>(
    p: &Palette,
    checked: bool,
    label: Option<String>,
) -> Element<'a, M> {
    build(p, None, checked, label, None)
}

type Handler<'a, M> = Rc<dyn Fn(bool) -> M + 'a>;

fn build<'a, M: Clone + 'a>(
    p: &Palette,
    id: Option<Id>,
    checked: bool,
    label: Option<String>,
    on_toggle: Option<Handler<'a, M>>,
) -> Element<'a, M> {
    let palette = *p;
    let press = on_toggle.as_ref().map(|f| press_message(checked, f));
    let mut inner = checkbox::Checkbox::new(checked)
        .size(SIZE)
        .spacing(8)
        .style(move |_, status| checkbox_style(&palette, status, checked));
    if let Some(label) = label {
        inner = inner.label(label);
    }
    if let Some(f) = on_toggle {
        inner = inner.on_toggle(move |v| f(v));
    }
    let mut button = focus_button(palette, row![inner]);
    if let Some(id) = id {
        button = button.id(id);
    }
    button
        .padding(2)
        .ring_radius(RADIUS + 2.0)
        .style(|_, _| button::Style::default())
        .on_press_maybe(press)
        .into()
}

/// Message a press (Space or Enter) emits: the negated value.
fn press_message<M>(checked: bool, on_toggle: &Handler<'_, M>) -> M {
    on_toggle(!checked)
}

/// Colour of the check mark: whichever of the inverse text and base reads better on the fill.
fn mark_color(p: &Palette, fill: Color) -> Color {
    if contrast_ratio(p.text_inverse, fill) >= contrast_ratio(p.base, fill) {
        p.text_inverse
    } else {
        p.base
    }
}

/// Style of the box for one status; `checked` is the value the box shows.
pub fn checkbox_style(p: &Palette, status: Status, checked: bool) -> Style {
    let (hovered, disabled) = match status {
        Status::Active { .. } => (false, false),
        Status::Hovered { .. } => (true, false),
        Status::Disabled { .. } => (false, true),
    };
    let (fill, edge) = if checked {
        (p.accent, if hovered { p.focus_ring } else { p.accent })
    } else {
        (
            p.control(),
            if hovered { p.accent } else { p.border_strong },
        )
    };
    let fade = |c: Color| if disabled { with_alpha(c, 0.4) } else { c };
    Style {
        background: Background::Color(fade(fill)),
        icon_color: fade(mark_color(p, fill)),
        border: Border {
            color: fade(edge),
            width: 1.0,
            radius: RADIUS.into(),
        },
        text_color: Some(if disabled { p.text_muted } else { p.text }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ThemeRegistry;

    fn palettes() -> Vec<(&'static str, Palette)> {
        let reg = ThemeRegistry::builtin();
        let mut all = vec![("default", Palette::default())];
        for id in ["glass", "haze"] {
            all.push((id, reg.get(id).palette));
        }
        all
    }

    fn fill(style: &Style) -> Color {
        match style.background {
            Background::Color(c) => c,
            _ => panic!("expected a colour fill"),
        }
    }

    #[test]
    fn checked_fill_differs_from_unchecked() {
        for (id, p) in palettes() {
            let on = checkbox_style(&p, Status::Active { is_checked: true }, true);
            let off = checkbox_style(&p, Status::Active { is_checked: false }, false);
            assert_ne!(fill(&on), fill(&off), "{id}");
        }
    }

    #[test]
    fn hover_changes_the_border() {
        for (id, p) in palettes() {
            for checked in [true, false] {
                let active = checkbox_style(
                    &p,
                    Status::Active {
                        is_checked: checked,
                    },
                    checked,
                );
                let hover = checkbox_style(
                    &p,
                    Status::Hovered {
                        is_checked: checked,
                    },
                    checked,
                );
                assert_ne!(active.border.color, hover.border.color, "{id} {checked}");
            }
        }
    }

    #[test]
    fn disabled_differs_from_enabled() {
        for (id, p) in palettes() {
            for checked in [true, false] {
                let on = checkbox_style(
                    &p,
                    Status::Active {
                        is_checked: checked,
                    },
                    checked,
                );
                let off = checkbox_style(
                    &p,
                    Status::Disabled {
                        is_checked: checked,
                    },
                    checked,
                );
                assert_ne!(fill(&on), fill(&off), "{id} {checked}");
                assert_ne!(on.border.color, off.border.color, "{id} {checked}");
            }
        }
    }

    #[test]
    fn check_mark_contrasts_with_the_checked_fill() {
        for (id, p) in palettes() {
            let s = checkbox_style(&p, Status::Active { is_checked: true }, true);
            let ratio = contrast_ratio(s.icon_color, fill(&s));
            assert!(ratio >= 3.0, "{id}: {ratio}");
        }
    }

    #[test]
    fn toggle_emits_the_negated_value() {
        let handler: Handler<'_, bool> = Rc::new(|v| v);
        assert!(!press_message(true, &handler));
        assert!(press_message(false, &handler));
    }
}
