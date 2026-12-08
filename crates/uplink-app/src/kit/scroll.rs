//! Kit component: a vertically scrolling page body with a right gutter.
//!
//! iced draws the scrollbar rail over the content, so content that runs to the right edge sits
//! under the scroller. [`ScrollPage`] reserves [`GUTTER`] on the right only, which keeps the left
//! edge flush with the headers and filters above the list. Dialogs and tables use the same
//! constant so every scroll area leaves the same gap.

use iced::widget::scrollable::Viewport;
use iced::widget::{container, scrollable, Id};
use iced::{Element, Length, Padding};

use crate::theme::Palette;

/// Space between scrolling content and the scrollbar rail.
pub const GUTTER: f32 = 12.0;

/// Padding that reserves the gutter on the right edge only.
pub fn gutter_padding() -> Padding {
    Padding::ZERO.right(GUTTER)
}

pub struct ScrollPage<'a, M> {
    content: Element<'a, M>,
    id: Option<Id>,
    on_scroll: Option<Box<dyn Fn(Viewport) -> M + 'a>>,
}

impl<'a, M: 'a> ScrollPage<'a, M> {
    pub fn new(content: impl Into<Element<'a, M>>) -> Self {
        Self {
            content: content.into(),
            id: None,
            on_scroll: None,
        }
    }

    pub fn id(mut self, id: Id) -> Self {
        self.id = Some(id);
        self
    }

    pub fn on_scroll(mut self, on_scroll: impl Fn(Viewport) -> M + 'a) -> Self {
        self.on_scroll = Some(Box::new(on_scroll));
        self
    }

    pub fn view(self, p: Palette) -> Element<'a, M> {
        let inner = container(self.content)
            .width(Length::Fill)
            .padding(gutter_padding());
        let mut area = scrollable(inner)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(p.scrollable());
        if let Some(id) = self.id {
            area = area.id(id);
        }
        if let Some(on_scroll) = self.on_scroll {
            area = area.on_scroll(on_scroll);
        }
        area.into()
    }
}

#[cfg(test)]
mod tests {
    use iced::widget::text;

    use super::*;
    use crate::theme::Palette;

    #[test]
    fn gutter_is_right_only() {
        let padding = gutter_padding();
        assert_eq!(padding.right, GUTTER);
        assert_eq!(padding.left, 0.0);
        assert_eq!(padding.top, 0.0);
        assert_eq!(padding.bottom, 0.0);
    }

    #[test]
    fn builds_with_id_and_scroll_hook() {
        let _: Element<'_, u8> = ScrollPage::new(text("row"))
            .id(Id::new("page"))
            .on_scroll(|_| 0)
            .view(Palette::default());
    }
}
