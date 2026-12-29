//! Kit component: a button that takes part in Tab / Shift+Tab focus traversal.
//!
//! iced 0.14 buttons never report themselves to focus operations, so keyboard focus only reached
//! text inputs. [`FocusButton`] wraps an iced [`Button`] (layout, drawing and pointer handling
//! stay the button's own) and adds focus state that `operation::focus_next` and
//! `focus_previous` visit. While focused, Enter or Space presses it and the palette focus ring is
//! drawn around it. Focus only arrives through focus operations, so a mouse click never shows the
//! ring; any pointer press clears it, the same way a text input loses focus.
//!
//! [`inert`] wraps content that must not take keyboard input or focus, such as the page under a
//! modal dialog. [`modal_panel`] wraps the dialog itself: it keeps [`move_focus`] inside it and lets
//! its owner see an Escape press that a text field in it used to lose focus.

use std::any::Any;
use std::ops::Range;

use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::operation::{Focusable, Outcome, Scrollable, TextInput};
use iced::advanced::widget::{tree, Id, Operation, Tree};
use iced::advanced::{mouse, overlay, renderer, Clipboard, Shell, Widget};
use iced::keyboard::{self, key::Named, Key, Modifiers};
use iced::widget::button::{self, Button};
use iced::{
    touch, Background, Color, Element, Event, Length, Padding, Rectangle, Size, Theme, Vector,
};

use crate::theme::Palette;

/// Corner radius of the ring when none is set; matches [`Palette::button`].
pub const DEFAULT_RING_RADIUS: f32 = 8.0;

/// Keyboard focus of one button.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FocusState {
    focused: bool,
}

/// What a focused button does with a key press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    /// Publish the press message and capture the key.
    Press,
    /// Capture the key without pressing (a held activation key repeating).
    Swallow,
    /// Focus was dropped; the key stays available to the owner (Escape also closes dialogs).
    Blur,
    /// Shift+F10 or the Menu key: open the context menu of the focused control.
    OpenContext,
    Ignore,
}

impl FocusState {
    pub fn is_focused(&self) -> bool {
        self.focused
    }

    /// Whether the ring is drawn. A disabled button never shows it.
    pub fn ring_visible(&self, enabled: bool) -> bool {
        self.focused && enabled
    }

    pub fn on_key(
        &mut self,
        key: &Key,
        modifiers: Modifiers,
        repeat: bool,
        enabled: bool,
    ) -> KeyAction {
        if !self.focused || !enabled {
            return KeyAction::Ignore;
        }
        if matches!(key, Key::Named(Named::Escape)) {
            self.focused = false;
            return KeyAction::Blur;
        }
        if is_context_key(key, modifiers) {
            return KeyAction::OpenContext;
        }
        if !is_activation(key, modifiers) {
            KeyAction::Ignore
        } else if repeat {
            KeyAction::Swallow
        } else {
            KeyAction::Press
        }
    }

    /// Any pointer press clears keyboard focus; returns whether it was focused.
    pub fn on_pointer_press(&mut self) -> bool {
        std::mem::take(&mut self.focused)
    }
}

impl Focusable for FocusState {
    fn is_focused(&self) -> bool {
        self.focused
    }

    fn focus(&mut self) {
        self.focused = true;
    }

    fn unfocus(&mut self) {
        self.focused = false;
    }
}

/// Shift+F10 or the dedicated Menu key, without Ctrl, Alt or the logo key.
pub fn is_context_key(key: &Key, modifiers: Modifiers) -> bool {
    if is_chord(modifiers) {
        return false;
    }
    match key {
        Key::Named(Named::ContextMenu) => true,
        Key::Named(Named::F10) => modifiers.shift(),
        _ => false,
    }
}

/// Whether a modifier that turns a key into a shortcut is held.
pub(crate) fn is_chord(modifiers: Modifiers) -> bool {
    modifiers.control() || modifiers.alt() || modifiers.logo()
}

