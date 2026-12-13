//! Kit component: reports a right press with the pointer position inside its content.
//!
//! `mouse_area` only knows the position through `on_move`, which publishes a message for every
//! pointer movement and so runs a full application update per move. This wrapper reads the
//! position from the press itself and publishes nothing else.

use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::{tree, Operation, Tree};
use iced::advanced::{mouse, overlay, renderer, Clipboard, Shell, Widget};
use iced::keyboard;
use iced::{Element, Event, Length, Point, Rectangle, Size, Vector};

use super::focus_button::is_context_key;

/// How a context menu was requested.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ContextTrigger {
    /// Right press at this window position.
    Pointer(Point),
    /// Shift+F10 or the Menu key; the bounds of the control that handled it.
    Key(Rectangle),
}

impl ContextTrigger {
    /// Where a menu opened by this trigger anchors: the pointer, or the bottom-left corner of the
    /// control.
    pub fn anchor_point(self) -> Point {
        match self {
            Self::Pointer(point) => point,
            Self::Key(bounds) => Point::new(bounds.x, bounds.y + bounds.height),
        }
    }
}

/// Wraps `content`; a right press that nothing inside captured publishes
/// `on_right_press(position)` with the pointer position in window coordinates, which is what
/// a pointer-anchored popup needs.
pub struct ContextArea<'a, Message, Theme = iced::Theme, Renderer = iced::Renderer> {
    content: Element<'a, Message, Theme, Renderer>,
    on_right_press: Box<dyn Fn(Point) -> Message + 'a>,
    on_key: Option<Box<dyn Fn(Rectangle) -> Message + 'a>>,
}

impl<'a, Message, Theme, Renderer> ContextArea<'a, Message, Theme, Renderer> {
    pub fn new(
        content: impl Into<Element<'a, Message, Theme, Renderer>>,
        on_right_press: impl Fn(Point) -> Message + 'a,
    ) -> Self {
        Self {
            content: content.into(),
            on_right_press: Box::new(on_right_press),
            on_key: None,
        }
    }

    /// Also publishes the content bounds on Shift+F10 or the Menu key that nothing inside
    /// captured. The area does not track focus, so enable this only on the row the keyboard
    /// currently addresses (a selected row).
    pub fn on_key(mut self, on_key: impl Fn(Rectangle) -> Message + 'a) -> Self {
        self.on_key = Some(Box::new(on_key));
        self
    }
}

/// Whether `event` is a right press that should open a menu at `cursor`, and where.
fn right_press_at(event: &Event, cursor: mouse::Cursor, bounds: Rectangle) -> Option<Point> {
    match event {
        Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)) => {
            cursor.position_over(bounds)
        }
        _ => None,
    }
}

/// Whether `event` is Shift+F10 or the Menu key.
fn is_context_chord(event: &Event) -> bool {
    matches!(
        event,
        Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, repeat: false, .. })
            if is_context_key(key, *modifiers)
    )
}

impl<Message, Theme, Renderer> Widget<Message, Theme, Renderer>
    for ContextArea<'_, Message, Theme, Renderer>
where
    Renderer: renderer::Renderer,
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::stateless()
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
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
        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
        if shell.is_event_captured() {
            return;
        }
        if let Some(position) = right_press_at(event, cursor, layout.bounds()) {
            shell.publish((self.on_right_press)(position));
            shell.capture_event();
        }
        if let Some(on_key) = &self.on_key {
            if is_context_chord(event) {
                shell.publish(on_key(layout.bounds()));
                shell.capture_event();
            }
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
        self.content.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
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
        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, Renderer>> {
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

impl<'a, Message, Theme, Renderer> From<ContextArea<'a, Message, Theme, Renderer>>
    for Element<'a, Message, Theme, Renderer>
where
    Message: 'a,
    Theme: 'a,
    Renderer: 'a + renderer::Renderer,
{
    fn from(area: ContextArea<'a, Message, Theme, Renderer>) -> Self {
        Element::new(area)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOUNDS: Rectangle = Rectangle {
        x: 10.0,
        y: 20.0,
        width: 100.0,
        height: 40.0,
    };

    fn press(button: mouse::Button) -> Event {
        Event::Mouse(mouse::Event::ButtonPressed(button))
    }

    #[test]
    fn a_right_press_inside_reports_the_window_position() {
        let cursor = mouse::Cursor::Available(Point::new(30.0, 25.0));
        assert_eq!(
            right_press_at(&press(mouse::Button::Right), cursor, BOUNDS),
            Some(Point::new(30.0, 25.0))
        );
    }

    fn key_press(key: keyboard::Key, modifiers: keyboard::Modifiers) -> Event {
        Event::Keyboard(keyboard::Event::KeyPressed {
            key: key.clone(),
            modified_key: key,
            physical_key: keyboard::key::Physical::Unidentified(
                keyboard::key::NativeCode::Unidentified,
            ),
            location: keyboard::Location::Standard,
            modifiers,
            text: None,
            repeat: false,
        })
    }

    #[test]
    fn shift_f10_and_the_menu_key_are_context_chords() {
        use keyboard::key::Named;
        use keyboard::{Key, Modifiers};
        assert!(is_context_chord(&key_press(
            Key::Named(Named::F10),
            Modifiers::SHIFT
        )));
        assert!(is_context_chord(&key_press(
            Key::Named(Named::ContextMenu),
            Modifiers::empty()
        )));
        assert!(!is_context_chord(&key_press(
            Key::Named(Named::F10),
            Modifiers::empty()
        )));
        assert!(!is_context_chord(&key_press(
            Key::Named(Named::F10),
            Modifiers::SHIFT | Modifiers::CTRL
        )));
    }

    #[test]
    fn a_key_trigger_anchors_at_the_bottom_left_of_the_control() {
        assert_eq!(
            ContextTrigger::Key(BOUNDS).anchor_point(),
            Point::new(10.0, 60.0)
        );
        assert_eq!(
            ContextTrigger::Pointer(Point::new(1.0, 2.0)).anchor_point(),
            Point::new(1.0, 2.0)
        );
    }

    #[test]
    fn other_buttons_and_presses_outside_are_ignored() {
        let inside = mouse::Cursor::Available(Point::new(30.0, 25.0));
        let outside = mouse::Cursor::Available(Point::new(300.0, 25.0));
        assert_eq!(
            right_press_at(&press(mouse::Button::Left), inside, BOUNDS),
            None
        );
        assert_eq!(
            right_press_at(&press(mouse::Button::Right), outside, BOUNDS),
            None
        );
        assert_eq!(
            right_press_at(
                &press(mouse::Button::Right),
                mouse::Cursor::Unavailable,
                BOUNDS
            ),
            None
        );
    }
}
