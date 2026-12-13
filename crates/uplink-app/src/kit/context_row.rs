//! Kit component: wires pointer and keyboard context requests of one row to a single message.

use std::rc::Rc;

use iced::{Element, Point, Rectangle};

use super::context_area::{ContextArea, ContextTrigger};

/// A row that opens a context menu on a right press, and on Shift+F10 or the Menu key while
/// it is the row the keyboard addresses.
pub struct ContextRow;

impl ContextRow {
    /// `request` receives how the menu was asked for. Pass `keyboard` true for the selected row
    /// only; rows built from focus buttons use `FocusButton::on_context` instead.
    pub fn wrap<'a, M: 'a>(
        row: impl Into<Element<'a, M>>,
        keyboard: bool,
        request: impl Fn(ContextTrigger) -> M + 'a,
    ) -> Element<'a, M> {
        let request = Rc::new(request);
        let pointer = Rc::clone(&request);
        let mut area = ContextArea::new(row, move |point: Point| {
            pointer(ContextTrigger::Pointer(point))
        });
        if keyboard {
            area = area.on_key(move |bounds: Rectangle| request(ContextTrigger::Key(bounds)));
        }
        area.into()
    }
}
