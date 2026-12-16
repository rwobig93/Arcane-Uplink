//! Kit component: keeps a window's content tree alive while the content itself is not built.
//!
//! A hidden window is still laid out and drawn after every application message. Building its
//! page for that is wasted work, but dropping the page would lose scroll offsets and text
//! cursors. A frozen gate takes the place of the content, draws nothing and leaves the widget
//! tree of the last live content untouched, so the next live gate resumes from it.

use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::{tree, Operation, Tree};
use iced::advanced::{mouse, overlay, renderer, Clipboard, Shell, Widget};
use iced::{Element, Event, Length, Rectangle, Size, Vector};

/// Content that is either built (live) or absent (frozen).
pub struct VisibilityGate<'a, Message, Theme = iced::Theme, Renderer = iced::Renderer> {
    content: Option<Element<'a, Message, Theme, Renderer>>,
}

impl<'a, Message, Theme, Renderer> VisibilityGate<'a, Message, Theme, Renderer> {
    /// Shows `content` like a plain wrapper.
    pub fn live(content: impl Into<Element<'a, Message, Theme, Renderer>>) -> Self {
        Self {
            content: Some(content.into()),
        }
    }

    /// Stands in for content that was not built; keeps the tree of the previous live content.
    pub fn frozen() -> Self {
        Self { content: None }
    }

    /// Whether the content was built.
    pub fn is_live(&self) -> bool {
        self.content.is_some()
    }
}

impl<Message, Theme, Renderer> Widget<Message, Theme, Renderer>
    for VisibilityGate<'_, Message, Theme, Renderer>
where
    Renderer: renderer::Renderer,
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::stateless()
    }

    fn children(&self) -> Vec<Tree> {
        self.content
            .iter()
            .map(|content| Tree::new(content))
            .collect()
    }

    fn diff(&self, tree: &mut Tree) {
        if let Some(content) = &self.content {
            tree.diff_children(std::slice::from_ref(content));
        }
    }

    fn size(&self) -> Size<Length> {
        match &self.content {
            Some(content) => content.as_widget().size(),
            None => Size::new(Length::Fill, Length::Fill),
        }
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        match &mut self.content {
            Some(content) => {
                content
                    .as_widget_mut()
                    .layout(&mut tree.children[0], renderer, limits)
            }
            None => layout::Node::new(limits.max()),
        }
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        if let Some(content) = &mut self.content {
            content
                .as_widget_mut()
                .operate(&mut tree.children[0], layout, renderer, operation);
        }
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        if let Some(content) = &mut self.content {
            content.as_widget_mut().update(
                &mut tree.children[0],
                event,
                layout,
                cursor,
                renderer,
                clipboard,
                shell,
                viewport,
            );
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        match &self.content {
            Some(content) => content.as_widget().mouse_interaction(
                &tree.children[0],
                layout,
                cursor,
                viewport,
                renderer,
            ),
            None => mouse::Interaction::None,
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        if let Some(content) = &self.content {
            content.as_widget().draw(
                &tree.children[0],
                renderer,
                theme,
                style,
                layout,
                cursor,
                viewport,
            );
        }
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, Renderer>> {
        self.content.as_mut()?.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

impl<'a, Message, Theme, Renderer> From<VisibilityGate<'a, Message, Theme, Renderer>>
    for Element<'a, Message, Theme, Renderer>
where
    Message: 'a,
    Theme: 'a,
    Renderer: 'a + renderer::Renderer,
{
    fn from(gate: VisibilityGate<'a, Message, Theme, Renderer>) -> Self {
        Element::new(gate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::widget::{space, text};

    type Gate<'a> = VisibilityGate<'a, ()>;

    fn element(gate: Gate<'_>) -> Element<'_, ()> {
        gate.into()
    }

    #[test]
    fn a_frozen_gate_builds_no_child_tree_and_a_live_one_builds_one() {
        let frozen = element(Gate::frozen());
        assert!(frozen.as_widget().children().is_empty());
        let live = element(Gate::live(text("page")));
        assert_eq!(live.as_widget().children().len(), 1);
    }

    #[test]
    fn freezing_keeps_the_child_tree_of_the_last_live_content() {
        let live = element(Gate::live(space()));
        let mut tree = Tree::new(&live);
        assert_eq!(tree.children.len(), 1);

        let frozen = element(Gate::frozen());
        tree.diff(&frozen);
        assert_eq!(tree.children.len(), 1, "the tree survives a frozen frame");

        let again = element(Gate::live(space()));
        tree.diff(&again);
        assert_eq!(tree.children.len(), 1);
    }

    #[test]
    fn only_a_live_gate_reports_live() {
        assert!(Gate::live(space()).is_live());
        assert!(!Gate::frozen().is_live());
    }
}
