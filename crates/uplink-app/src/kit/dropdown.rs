//! Kit component: a dropdown that takes part in Tab focus traversal.
//!
//! iced's pick list never reports itself to focus operations and keeps its open state private, so
//! it cannot be opened or used by keyboard. [`Dropdown`] draws and lays out the closed control
//! with the pick list itself, but owns the open state and the menu, which copies the look of the
//! pick list's menu. While focused, Space, Enter or an arrow key opens it. In the open menu the
//! arrow keys, Home and End move the highlight, Enter or Space picks it, Escape closes the menu
//! and Tab closes it and moves on. It mirrors the pick list builder.

use std::borrow::Borrow;
use std::cell::Cell;
use std::rc::Rc;

use iced::advanced::layout::{self, Layout};
use iced::advanced::text::{self, Text};
use iced::advanced::widget::operation::scrollable::AbsoluteOffset;
use iced::advanced::widget::operation::{Focusable, Scrollable as ScrollState};
use iced::advanced::widget::{tree, Id, Operation, Tree};
use iced::advanced::{mouse, overlay, renderer, Clipboard, Overlay, Shell, Widget};
use iced::keyboard::key::Named;
use iced::overlay::menu;
use iced::widget::pick_list::{self, PickList};
use iced::widget::Scrollable;
use iced::{
    alignment, border, touch, window, Element, Event, Length, Padding, Pixels, Point, Rectangle,
    Size, Theme, Vector,
};

use crate::kit::focus_button::{draw_focus_ring, is_pointer_press, FocusState};
use crate::kit::key_stop::KeyPress;
use crate::theme::Palette;

/// Corner radius of the ring; matches [`Palette::pick_list`].
const RING_RADIUS: f32 = 6.0;

/// The options, shared between the pick list and the menu without copying them.
struct Shared<L>(Rc<L>);

impl<T, L: Borrow<[T]>> Borrow<[T]> for Shared<L> {
    fn borrow(&self) -> &[T] {
        (*self.0).borrow()
    }
}

type OnSelect<'a, T, M> = Rc<dyn Fn(T) -> M + 'a>;
type MenuStyle<'a> = Box<dyn Fn(&Theme) -> menu::Style + 'a>;

pub struct Dropdown<'a, T, L, V, M, Renderer = iced::Renderer>
where
    T: ToString + PartialEq + Clone,
    L: Borrow<[T]> + 'a,
    V: Borrow<T> + 'a,
    Renderer: text::Renderer,
{
    face: PickList<'a, T, Shared<L>, V, M, Theme, Renderer>,
    options: Shared<L>,
    selected: Option<usize>,
    on_select: OnSelect<'a, T, M>,
    /// Tells the style of the face that the menu is open, which the pick list does not know.
    shows_open: Rc<Cell<bool>>,
    menu_style: MenuStyle<'a>,
    padding: Padding,
    text_size: Option<Pixels>,
    palette: Palette,
    id: Option<Id>,
}

/// Shorthand for [`Dropdown::new`].
pub fn dropdown<'a, T, L, V, M, Renderer>(
    p: Palette,
    options: L,
    selected: Option<V>,
    on_select: impl Fn(T) -> M + 'a,
) -> Dropdown<'a, T, L, V, M, Renderer>
where
    T: ToString + PartialEq + Clone + 'a,
    L: Borrow<[T]> + 'a,
    V: Borrow<T> + 'a,
    M: Clone + 'a,
    Renderer: text::Renderer,
{
    Dropdown::new(p, options, selected, on_select)
}

