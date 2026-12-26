//! One line of text that ends in an ellipsis when it does not fit, with the whole text in a
//! tooltip only then.

use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

use iced::advanced::text::{Paragraph as _, Renderer as TextRenderer, Text};
use iced::advanced::widget::{tree, Tree, Widget};
use iced::advanced::{layout, mouse, renderer};
use iced::widget::container;
use iced::widget::text::{LineHeight, Wrapping};
use iced::{alignment, Color, Element, Length, Pixels, Point, Rectangle, Size, Theme};

use crate::format::text::truncate_chars;
use crate::kit::hover_label::{HoverLabel, Position};
use crate::kit::modal::breakable;
use crate::theme::Palette;

type Paragraph = <iced::Renderer as TextRenderer>::Paragraph;

pub struct Ellipsis<'a> {
    content: Cow<'a, str>,
    size: f32,
    color: Option<Color>,
    /// Width left free beside the text for what follows it.
    reserved: f32,
    /// Set by layout; opens the tooltip only for a shortened text.
    shortened: Rc<Cell<bool>>,
}

impl<'a> Ellipsis<'a> {
    pub fn new(content: impl Into<Cow<'a, str>>, size: f32) -> Self {
        Self {
            content: content.into(),
            size,
            color: None,
            reserved: 0.0,
            shortened: Rc::default(),
        }
    }

    /// Without one the text takes the surrounding text colour.
    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }

    pub fn reserve(mut self, width: f32) -> Self {
        self.reserved = width;
        self
    }

    /// For callers without a palette.
    pub fn view<M: 'a>(self) -> Element<'a, M> {
        let label = breakable(&self.content);
        let shortened = Rc::clone(&self.shortened);
        HoverLabel::styled(Element::new(self), label, container::rounded_box)
            .position(Position::Bottom)
            .only_when(shortened)
            .into()
    }

    pub fn view_with<M: 'a>(self, p: Palette) -> Element<'a, M> {
        let label = breakable(&self.content);
        let shortened = Rc::clone(&self.shortened);
        HoverLabel::new(Element::new(self), label, p)
            .position(Position::Bottom)
            .only_when(shortened)
            .into()
    }

    fn paragraph(&self, content: &str, renderer: &iced::Renderer) -> Paragraph {
        Paragraph::with_text(Text {
            content,
            bounds: Size::INFINITE,
            size: Pixels(self.size),
            line_height: LineHeight::default(),
            font: renderer.default_font(),
            align_x: iced::advanced::text::Alignment::Default,
            align_y: alignment::Vertical::Top,
            shaping: iced::advanced::text::Shaping::Auto,
            wrapping: Wrapping::None,
        })
    }

    /// The whole text, or its longest start that fits with an ellipsis, and whether it was cut.
    fn fitted(&self, width: f32, renderer: &iced::Renderer) -> (Paragraph, bool) {
        let whole = self.paragraph(&self.content, renderer);
        if whole.min_width() <= width + 0.5 {
            return (whole, false);
        }
        let (mut low, mut high) = (1, self.content.chars().count());
        while low < high {
            let mid = (low + high).div_ceil(2);
            let cut = truncate_chars(&self.content, mid);
            if self.paragraph(&cut, renderer).min_width() <= width {
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        let cut = truncate_chars(&self.content, low);
        (self.paragraph(&cut, renderer), true)
    }
}

#[derive(Default)]
struct State {
    paragraph: Paragraph,
    /// The text and width the paragraph was fitted to.
    fitted: Option<(String, f32, f32)>,
    shortened: bool,
}

impl<M> Widget<M, Theme, iced::Renderer> for Ellipsis<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Shrink, Length::Shrink)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let width = (limits.max().width - self.reserved).max(0.0);
        let state = tree.state.downcast_mut::<State>();
        let unchanged = state.fitted.as_ref().is_some_and(|(content, at, size)| {
            *content == self.content && *at == width && *size == self.size
        });
        if !unchanged {
            (state.paragraph, state.shortened) = self.fitted(width, renderer);
            state.fitted = Some((self.content.to_string(), width, self.size));
        }
        self.shortened.set(state.shortened);
        let natural = Size::new(
            state.paragraph.min_width().min(width),
            state.paragraph.min_height(),
        );
        layout::Node::new(limits.resolve(Length::Shrink, Length::Shrink, natural))
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &Theme,
        style: &renderer::Style,
        layout: layout::Layout<'_>,
        _cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        if let Some(clip) = bounds.intersection(viewport) {
            renderer.fill_paragraph(
                &tree.state.downcast_ref::<State>().paragraph,
                Point::new(bounds.x, bounds.y),
                self.color.unwrap_or(style.text_color),
                clip,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kit::modal::test_layout::lay_out;

    fn shortened(content: &str, width: f32) -> (bool, f32) {
        let text = Ellipsis::new(content, 13.0);
        let flag = Rc::clone(&text.shortened);
        let node = lay_out(text.view::<()>(), width, 40.0);
        (flag.get(), node.size().width)
    }

    #[test]
    fn only_a_text_that_does_not_fit_is_shortened_and_stays_inside_its_width() {
        let (cut, _) = shortened("Port", 200.0);
        assert!(!cut);
        let (cut, width) = shortened("Network owner (ASN) of the remote server", 60.0);
        assert!(cut);
        assert!(width <= 60.0, "{width}");
    }
}