/// Enter or Space without a shortcut modifier.
pub(crate) fn is_activation(key: &Key, modifiers: Modifiers) -> bool {
    if is_chord(modifiers) {
        return false;
    }
    match key {
        Key::Named(named) => matches!(named, Named::Enter | Named::Space),
        Key::Character(c) => c.as_str() == " ",
        Key::Unidentified => false,
    }
}

/// An iced [`Button`] that keyboard focus can reach. Mirrors the button builder.
pub struct FocusButton<'a, M, Renderer = iced::Renderer>
where
    Renderer: iced::advanced::Renderer,
{
    button: Button<'a, M, Theme, Renderer>,
    on_press: Option<M>,
    id: Option<Id>,
    on_context: Option<Box<dyn Fn(Rectangle) -> M + 'a>>,
    on_press_at: Option<Box<dyn Fn(Rectangle) -> M + 'a>>,
    palette: Palette,
    ring_radius: f32,
}

/// Shorthand for [`FocusButton::new`].
pub fn focus_button<'a, M, Renderer>(
    p: Palette,
    content: impl Into<Element<'a, M, Theme, Renderer>>,
) -> FocusButton<'a, M, Renderer>
where
    Renderer: iced::advanced::Renderer,
{
    FocusButton::new(p, content)
}

impl<'a, M, Renderer> FocusButton<'a, M, Renderer>
where
    Renderer: iced::advanced::Renderer,
{
    /// `p` supplies the focus ring colour.
    pub fn new(p: Palette, content: impl Into<Element<'a, M, Theme, Renderer>>) -> Self {
        Self {
            button: Button::new(content),
            on_press: None,
            id: None,
            on_context: None,
            on_press_at: None,
            palette: p,
            ring_radius: DEFAULT_RING_RADIUS,
        }
    }

    pub fn on_press(self, message: M) -> Self
    where
        M: Clone,
    {
        self.on_press_maybe(Some(message))
    }

    /// Without a message the button is disabled and focus traversal skips it.
    pub fn on_press_maybe(mut self, message: Option<M>) -> Self
    where
        M: Clone,
    {
        self.button = self.button.on_press_maybe(message.clone());
        self.on_press = message;
        self
    }

    pub fn width(mut self, width: impl Into<Length>) -> Self {
        self.button = self.button.width(width);
        self
    }

    pub fn height(mut self, height: impl Into<Length>) -> Self {
        self.button = self.button.height(height);
        self
    }

    pub fn padding(mut self, padding: impl Into<Padding>) -> Self {
        self.button = self.button.padding(padding);
        self
    }

    pub fn clip(mut self, clip: bool) -> Self {
        self.button = self.button.clip(clip);
        self
    }

    pub fn style(mut self, style: impl Fn(&Theme, button::Status) -> button::Style + 'a) -> Self {
        self.button = self.button.style(style);
        self
    }

    /// Lets `operation::focus(id)` target this button.
    pub fn id(mut self, id: impl Into<Id>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// Publishes the button bounds (window coordinates) when the focused button receives
    /// Shift+F10 or the Menu key, so a menu can anchor at the row.
    pub fn on_context(mut self, on_context: impl Fn(Rectangle) -> M + 'a) -> Self {
        self.on_context = Some(Box::new(on_context));
        self
    }

    /// Publishes the button bounds (window coordinates) instead of the `on_press` message when
    /// the button is pressed by pointer or by Enter or Space, so a menu can anchor at the button.
    /// The button still needs an `on_press` message to be enabled.
    pub fn on_press_at(mut self, on_press_at: impl Fn(Rectangle) -> M + 'a) -> Self {
        self.on_press_at = Some(Box::new(on_press_at));
        self
    }

    /// Corner radius of the focus ring; match the button's own border radius.
    pub fn ring_radius(mut self, radius: f32) -> Self {
        self.ring_radius = radius;
        self
    }

    fn enabled(&self) -> bool {
        self.on_press.is_some()
    }
}

impl<'a, M, Renderer> FocusButton<'a, M, Renderer>
where
    M: Clone + 'a,
    Renderer: iced::advanced::Renderer + 'a,
{
    fn inner(&self) -> &dyn Widget<M, Theme, Renderer> {
        &self.button
    }

    fn inner_mut(&mut self) -> &mut dyn Widget<M, Theme, Renderer> {
        &mut self.button
    }
}

pub(crate) fn is_pointer_press(event: &Event) -> bool {
    matches!(
        event,
        Event::Mouse(mouse::Event::ButtonPressed(_))
            | Event::Touch(touch::Event::FingerPressed { .. })
    )
}

/// Draws the focus ring of `palette` inside `bounds`.
///
/// Border only: the ring quad sits above the control, so the palette ring's glow shadow would tint
/// its face. The border is drawn inside the bounds, which keeps it clear of scrollable clipping.
pub(crate) fn draw_focus_ring<Renderer: iced::advanced::Renderer>(
    renderer: &mut Renderer,
    theme: &Theme,
    palette: Palette,
    bounds: Rectangle,
    radius: f32,
) {
    let border = (palette.focus_ring(radius))(theme).border;
    renderer.fill_quad(
        renderer::Quad {
            bounds,
            border,
            ..renderer::Quad::default()
        },
        Background::Color(Color::TRANSPARENT),
    );
}

impl<'a, M, Renderer> Widget<M, Theme, Renderer> for FocusButton<'a, M, Renderer>
where
    M: Clone + 'a,
    Renderer: iced::advanced::Renderer + 'a,
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<FocusState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(FocusState::default())
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(self.inner())]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(&[self.inner()]);
    }

    fn size(&self) -> Size<Length> {
        self.inner().size()
    }

    fn size_hint(&self) -> Size<Length> {
        self.inner().size_hint()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.inner_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        let state = tree.state.downcast_mut::<FocusState>();
        if self.enabled() {
            operation.focusable(self.id.as_ref(), layout.bounds(), state);
        } else {
            state.unfocus();
        }
        self.inner_mut()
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
        shell: &mut Shell<'_, M>,
        viewport: &Rectangle,
    ) {
        let enabled = self.enabled();
        let state = tree.state.downcast_mut::<FocusState>();
        if (!enabled && state.is_focused()) || (is_pointer_press(event) && state.on_pointer_press())
        {
            state.unfocus();
            shell.request_redraw();
        }

        let left_press = matches!(
            event,
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
        );
        if let (true, true, Some(on_press_at)) = (enabled, left_press, &self.on_press_at) {
            if cursor.is_over(layout.bounds()) {
                shell.publish(on_press_at(layout.bounds()));
                shell.capture_event();
                return;
            }
        }

        self.inner_mut().update(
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

        if let Event::Keyboard(keyboard::Event::KeyPressed {
            key,
            modifiers,
            repeat,
            ..
        }) = event
        {
            let state = tree.state.downcast_mut::<FocusState>();
            match state.on_key(key, *modifiers, *repeat, enabled) {
                KeyAction::Press => {
                    if let Some(on_press_at) = &self.on_press_at {
                        shell.publish(on_press_at(layout.bounds()));
                    } else if let Some(message) = &self.on_press {
                        shell.publish(message.clone());
                    }
                    shell.capture_event();
                }
                KeyAction::Swallow => shell.capture_event(),
                KeyAction::Blur => shell.request_redraw(),
                KeyAction::OpenContext => {
                    if let Some(on_context) = &self.on_context {
                        shell.publish(on_context(layout.bounds()));
                        shell.capture_event();
                    }
                }
                KeyAction::Ignore => {}
            }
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
        self.inner().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
        if !tree
            .state
            .downcast_ref::<FocusState>()
            .ring_visible(self.enabled())
        {
            return;
        }
        draw_focus_ring(
            renderer,
            theme,
            self.palette,
            layout.bounds(),
            self.ring_radius,
        );
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.inner()
            .mouse_interaction(&tree.children[0], layout, cursor, viewport, renderer)
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, M, Theme, Renderer>> {
        self.inner_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

impl<'a, M, Renderer> From<FocusButton<'a, M, Renderer>> for Element<'a, M, Theme, Renderer>
where
    M: Clone + 'a,
    Renderer: iced::advanced::Renderer + 'a,
{
    fn from(button: FocusButton<'a, M, Renderer>) -> Self {
        Element::new(button)
    }
}

/// Wraps `content` so it takes no keyboard input and no keyboard focus: key and input-method
/// events are not delivered to it, and focus operations pass over its widgets. Those keep the
/// focus they had, so closing a dialog returns to the control that opened it. Every other event
/// and operation passes through.
pub fn inert<'a, M, Th, Renderer>(
    content: impl Into<Element<'a, M, Th, Renderer>>,
) -> Element<'a, M, Th, Renderer>
where
    M: 'a,
    Th: 'a,
    Renderer: iced::advanced::Renderer + 'a,
{
    inert_when(true, content)
}

/// [`inert`] while `inert` holds, a plain wrapper otherwise. Keep it around content that a dialog
/// covers from time to time: the widget tree then has the same shape with and without the dialog,
/// so scroll offsets, charts and text cursors survive opening and closing it.
pub fn inert_when<'a, M, Th, Renderer>(
    inert: bool,
    content: impl Into<Element<'a, M, Th, Renderer>>,
) -> Element<'a, M, Th, Renderer>
where
    M: 'a,
    Th: 'a,
    Renderer: iced::advanced::Renderer + 'a,
{
    Element::new(KeyFilter {
        content: content.into(),
        keys: if inert {
            Keys::Blocked
        } else {
            Keys::Delivered
        },
    })
}

/// Wraps the panel of a modal dialog. [`move_focus`] cycles only through the controls inside it,
/// wherever in the window the dialog is hosted. An Escape press that a widget in `content`
/// captured is reported as not captured, so the dialog can still close: an iced text field
/// captures Escape only to lose focus. Open menus receive keys as overlays, which this does not
/// touch, so an Escape that closes a menu stays captured.
pub fn modal_panel<'a, M, Th, Renderer>(
    content: impl Into<Element<'a, M, Th, Renderer>>,
) -> Element<'a, M, Th, Renderer>
where
    M: 'a,
    Th: 'a,
    Renderer: iced::advanced::Renderer + 'a,
{
    Element::new(KeyFilter {
        content: content.into(),
        keys: Keys::ModalPanel,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Keys {
    Delivered,
    Blocked,
    ModalPanel,
}

struct KeyFilter<'a, M, Th, Renderer> {
    content: Element<'a, M, Th, Renderer>,
    keys: Keys,
}

fn is_escape_press(event: &Event) -> bool {
    matches!(
        event,
        Event::Keyboard(keyboard::Event::KeyPressed {
            key: Key::Named(Named::Escape),
            ..
        })
    )
}

impl<M, Th, Renderer> Widget<M, Th, Renderer> for KeyFilter<'_, M, Th, Renderer>
where
    Renderer: iced::advanced::Renderer,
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

    fn size_hint(&self) -> Size<Length> {
        self.content.as_widget().size_hint()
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
        let mut without_focus;
        let operation: &mut dyn Operation = if self.keys == Keys::Blocked {
            without_focus = WithoutFocus(operation);
            &mut without_focus
        } else {
            operation
        };
        let panel = self.keys == Keys::ModalPanel;
        if panel {
            operation.custom(None, layout.bounds(), &mut ModalEdge::Enter);
        }
        self.content
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
        if panel {
            operation.custom(None, layout.bounds(), &mut ModalEdge::Exit);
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
        shell: &mut Shell<'_, M>,
        viewport: &Rectangle,
    ) {
        if self.keys == Keys::Blocked && matches!(event, Event::Keyboard(_) | Event::InputMethod(_))
        {
            return;
        }
        let tree = &mut tree.children[0];
        let content = self.content.as_widget_mut();
        if self.keys != Keys::ModalPanel || !is_escape_press(event) {
            content.update(
                tree, event, layout, cursor, renderer, clipboard, shell, viewport,
            );
            return;
        }
        let mut messages = Vec::new();
        let mut inner = Shell::new(&mut messages);
        content.update(
            tree, event, layout, cursor, renderer, clipboard, &mut inner, viewport,
        );
        if inner.is_layout_invalid() {
            shell.invalidate_layout();
        }
        if inner.are_widgets_invalid() {
            shell.invalidate_widgets();
        }
        for message in messages {
            shell.publish(message);
        }
        shell.request_redraw();
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Th,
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

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, M, Th, Renderer>> {
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

/// Moves keyboard focus one control on, or back when `backwards`, going round at the ends.
/// iced's own `focus_next` and `focus_previous` leave nothing focused for one press there.
/// While a [`modal_panel`] is shown, only its controls take part.
pub fn move_focus<T: Send + 'static>(backwards: bool) -> Box<dyn Operation<T>> {
    Box::new(FocusScan {
        backwards,
        ..FocusScan::default()
    })
}

/// What [`modal_panel`] tells focus operations before and after its content.
#[derive(Debug, Clone, Copy)]
enum ModalEdge {
    Enter,
    Exit,
}

/// Counts the focusable controls, then chains to [`FocusAt`].
#[derive(Default)]
struct FocusScan {
    backwards: bool,
    total: usize,
    focused: Vec<usize>,
    /// Panels not yet left: their number and the position of their first control.
    open: Vec<(usize, usize)>,
    entered: usize,
    /// Controls of the panel entered last, which is the innermost and topmost one.
    modal: Option<Range<usize>>,
}

impl FocusScan {
    fn target(&self) -> Option<usize> {
        let scope = self.modal.clone().unwrap_or(0..self.total);
        let len = scope.len();
        if len == 0 {
            return None;
        }
        let focused = self.focused.iter().rfind(|at| scope.contains(at));
        let position = focused.map(|at| at - scope.start);
        let next = if self.backwards {
            position.unwrap_or(0) + len - 1
        } else {
            position.map_or(0, |at| at + 1)
        };
        Some(scope.start + next % len)
    }
}

impl<T> Operation<T> for FocusScan {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<T>)) {
        operate(self);
    }

    fn focusable(&mut self, _id: Option<&Id>, _bounds: Rectangle, state: &mut dyn Focusable) {
        if state.is_focused() {
            self.focused.push(self.total);
        }
        self.total += 1;
    }

    fn custom(&mut self, _id: Option<&Id>, _bounds: Rectangle, state: &mut dyn Any) {
        match state.downcast_ref::<ModalEdge>() {
            Some(ModalEdge::Enter) => {
                self.entered += 1;
                self.open.push((self.entered, self.total));
            }
            Some(ModalEdge::Exit) => {
                if let Some((panel, first)) = self.open.pop() {
                    if panel == self.entered {
                        self.modal = Some(first..self.total);
                    }
                }
            }
            None => {}
        }
    }

    fn finish(&self) -> Outcome<T> {
        Outcome::Chain(Box::new(FocusAt {
            target: self.target(),
            current: 0,
        }))
    }
}

/// Focuses the control at one position in traversal order and unfocuses the others.
struct FocusAt {
    target: Option<usize>,
    current: usize,
}

impl<T> Operation<T> for FocusAt {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<T>)) {
        operate(self);
    }

    fn focusable(&mut self, _id: Option<&Id>, _bounds: Rectangle, state: &mut dyn Focusable) {
        if self.target == Some(self.current) {
            state.focus();
        } else {
            state.unfocus();
        }
        self.current += 1;
    }
}

/// Forwards an operation, except that focusable widgets are not offered to it and a dialog
/// inside does not limit [`move_focus`].
struct WithoutFocus<'o>(&'o mut dyn Operation);