impl<'a, T, L, V, M, Renderer> Dropdown<'a, T, L, V, M, Renderer>
where
    T: ToString + PartialEq + Clone + 'a,
    L: Borrow<[T]> + 'a,
    V: Borrow<T> + 'a,
    M: Clone + 'a,
    Renderer: text::Renderer,
{
    pub fn new(
        p: Palette,
        options: L,
        selected: Option<V>,
        on_select: impl Fn(T) -> M + 'a,
    ) -> Self {
        let options = Rc::new(options);
        let index = selected.as_ref().and_then(|value| {
            let list: &[T] = (*options).borrow();
            list.iter().position(|option| option == value.borrow())
        });
        let on_select: OnSelect<'a, T, M> = Rc::new(on_select);
        let from_wheel = Rc::clone(&on_select);
        let shows_open = Rc::new(Cell::new(false));
        let is_open = Rc::clone(&shows_open);
        let style = p.pick_list();
        let padding = iced::widget::button::DEFAULT_PADDING;
        let face = PickList::new(Shared(Rc::clone(&options)), selected, move |option| {
            from_wheel(option)
        })
        .padding(padding)
        .style(move |theme: &Theme, status| {
            let status = if is_open.get() {
                pick_list::Status::Opened {
                    is_hovered: status == pick_list::Status::Hovered,
                }
            } else {
                status
            };
            style(theme, status)
        });
        Self {
            face,
            options: Shared(options),
            selected: index,
            on_select,
            shows_open,
            menu_style: Box::new(p.menu()),
            padding,
            text_size: None,
            palette: p,
            id: None,
        }
    }

    pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.face = self.face.placeholder(placeholder);
        self
    }

    pub fn width(mut self, width: impl Into<Length>) -> Self {
        self.face = self.face.width(width);
        self
    }

    pub fn padding(mut self, padding: impl Into<Padding>) -> Self {
        self.padding = padding.into();
        self.face = self.face.padding(self.padding);
        self
    }

    pub fn text_size(mut self, size: impl Into<Pixels>) -> Self {
        let size = size.into();
        self.text_size = Some(size);
        self.face = self.face.text_size(size);
        self
    }

    /// Lets `operation::focus(id)` target this dropdown.
    pub fn id(mut self, id: impl Into<Id>) -> Self {
        self.id = Some(id.into());
        self
    }

    fn list(&self) -> &[T] {
        self.options.borrow()
    }

    /// Without options there is nothing to choose, so keyboard focus skips it.
    fn enabled(&self) -> bool {
        !self.list().is_empty()
    }

    fn face(&self) -> &dyn Widget<M, Theme, Renderer>
    where
        Renderer: 'a,
    {
        &self.face
    }

    fn face_mut(&mut self) -> &mut dyn Widget<M, Theme, Renderer>
    where
        Renderer: 'a,
    {
        &mut self.face
    }
}

/// Focus and menu state. The cells let the menu and its list share it.
#[derive(Default)]
struct State {
    focus: Cell<FocusState>,
    open: Cell<bool>,
    highlighted: Cell<Option<usize>>,
    /// The keyboard moved the highlight, so the menu has to scroll to it.
    reveal: Cell<bool>,
}

/// What an open menu does with a key press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MenuKey {
    Pick(usize),
    Captured,
    /// The key stays available to the page.
    Ignored,
}

impl State {
    fn open(&self, selected: Option<usize>) {
        self.open.set(true);
        self.highlighted.set(selected);
    }

    fn unfocus_on_pointer(&self) -> bool {
        let mut focus = self.focus.get();
        let was_focused = focus.on_pointer_press();
        self.focus.set(focus);
        was_focused
    }

    fn highlight(&self, index: usize) {
        self.highlighted.set(Some(index));
        self.reveal.set(true);
    }

    /// Handles a key press while the menu is open over `count` options.
    fn menu_key(&self, press: KeyPress<'_>, count: usize) -> MenuKey {
        if press.activates() {
            // A held key that opened the menu must not go on to pick from it.
            if press.repeat {
                return MenuKey::Captured;
            }
            self.open.set(false);
            return match self.highlighted.get().filter(|index| *index < count) {
                Some(index) => MenuKey::Pick(index),
                None => MenuKey::Captured,
            };
        }
        let Some(key) = press.named() else {
            return MenuKey::Ignored;
        };
        let current = self.highlighted.get().filter(|index| *index < count);
        let last = count.saturating_sub(1);
        match key {
            Named::ArrowDown => {
                self.highlight(current.map_or(0, |i| if i >= last { 0 } else { i + 1 }));
            }
            Named::ArrowUp => {
                self.highlight(current.map_or(last, |i| if i == 0 { last } else { i - 1 }));
            }
            Named::Home => self.highlight(0),
            Named::End => self.highlight(last),
            Named::Escape => self.open.set(false),
            Named::Tab => {
                self.open.set(false);
                return MenuKey::Ignored;
            }
            _ => {}
        }
        MenuKey::Captured
    }
}

