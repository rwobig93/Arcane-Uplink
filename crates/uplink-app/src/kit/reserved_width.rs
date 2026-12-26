//! A widget as wide as the widest of several candidates, so content that changes does not move
//! its neighbours.

use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer;
use iced::advanced::widget::{Tree, Widget};
use iced::mouse::Cursor;
use iced::{Element, Length, Rectangle, Size};

/// Shows one element in the width of the widest candidate; the candidates are never drawn.
pub struct ReservedWidth<'a, M, Theme, Renderer> {
    /// The shown element, then the candidates.
    children: Vec<Element<'a, M, Theme, Renderer>>,
}

impl<'a, M, Theme, Renderer> ReservedWidth<'a, M, Theme, Renderer>
where
    Renderer: iced::advanced::Renderer,
{
    pub fn new<E>(shown: E, candidates: impl IntoIterator<Item = E>) -> Self
    where
        E: Into<Element<'a, M, Theme, Renderer>>,
    {
        Self {
            children: std::iter::once(shown)
                .chain(candidates)
                .map(Into::into)
                .collect(),
        }
    }
}

impl<M, Theme, Renderer> Widget<M, Theme, Renderer> for ReservedWidth<'_, M, Theme, Renderer>
where
    Renderer: iced::advanced::Renderer,
{
    fn size(&self) -> Size<Length> {
        Size::new(Length::Shrink, Length::Shrink)
    }

    fn children(&self) -> Vec<Tree> {
        self.children.iter().map(Tree::new).collect()
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(&self.children);
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let loose = limits.loose();
        let mut nodes = self
            .children
            .iter_mut()
            .zip(&mut tree.children)
            .map(|(child, tree)| child.as_widget_mut().layout(tree, renderer, &loose));
        let Some(shown) = nodes.next() else {
            return layout::Node::new(Size::ZERO);
        };
        let size = shown.size();
        let width = nodes.fold(size.width, |width, node| width.max(node.size().width));
        layout::Node::with_children(Size::new(width, size.height), vec![shown])
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: Cursor,
        viewport: &Rectangle,
    ) {
        if let (Some(shown), Some(tree), Some(layout)) = (
            self.children.first(),
            tree.children.first(),
            layout.children().next(),
        ) {
            shown
                .as_widget()
                .draw(tree, renderer, theme, style, layout, cursor, viewport);
        }
    }
}

impl<'a, M, Theme, Renderer> From<ReservedWidth<'a, M, Theme, Renderer>>
    for Element<'a, M, Theme, Renderer>
where
    M: 'a,
    Theme: 'a,
    Renderer: iced::advanced::Renderer + 'a,
{
    fn from(widget: ReservedWidth<'a, M, Theme, Renderer>) -> Self {
        Element::new(widget)
    }
}