impl Operation for WithoutFocus<'_> {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        self.0
            .traverse(&mut |operation| operate(&mut WithoutFocus(operation)));
    }

    fn container(&mut self, id: Option<&Id>, bounds: Rectangle) {
        self.0.container(id, bounds);
    }

    fn scrollable(
        &mut self,
        id: Option<&Id>,
        bounds: Rectangle,
        content_bounds: Rectangle,
        translation: Vector,
        state: &mut dyn Scrollable,
    ) {
        self.0
            .scrollable(id, bounds, content_bounds, translation, state);
    }

    fn focusable(&mut self, _id: Option<&Id>, _bounds: Rectangle, _state: &mut dyn Focusable) {}

    fn text_input(&mut self, id: Option<&Id>, bounds: Rectangle, state: &mut dyn TextInput) {
        self.0.text_input(id, bounds, state);
    }

    fn text(&mut self, id: Option<&Id>, bounds: Rectangle, text: &str) {
        self.0.text(id, bounds, text);
    }

    fn custom(&mut self, id: Option<&Id>, bounds: Rectangle, state: &mut dyn Any) {
        if !state.is::<ModalEdge>() {
            self.0.custom(id, bounds, state);
        }
    }

    fn finish(&self) -> Outcome<()> {
        self.0.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::advanced::clipboard;
    use iced::keyboard::key::{NativeCode, Physical};
    use iced::keyboard::Location;
    use iced::widget::{column, text_input};

    type TestElement<'a> = Element<'a, &'static str, Theme, ()>;

    fn palette() -> Palette {
        Palette::default()
    }

    fn key(key: Key, repeat: bool) -> Event {
        Event::Keyboard(keyboard::Event::KeyPressed {
            key: key.clone(),
            modified_key: key,
            physical_key: Physical::Unidentified(NativeCode::Unidentified),
            location: Location::Standard,
            modifiers: Modifiers::empty(),
            text: None,
            repeat,
        })
    }

    fn enter() -> Event {
        key(Key::Named(Named::Enter), false)
    }

    fn named(id: &'static str, message: Option<&'static str>) -> TestElement<'static> {
        focus_button(palette(), iced::widget::text(id))
            .id(id)
            .on_press_maybe(message)
            .into()
    }

    /// A widget tree laid out with the null renderer, driven the way the runtime drives it.
    struct Harness<'a> {
        root: TestElement<'a>,
        tree: Tree,
        node: layout::Node,
    }

    impl<'a> Harness<'a> {
        fn new(root: TestElement<'a>) -> Self {
            let mut root = root;
            let mut tree = Tree::new(&root);
            let limits = layout::Limits::new(Size::ZERO, Size::new(400.0, 400.0));
            let node = root.as_widget_mut().layout(&mut tree, &(), &limits);
            Self { root, tree, node }
        }

        fn run(&mut self, operation: impl Operation + 'static) {
            let mut current: Box<dyn Operation> = Box::new(operation);
            loop {
                self.root.as_widget_mut().operate(
                    &mut self.tree,
                    Layout::new(&self.node),
                    &(),
                    current.as_mut(),
                );
                match current.finish() {
                    Outcome::Chain(next) => current = next,
                    Outcome::None | Outcome::Some(()) => break,
                }
            }
        }

        fn tab(&mut self) {
            self.run(move_focus::<()>(false));
        }

        fn shift_tab(&mut self) {
            self.run(move_focus::<()>(true));
        }

        /// Ids of the focused widgets, in tree order.
        fn focused(&mut self) -> Vec<String> {
            struct Collect(Vec<String>);
            impl Operation for Collect {
                fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
                    operate(self);
                }
                fn focusable(&mut self, id: Option<&Id>, _: Rectangle, state: &mut dyn Focusable) {
                    if state.is_focused() {
                        self.0.push(format!("{:?}", id));
                    }
                }
            }
            let mut collect = Collect(Vec::new());
            self.root.as_widget_mut().operate(
                &mut self.tree,
                Layout::new(&self.node),
                &(),
                &mut collect,
            );
            collect.0
        }

        fn send(&mut self, event: Event) -> Vec<&'static str> {
            let mut messages = Vec::new();
            let mut shell = Shell::new(&mut messages);
            self.root.as_widget_mut().update(
                &mut self.tree,
                &event,
                Layout::new(&self.node),
                mouse::Cursor::Unavailable,
                &(),
                &mut clipboard::Null,
                &mut shell,
                &Rectangle::with_size(Size::new(400.0, 400.0)),
            );
            messages
        }
    }

    fn id_text(id: &'static str) -> String {
        format!("{:?}", Some(&Id::from(id)))
    }

    #[test]
    fn context_chords_open_the_menu_only_while_focused_and_enabled() {
        let mut state = FocusState::default();
        let menu = Key::Named(Named::ContextMenu);
        let f10 = Key::Named(Named::F10);
        assert_eq!(
            state.on_key(&menu, Modifiers::empty(), false, true),
            KeyAction::Ignore
        );
        state.focus();
        assert_eq!(
            state.on_key(&menu, Modifiers::empty(), false, true),
            KeyAction::OpenContext
        );
        assert_eq!(
            state.on_key(&f10, Modifiers::SHIFT, false, true),
            KeyAction::OpenContext
        );
        assert_eq!(
            state.on_key(&f10, Modifiers::empty(), false, true),
            KeyAction::Ignore
        );
        for chord in [Modifiers::CTRL, Modifiers::ALT, Modifiers::LOGO] {
            assert_eq!(
                state.on_key(&f10, Modifiers::SHIFT | chord, false, true),
                KeyAction::Ignore
            );
            assert_eq!(state.on_key(&menu, chord, false, true), KeyAction::Ignore);
        }
        assert_eq!(
            state.on_key(&menu, Modifiers::empty(), false, false),
            KeyAction::Ignore
        );
    }

    #[test]
    fn the_context_hook_publishes_while_focused() {
        let root: TestElement<'_> = focus_button(palette(), iced::widget::text("a"))
            .on_press("press")
            .on_context(|_| "context")
            .into();
        let mut ui = Harness::new(root);
        assert!(ui
            .send(key(Key::Named(Named::ContextMenu), false))
            .is_empty());
        ui.tab();
        assert_eq!(
            ui.send(key(Key::Named(Named::ContextMenu), false)),
            vec!["context"]
        );
    }

    #[test]
    fn enter_and_space_press_only_while_focused() {
        let mut state = FocusState::default();
        let none = Modifiers::empty();
        let enter = Key::Named(Named::Enter);
        let space = Key::Named(Named::Space);
        assert_eq!(state.on_key(&enter, none, false, true), KeyAction::Ignore);
        state.focus();
        assert_eq!(state.on_key(&enter, none, false, true), KeyAction::Press);
        assert_eq!(state.on_key(&space, none, false, true), KeyAction::Press);
        assert_eq!(
            state.on_key(&Key::Character(" ".into()), none, false, true),
            KeyAction::Press
        );
        assert_eq!(state.on_key(&enter, none, true, true), KeyAction::Swallow);
        assert_eq!(
            state.on_key(&enter, Modifiers::CTRL, false, true),
            KeyAction::Ignore
        );
        assert_eq!(
            state.on_key(&Key::Named(Named::Tab), none, false, true),
            KeyAction::Ignore
        );
    }

    #[test]
    fn escape_blurs_without_claiming_the_key() {
        let mut state = FocusState::default();
        state.focus();
        assert_eq!(
            state.on_key(&Key::Named(Named::Escape), Modifiers::empty(), false, true),
            KeyAction::Blur
        );
        assert!(!state.is_focused());
    }

    #[test]
    fn disabled_buttons_neither_press_nor_show_the_ring() {
        let mut state = FocusState::default();
        state.focus();
        assert!(!state.ring_visible(false));
        assert_eq!(
            state.on_key(&Key::Named(Named::Enter), Modifiers::empty(), false, false),
            KeyAction::Ignore
        );
        assert!(state.ring_visible(true));
    }

    #[test]
    fn a_pointer_press_clears_focus_and_never_sets_it() {
        let mut state = FocusState::default();
        assert!(!state.on_pointer_press());
        assert!(!state.ring_visible(true));
        state.focus();
        assert!(state.on_pointer_press());
        assert!(!state.ring_visible(true));
    }

    #[test]
    fn tab_walks_buttons_and_inputs_in_tree_order_skipping_disabled() {
        let root: TestElement<'_> = column![
            named("first", Some("first")),
            text_input("", "").id("input").on_input(|_| "typed"),
            named("disabled", None),
            named("last", Some("last")),
        ]
        .into();
        let mut ui = Harness::new(root);
        assert!(ui.focused().is_empty());
        ui.tab();
        assert_eq!(ui.focused(), vec![id_text("first")]);
        ui.tab();
        assert_eq!(ui.focused(), vec![id_text("input")]);
        ui.tab();
        assert_eq!(ui.focused(), vec![id_text("last")]);
        ui.shift_tab();
        assert_eq!(ui.focused(), vec![id_text("input")]);
    }

    #[test]
    fn focus_goes_round_at_both_ends_without_a_step_outside() {
        let root: TestElement<'_> = column![named("a", Some("a")), named("b", Some("b"))].into();
        let mut ui = Harness::new(root);
        ui.shift_tab();
        assert_eq!(ui.focused(), vec![id_text("b")]);
        ui.tab();
        assert_eq!(ui.focused(), vec![id_text("a")]);
        ui.shift_tab();
        assert_eq!(ui.focused(), vec![id_text("b")]);
    }

    #[test]
    fn focused_button_presses_on_enter_and_a_click_clears_it() {
        let root: TestElement<'_> = column![named("a", Some("a")), named("b", Some("b"))].into();
        let mut ui = Harness::new(root);
        assert!(ui.send(enter()).is_empty(), "nothing focused yet");
        ui.tab();
        ui.tab();
        assert_eq!(ui.send(enter()), vec!["b"]);
        assert_eq!(ui.send(key(Key::Named(Named::Space), false)), vec!["b"]);
        assert!(ui.send(key(Key::Named(Named::Space), true)).is_empty());
        ui.send(Event::Mouse(mouse::Event::ButtonPressed(
            mouse::Button::Left,
        )));
        assert!(ui.focused().is_empty());
        assert!(ui.send(enter()).is_empty());
    }

    #[test]
    fn inert_content_is_skipped_by_focus_and_keys() {
        let root: TestElement<'_> = column![
            inert(column![named("under", Some("under"))]),
            named("dialog", Some("dialog")),
        ]
        .into();
        let mut ui = Harness::new(root);
        ui.tab();
        assert_eq!(ui.focused(), vec![id_text("dialog")]);
        assert_eq!(ui.send(enter()), vec!["dialog"]);
    }

    #[test]
    fn inert_content_keeps_its_focus_without_reacting_to_it() {
        let mut under = Harness::new(column![named("under", Some("under"))].into());
        under.tab();
        let tree = std::mem::replace(&mut under.tree, Tree::empty());
        let root: TestElement<'_> = inert(column![named("under", Some("under"))]);
        let mut ui = Harness::new(root);
        // Reuse the focused state, as the runtime does when the page gains a modal on top.
        ui.tree.children[0] = tree;
        assert!(ui.send(enter()).is_empty());
        ui.tab();
        assert!(ui.focused().is_empty());
        under.tree = std::mem::replace(&mut ui.tree.children[0], Tree::empty());
        assert_eq!(under.focused(), vec![id_text("under")]);
    }
}