impl Focusable for State {
    fn is_focused(&self) -> bool {
        self.focus.get().is_focused()
    }

    fn focus(&mut self) {
        self.focus.get_mut().focus();
    }

    fn unfocus(&mut self) {
        self.focus.get_mut().unfocus();
    }
}

fn is_primary_press(event: &Event) -> bool {
    matches!(
        event,
        Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
            | Event::Touch(touch::Event::FingerPressed { .. })
    )
}

impl<'a, T, L, V, M, Renderer> Widget<M, Theme, Renderer> for Dropdown<'a, T, L, V, M, Renderer>
where
    T: ToString + PartialEq + Clone + 'a,
    L: Borrow<[T]> + 'a,
    V: Borrow<T> + 'a,
    M: Clone + 'a,
    Renderer: text::Renderer + 'a,
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

    /// The face, then the menu, which only has content while it is open.
    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(self.face()), Tree::empty()]
    }

    fn diff(&self, tree: &mut Tree) {
        if let [face, _menu] = tree.children.as_mut_slice() {
            face.diff(self.face());
        } else {
            tree.children = self.children();
        }
    }

    fn size(&self) -> Size<Length> {
        self.face().size()
    }

    fn size_hint(&self) -> Size<Length> {
        self.face().size_hint()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.face_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        _renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        let state = tree.state.downcast_mut::<State>();
        if self.enabled() {
            operation.focusable(self.id.as_ref(), layout.bounds(), state);
        } else {
            state.unfocus();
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
        let state = tree.state.downcast_ref::<State>();
        if is_pointer_press(event) && state.unfocus_on_pointer() {
            shell.request_redraw();
        }
        if is_primary_press(event) {
            // The open menu takes presses on itself first, so any other press closes it.
            if state.open.get() {
                state.open.set(false);
            } else if cursor.is_over(layout.bounds()) {
                state.open(self.selected);
            } else {
                return;
            }
            shell.capture_event();
            shell.request_redraw();
            return;
        }

        if let Some(press) = KeyPress::from_event(event) {
            if state.open.get() {
                // Keys normally reach the menu first; this is a press in the same batch as the
                // one that opened it.
                let key = state.menu_key(press, self.list().len());
                self.finish_key(key, shell);
                return;
            }
            if self.enabled() && state.focus.get().is_focused() {
                let arrow = matches!(press.named(), Some(Named::ArrowDown | Named::ArrowUp));
                if press.activates() || arrow {
                    if !press.repeat {
                        state.open(self.selected);
                        state.highlight(self.selected.unwrap_or(0));
                    }
                    shell.capture_event();
                    shell.request_redraw();
                } else if press.key == &iced::keyboard::Key::Named(Named::Escape) {
                    // Left uncaptured, so Escape also closes the dialog around the control.
                    state.focus.set(FocusState::default());
                    shell.request_redraw();
                }
            }
            return;
        }

        if state.open.get() && matches!(event, Event::Mouse(mouse::Event::WheelScrolled { .. })) {
            return;
        }
        self.face_mut().update(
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
        let state = tree.state.downcast_ref::<State>();
        self.shows_open.set(state.open.get());
        self.face().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
        if state.focus.get().ring_visible(self.enabled()) {
            draw_focus_ring(renderer, theme, self.palette, layout.bounds(), RING_RADIUS);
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
        self.face()
            .mouse_interaction(&tree.children[0], layout, cursor, viewport, renderer)
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        _renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, M, Theme, Renderer>> {
        let state = tree.state.downcast_ref::<State>();
        if !state.open.get() {
            return None;
        }
        let bounds = layout.bounds();
        let options: &[T] = self.options.borrow();
        let on_select = &*self.on_select;
        let list = Element::new(Scrollable::new(Element::new(List {
            options,
            state,
            on_select,
            padding: self.padding,
            text_size: self.text_size,
            style: &*self.menu_style,
        })));
        let menu_tree = &mut tree.children[1];
        menu_tree.diff(list.as_widget());
        Some(overlay::Element::new(Box::new(Menu {
            position: layout.position() + translation,
            viewport: *viewport,
            width: bounds.width,
            target_height: bounds.height,
            tree: menu_tree,
            list,
            options,
            state,
            on_select,
            padding: self.padding,
            text_size: self.text_size,
            style: &*self.menu_style,
        })))
    }
}

impl<'a, T, L, V, M, Renderer> Dropdown<'a, T, L, V, M, Renderer>
where
    T: ToString + PartialEq + Clone + 'a,
    L: Borrow<[T]> + 'a,
    V: Borrow<T> + 'a,
    M: Clone + 'a,
    Renderer: text::Renderer,
{
    fn finish_key(&self, key: MenuKey, shell: &mut Shell<'_, M>) {
        finish_key(key, self.list(), &*self.on_select, shell);
    }
}

fn finish_key<T: Clone, M>(
    key: MenuKey,
    options: &[T],
    on_select: &dyn Fn(T) -> M,
    shell: &mut Shell<'_, M>,
) {
    if let MenuKey::Pick(index) = key {
        if let Some(option) = options.get(index) {
            shell.publish(on_select(option.clone()));
        }
    }
    if key != MenuKey::Ignored {
        shell.capture_event();
    }
    shell.request_redraw();
}

impl<'a, T, L, V, M, Renderer> From<Dropdown<'a, T, L, V, M, Renderer>>
    for Element<'a, M, Theme, Renderer>
where
    T: ToString + PartialEq + Clone + 'a,
    L: Borrow<[T]> + 'a,
    V: Borrow<T> + 'a,
    M: Clone + 'a,
    Renderer: text::Renderer + 'a,
{
    fn from(dropdown: Dropdown<'a, T, L, V, M, Renderer>) -> Self {
        Element::new(dropdown)
    }
}

fn option_height<Renderer: text::Renderer>(
    text_size: Option<Pixels>,
    padding: Padding,
    renderer: &Renderer,
) -> f32 {
    let text_size = text_size.unwrap_or_else(|| renderer.default_size());
    f32::from(text::LineHeight::default().to_absolute(text_size)) + padding.y()
}

/// Scrolls the first scrollable just enough to show the rows between `top` and `bottom`.
struct Reveal {
    top: f32,
    bottom: f32,
}

impl Operation for Reveal {
    fn traverse(&mut self, _operate: &mut dyn FnMut(&mut dyn Operation)) {}

    fn scrollable(
        &mut self,
        _id: Option<&Id>,
        bounds: Rectangle,
        _content_bounds: Rectangle,
        translation: Vector,
        state: &mut dyn ScrollState,
    ) {
        let y = if self.top < translation.y {
            self.top
        } else if self.bottom > translation.y + bounds.height {
            self.bottom - bounds.height
        } else {
            return;
        };
        state.scroll_to(AbsoluteOffset {
            x: None,
            y: Some(y.max(0.0)),
        });
    }
}

/// The open menu, below or above the control, whichever side has more room.
struct Menu<'b, T, M, Renderer> {
    position: Point,
    viewport: Rectangle,
    width: f32,
    target_height: f32,
    tree: &'b mut Tree,
    list: Element<'b, M, Theme, Renderer>,
    options: &'b [T],
    state: &'b State,
    on_select: &'b dyn Fn(T) -> M,
    padding: Padding,
    text_size: Option<Pixels>,
    style: &'b dyn Fn(&Theme) -> menu::Style,
}

impl<T, M, Renderer> Overlay<M, Theme, Renderer> for Menu<'_, T, M, Renderer>
where
    T: Clone,
    Renderer: text::Renderer,
{
    fn layout(&mut self, renderer: &Renderer, bounds: Size) -> layout::Node {
        let space_below = bounds.height - (self.position.y + self.target_height);
        let space_above = self.position.y;
        let limits = layout::Limits::new(
            Size::ZERO,
            Size::new(bounds.width - self.position.x, space_below.max(space_above)),
        )
        .width(self.width);
        let node = self
            .list
            .as_widget_mut()
            .layout(self.tree, renderer, &limits);
        let size = node.size();
        node.move_to(if space_below > space_above {
            self.position + Vector::new(0.0, self.target_height)
        } else {
            self.position - Vector::new(0.0, size.height)
        })
    }

    fn update(
        &mut self,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, M>,
    ) {
        // An earlier event of the same batch closed the menu.
        if !self.state.open.get() {
            return;
        }
        let bounds = layout.bounds();
        if let Some(press) = KeyPress::from_event(event) {
            let key = self.state.menu_key(press, self.options.len());
            finish_key(key, self.options, self.on_select, shell);
        } else {
            self.list.as_widget_mut().update(
                self.tree, event, layout, cursor, renderer, clipboard, shell, &bounds,
            );
        }
        if self.state.reveal.take() {
            if let Some(index) = self.state.highlighted.get() {
                let row = option_height(self.text_size, self.padding, renderer);
                let top = row * index as f32;
                self.list.as_widget_mut().operate(
                    self.tree,
                    layout,
                    renderer,
                    &mut Reveal {
                        top,
                        bottom: top + row,
                    },
                );
            }
        }
    }

    fn mouse_interaction(
        &self,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.list
            .as_widget()
            .mouse_interaction(self.tree, layout, cursor, &self.viewport, renderer)
    }

    fn draw(
        &self,
        renderer: &mut Renderer,
        theme: &Theme,
        defaults: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
    ) {
        let bounds = layout.bounds();
        let style = (self.style)(theme);
        renderer.fill_quad(
            renderer::Quad {
                bounds,
                border: style.border,
                shadow: style.shadow,
                ..renderer::Quad::default()
            },
            style.background,
        );
        self.list.as_widget().draw(
            self.tree, renderer, theme, defaults, layout, cursor, &bounds,
        );
    }
}

/// The options inside the menu's scrollable.
struct List<'b, T, M> {
    options: &'b [T],
    state: &'b State,
    on_select: &'b dyn Fn(T) -> M,
    padding: Padding,
    text_size: Option<Pixels>,
    style: &'b dyn Fn(&Theme) -> menu::Style,
}

/// Whether the pointer was over the list when it was last drawn.
#[derive(Default)]
struct ListState {
    is_hovered: Option<bool>,
}

impl<T, M> List<'_, T, M> {
    /// The option under the pointer.
    fn pointed<Renderer: text::Renderer>(
        &self,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
    ) -> Option<usize> {
        let position = cursor.position_in(layout.bounds())?;
        let index = (position.y / option_height(self.text_size, self.padding, renderer)) as usize;
        (index < self.options.len()).then_some(index)
    }
}

