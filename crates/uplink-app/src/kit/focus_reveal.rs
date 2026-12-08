//! Scrolls a modal body so the keyboard-focused field is visible.
//!
//! iced moves focus with Tab but never scrolls the enclosing scrollable, so a field below the fold
//! of a modal body would take focus unseen. [`reveal_focused`] runs after the focus move: it finds
//! the focused widget and the scrollable that holds it, then scrolls just enough to show it. Only
//! scrollables with an [`Id`] take part; modal bodies use [`MODAL_BODY`].

use iced::advanced::widget::operate;
use iced::advanced::widget::operation::{Focusable, Operation, Outcome, Scrollable};
use iced::widget::operation::{scroll_to, AbsoluteOffset};
use iced::widget::Id;
use iced::{Rectangle, Task, Vector};

/// Id of the scrollable holding a modal body.
pub const MODAL_BODY: Id = Id::new("modal-body");

/// Space kept between the revealed field and the edge of the scrollable.
const MARGIN: f32 = 8.0;

/// New vertical scroll offset that brings `focused` fully into a scrollable, or `None` when it is
/// already visible. `bounds` is the scrollable's viewport and `scrolled` its current offset; all
/// rectangles are in layout space.
fn reveal_offset(bounds: Rectangle, scrolled: f32, focused: Rectangle) -> Option<f32> {
    let top = bounds.y + scrolled;
    let bottom = top + bounds.height;
    if focused.y - MARGIN < top {
        Some((focused.y - MARGIN - bounds.y).max(0.0))
    } else if focused.y + focused.height + MARGIN > bottom {
        let wanted = focused.y + focused.height + MARGIN - bounds.y - bounds.height;
        // A field taller than the viewport keeps its top edge in view.
        Some(wanted.min(focused.y - MARGIN - bounds.y).max(0.0))
    } else {
        None
    }
}

#[derive(Default)]
struct Reveal {
    scrollables: Vec<(Id, Rectangle, Rectangle, f32)>,
    focused: Option<Rectangle>,
}

impl Reveal {
    fn target(&self) -> Option<(Id, f32)> {
        let focused = self.focused?;
        let center = focused.center();
        let (id, bounds, _, scrolled) = self
            .scrollables
            .iter()
            .rev()
            .find(|(_, _, content, _)| content.contains(center))?;
        reveal_offset(*bounds, *scrolled, focused).map(|y| (id.clone(), y))
    }
}

impl Operation<Option<(Id, f32)>> for Reveal {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<Option<(Id, f32)>>)) {
        operate(self);
    }

    fn scrollable(
        &mut self,
        id: Option<&Id>,
        bounds: Rectangle,
        content_bounds: Rectangle,
        translation: Vector,
        _state: &mut dyn Scrollable,
    ) {
        if let Some(id) = id {
            self.scrollables
                .push((id.clone(), bounds, content_bounds, translation.y));
        }
    }

    fn focusable(&mut self, _id: Option<&Id>, bounds: Rectangle, state: &mut dyn Focusable) {
        if state.is_focused() {
            self.focused = Some(bounds);
        }
    }

    fn finish(&self) -> Outcome<Option<(Id, f32)>> {
        Outcome::Some(self.target())
    }
}

/// Scrolls the scrollable holding the focused widget so the widget is visible; a no-op when
/// nothing is focused or the widget is already in view.
pub fn reveal_focused<T: Send + 'static>() -> Task<T> {
    operate(Reveal::default()).then(|target| match target {
        Some((id, y)) => scroll_to(
            id,
            AbsoluteOffset {
                x: None,
                y: Some(y),
            },
        ),
        None => Task::none(),
    })
}

/// Scrolls the modal body back to its first field.
pub fn scroll_body_to_top<T: Send + 'static>() -> Task<T> {
    scroll_to(
        MODAL_BODY,
        AbsoluteOffset {
            x: None,
            y: Some(0.0),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(y: f32, height: f32) -> Rectangle {
        Rectangle::new(iced::Point::new(0.0, y), iced::Size::new(200.0, height))
    }

    #[test]
    fn visible_field_needs_no_scroll() {
        assert_eq!(
            reveal_offset(rect(100.0, 400.0), 0.0, rect(200.0, 30.0)),
            None
        );
    }

    #[test]
    fn field_below_the_fold_scrolls_it_to_the_bottom_edge() {
        let y = reveal_offset(rect(100.0, 400.0), 0.0, rect(560.0, 30.0)).unwrap();
        assert_eq!(y, 560.0 + 30.0 + MARGIN - 100.0 - 400.0);
    }

    #[test]
    fn field_above_the_view_scrolls_back_up() {
        let y = reveal_offset(rect(100.0, 400.0), 300.0, rect(150.0, 30.0)).unwrap();
        assert_eq!(y, 150.0 - MARGIN - 100.0);
    }

    #[test]
    fn offset_never_goes_negative() {
        let y = reveal_offset(rect(100.0, 400.0), 50.0, rect(102.0, 30.0)).unwrap();
        assert_eq!(y, 0.0);
    }

    #[test]
    fn reveal_picks_the_scrollable_that_holds_the_focused_field() {
        let mut reveal = Reveal::default();
        reveal
            .scrollables
            .push((Id::new("a"), rect(0.0, 100.0), rect(0.0, 300.0), 0.0));
        reveal
            .scrollables
            .push((Id::new("b"), rect(400.0, 100.0), rect(400.0, 500.0), 0.0));
        reveal.focused = Some(rect(700.0, 30.0));
        let (id, y) = reveal.target().unwrap();
        assert_eq!(id, Id::new("b"));
        assert_eq!(y, 700.0 + 30.0 + MARGIN - 400.0 - 100.0);
        reveal.focused = Some(rect(1000.0, 30.0));
        assert!(reveal.target().is_none());
    }
}