impl<T, M, Renderer> Widget<M, Theme, Renderer> for List<'_, T, M>
where
    T: Clone + ToString,
    Renderer: text::Renderer,
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<ListState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(ListState::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Shrink)
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let height =
            option_height(self.text_size, self.padding, renderer) * self.options.len() as f32;
        layout::Node::new(limits.resolve(Length::Fill, Length::Shrink, Size::new(0.0, height)))
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, M>,
        _viewport: &Rectangle,
    ) {
        if is_primary_press(event) {
            if let Some(index) = self.pointed(layout, cursor, renderer) {
                self.state.open.set(false);
                self.state.unfocus_on_pointer();
                shell.publish((self.on_select)(self.options[index].clone()));
                shell.capture_event();
            }
        } else if matches!(event, Event::Mouse(mouse::Event::CursorMoved { .. })) {
            if let Some(index) = self.pointed(layout, cursor, renderer) {
                if self.state.highlighted.replace(Some(index)) != Some(index) {
                    shell.request_redraw();
                }
            }
        }

        let is_over = cursor.is_over(layout.bounds());
        let state = tree.state.downcast_mut::<ListState>();
        if let Event::Window(window::Event::RedrawRequested(_)) = event {
            state.is_hovered = Some(is_over);
        } else if state.is_hovered.is_some_and(|hovered| hovered != is_over) {
            shell.request_redraw();
        }
    }

    fn mouse_interaction(
        &self,
        _tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &Renderer,
    ) -> mouse::Interaction {
        if cursor.is_over(layout.bounds()) {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::default()
        }
    }

    fn draw(
        &self,
        _tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let style = (self.style)(theme);
        let bounds = layout.bounds();
        let size = self.text_size.unwrap_or_else(|| renderer.default_size());
        let row = option_height(self.text_size, self.padding, renderer);
        let offset = viewport.y - bounds.y;
        let first = (offset / row) as usize;
        let end = ((offset + viewport.height) / row).ceil() as usize;

        for (index, option) in self.options.iter().enumerate().take(end).skip(first) {
            let is_highlighted = self.state.highlighted.get() == Some(index);
            let line = Rectangle {
                y: bounds.y + row * index as f32,
                height: row,
                ..bounds
            };
            if is_highlighted {
                renderer.fill_quad(
                    renderer::Quad {
                        bounds: Rectangle {
                            x: line.x + style.border.width,
                            width: line.width - style.border.width * 2.0,
                            ..line
                        },
                        border: border::rounded(style.border.radius),
                        ..renderer::Quad::default()
                    },
                    style.selected_background,
                );
            }
            renderer.fill_text(
                Text {
                    content: option.to_string(),
                    bounds: Size::new(f32::INFINITY, line.height),
                    size,
                    line_height: text::LineHeight::default(),
                    font: renderer.default_font(),
                    align_x: text::Alignment::Default,
                    align_y: alignment::Vertical::Center,
                    shaping: text::Shaping::default(),
                    wrapping: text::Wrapping::default(),
                },
                Point::new(line.x + self.padding.left, line.center_y()),
                if is_highlighted {
                    style.selected_text_color
                } else {
                    style.text_color
                },
                *viewport,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kit::modal::{self, Modal};
    use crate::kit::test_screen::{key_press, Screen};
    use iced::event::Status;
    use iced::widget::{column, text_input};

    #[derive(Debug, Clone, PartialEq)]
    enum Msg {
        Pick(u32),
        Typed,
        Close,
    }

    const FEW: [u32; 3] = [10, 20, 30];

    fn picker<'a>(options: Vec<u32>, selected: Option<u32>) -> Element<'a, Msg> {
        dropdown(Palette::default(), options, selected, Msg::Pick)
            .text_size(13)
            .padding([6, 10])
            .into()
    }

    fn few<'a>() -> Element<'a, Msg> {
        picker(FEW.to_vec(), Some(20))
    }

    #[test]
    fn space_or_enter_opens_and_the_arrows_choose() {
        for opens in [Named::Space, Named::Enter, Named::ArrowDown] {
            let mut screen = Screen::new(400.0, 400.0);
            assert_eq!(screen.press(few(), opens), (Status::Ignored, vec![]));
            screen.tab(few(), false);
            assert_eq!(screen.press(few(), opens), (Status::Captured, vec![]));
            assert_eq!(
                screen.press(few(), Named::ArrowDown),
                (Status::Captured, vec![])
            );
            assert_eq!(
                screen.press(few(), Named::Enter),
                (Status::Captured, vec![Msg::Pick(30)]),
                "{opens:?}"
            );
            assert_eq!(
                screen.press(few(), Named::ArrowLeft),
                (Status::Ignored, vec![]),
                "the menu is closed"
            );
            assert_eq!(screen.survey(few()).focused, vec![0], "focus stays");
        }
    }

    #[test]
    fn the_highlight_wraps_and_home_and_end_jump() {
        for (keys, picked) in [
            (vec![Named::ArrowUp], 10),
            (vec![Named::ArrowUp, Named::ArrowUp], 30),
            (vec![Named::ArrowDown, Named::ArrowDown], 10),
            (vec![Named::Home], 10),
            (vec![Named::End], 30),
        ] {
            let mut screen = Screen::new(400.0, 400.0);
            screen.tab(few(), false);
            let _ = screen.press(few(), Named::Space);
            for key in &keys {
                let _ = screen.press(few(), *key);
            }
            assert_eq!(
                screen.press(few(), Named::Space).1,
                vec![Msg::Pick(picked)],
                "{keys:?}"
            );
        }
    }

    #[test]
    fn a_held_opening_key_does_not_pick() {
        let mut screen = Screen::new(400.0, 400.0);
        screen.tab(few(), false);
        let _ = screen.press(few(), Named::Enter);
        assert_eq!(
            screen.send(few(), key_press(Named::Enter, true)),
            (Status::Captured, vec![])
        );
        assert_eq!(screen.press(few(), Named::Enter).1, vec![Msg::Pick(20)]);
    }

    #[test]
    fn tab_closes_the_menu_and_is_left_for_the_focus_move() {
        let mut screen = Screen::new(400.0, 400.0);
        screen.tab(few(), false);
        let _ = screen.press(few(), Named::Space);
        assert_eq!(screen.press(few(), Named::Tab), (Status::Ignored, vec![]));
        assert_eq!(
            screen.press(few(), Named::Home),
            (Status::Ignored, vec![]),
            "the menu is closed"
        );
    }

    #[test]
    fn a_dropdown_without_options_takes_no_focus() {
        let mut screen = Screen::new(400.0, 400.0);
        screen.tab(picker(Vec::new(), None), false);
        assert!(screen.survey(picker(Vec::new(), None)).stops.is_empty());
    }

    #[test]
    fn the_pointer_opens_picks_and_closes_without_focus() {
        let mut screen = Screen::new(400.0, 400.0);
        let face = Point::new(10.0, 10.0);
        assert_eq!(screen.click(few(), face), (Status::Captured, vec![]));
        let bounds = screen.survey(few()).stops[0];
        let row = |i: f32| Point::new(10.0, bounds.height + bounds.height * (i + 0.5));
        assert_eq!(
            screen.click(few(), row(2.0)),
            (Status::Captured, vec![Msg::Pick(30)])
        );
        let _ = screen.click(few(), face);
        assert_eq!(
            screen.click(few(), Point::new(390.0, 390.0)),
            (Status::Captured, vec![]),
            "a press elsewhere closes the menu"
        );
        assert_eq!(
            screen.click(few(), row(2.0)),
            (Status::Ignored, vec![]),
            "the menu is closed"
        );
        assert!(screen.survey(few()).focused.is_empty());
    }

    #[test]
    fn a_long_menu_scrolls_to_the_highlighted_option() {
        let long = || picker((0..60).collect(), Some(0));
        let mut screen = Screen::new(400.0, 200.0);
        screen.tab(long(), false);
        let _ = screen.press(long(), Named::Space);
        let _ = screen.press(long(), Named::End);
        // Only a menu scrolled to its end has the last option on its bottom row.
        assert_eq!(
            screen.click(long(), Point::new(10.0, 198.0)).1,
            vec![Msg::Pick(59)]
        );
    }

    #[test]
    fn escape_closes_the_open_menu_and_only_then_the_dialog_around_it() {
        let dialog = || {
            let p = Palette::default();
            let page = iced::widget::space()
                .width(Length::Fill)
                .height(Length::Fill);
            Modal::new(page, modal::body(p, few()), Msg::Close)
                .title("Edit")
                .view(p)
        };
        let escape = || key_press(Named::Escape, false);
        let mut screen = Screen::new(800.0, 600.0);
        // The close button comes first.
        screen.tab(dialog(), false);
        screen.tab(dialog(), false);
        let _ = screen.press(dialog(), Named::Space);
        let (status, _) = screen.press(dialog(), Named::Escape);
        assert_eq!(status, Status::Captured);
        assert!(!modal::escape_pressed(&escape(), status));
        assert_eq!(screen.survey(dialog()).focused, vec![1], "focus stays");
        let (status, _) = screen.press(dialog(), Named::Escape);
        assert!(modal::escape_pressed(&escape(), status));
    }

    #[test]
    fn escape_in_a_text_field_still_reaches_the_dialog() {
        let dialog = || {
            let p = Palette::default();
            let page = iced::widget::space()
                .width(Length::Fill)
                .height(Length::Fill);
            let field = text_input("", "").on_input(|_| Msg::Typed);
            Modal::new(page, column![field], Msg::Close).view(p)
        };
        let mut screen = Screen::new(800.0, 600.0);
        screen.tab(dialog(), false);
        screen.tab(dialog(), false);
        assert_eq!(screen.survey(dialog()).focused, vec![1]);
        let (status, _) = screen.press(dialog(), Named::Escape);
        assert!(modal::escape_pressed(
            &key_press(Named::Escape, false),
            status
        ));
        assert!(screen.survey(dialog()).focused.is_empty());
    }
}
