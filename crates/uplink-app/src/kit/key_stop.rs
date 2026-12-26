//! Kit building block: makes a control that iced 0.14 leaves out of focus traversal reachable
//! and usable by keyboard.
//!
//! iced's toggler and slider never report themselves to focus operations. [`KeyStop`] wraps such a
//! control (layout, drawing and pointer handling stay its own), gives it the same [`FocusState`]
//! as [`FocusButton`](crate::kit::focus_button::FocusButton), offers key presses to a handler
//! while it is focused and draws the palette focus ring. Screens use the finished controls,
//! [`toggle`](crate::kit::toggle::toggle) and [`focus_slider`](crate::kit::slider::focus_slider).

use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::operation::Focusable;
use iced::advanced::widget::{tree, Id, Operation, Tree};
use iced::advanced::{mouse, overlay, renderer, Clipboard, Shell, Widget};
use iced::keyboard::{self, key::Named, Key, Modifiers};
use iced::{window, Element, Event, Length, Rectangle, Size, Theme, Vector};

use crate::kit::focus_button::{
    draw_focus_ring, is_activation, is_chord, is_pointer_press, FocusState,
};
use crate::theme::Palette;

/// Space between a small control and the ring around it.
pub(crate) const RING_OUTSET: f32 = 3.0;

/// One key press offered to a focused control.
#[derive(Debug, Clone, Copy)]
pub struct KeyPress<'k> {
    pub key: &'k Key,
    pub modifiers: Modifiers,
    /// The key is held down and repeating.
    pub repeat: bool,
}

impl<'k> KeyPress<'k> {
    pub fn from_event(event: &'k Event) -> Option<Self> {
        match event {
            Event::Keyboard(keyboard::Event::KeyPressed {
                key,
                modifiers,
                repeat,
                ..
            }) => Some(Self {
                key,
                modifiers: *modifiers,
                repeat: *repeat,
            }),
            _ => None,
        }
    }

    /// Enter or Space.
    pub fn activates(&self) -> bool {
        is_activation(self.key, self.modifiers)
    }

    /// The named key, unless a shortcut modifier is held.
    pub fn named(&self) -> Option<Named> {
        match self.key {
            Key::Named(named) if !is_chord(self.modifiers) => Some(*named),
            _ => None,
        }
    }
}

/// What a focused control does with a key press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyResponse<M> {
    /// The key stays available to the page.
    Ignored,
    /// The key is used up without a message.
    Captured,
    Publish(M),
}

/// Where the ring is drawn for a control laid out as `Layout`.
type RingBounds = fn(Layout<'_>) -> Rectangle;

type OnKey<'a, M> = Box<dyn Fn(KeyPress<'_>) -> KeyResponse<M> + 'a>;

/// A control with keyboard focus. Without a key handler it is disabled and takes no focus.
pub struct KeyStop<'a, M, Renderer = iced::Renderer> {
    content: Element<'a, M, Theme, Renderer>,
    palette: Palette,
    id: Option<Id>,
    on_key: Option<OnKey<'a, M>>,
    on_settle: Option<Box<dyn Fn() -> M + 'a>>,
    ring_bounds: RingBounds,
    ring_radius: f32,
}

#[derive(Debug, Default)]
struct State {
    focus: FocusState,
    /// A key press changed the value and the key has not been let go yet.
    unsettled: bool,
}

impl<'a, M, Renderer> KeyStop<'a, M, Renderer>
where
    Renderer: iced::advanced::Renderer,
{
    pub fn new(p: Palette, content: impl Into<Element<'a, M, Theme, Renderer>>) -> Self {
        Self {
            content: content.into(),
            palette: p,
            id: None,
            on_key: None,
            on_settle: None,
            ring_bounds: |layout| layout.bounds(),
            ring_radius: 0.0,
        }
    }

    pub fn id(mut self, id: Option<Id>) -> Self {
        self.id = id;
        self
    }

    pub fn on_key(mut self, on_key: impl Fn(KeyPress<'_>) -> KeyResponse<M> + 'a) -> Self {
        self.on_key = Some(Box::new(on_key));
        self
    }

    /// Published once when the key that changed the value is let go, like a pointer release.
    pub fn on_settle(mut self, on_settle: impl Fn() -> M + 'a) -> Self {
        self.on_settle = Some(Box::new(on_settle));
        self
    }

    pub fn ring(mut self, bounds: RingBounds, radius: f32) -> Self {
        self.ring_bounds = bounds;
        self.ring_radius = radius;
        self
    }

    fn settles_on(event: &Event) -> bool {
        matches!(
            event,
            Event::Keyboard(keyboard::Event::KeyReleased { .. })
                | Event::Window(window::Event::Unfocused)
        )
    }
}

impl<M, Renderer> Widget<M, Theme, Renderer> for KeyStop<'_, M, Renderer>
where
    Renderer: iced::advanced::Renderer,
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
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
        let focus = &mut tree.state.downcast_mut::<State>().focus;
        if self.on_key.is_some() {
            operation.focusable(self.id.as_ref(), layout.bounds(), focus);
        } else {
            focus.unfocus();
        }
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
        shell: &mut Shell<'_, M>,
        viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<State>();
        if is_pointer_press(event) && state.focus.on_pointer_press() {
            shell.request_redraw();
        }
        if Self::settles_on(event) && std::mem::take(&mut state.unsettled) {
            if let Some(on_settle) = &self.on_settle {
                shell.publish(on_settle());
            }
        }
        // Before the content: a slider under the pointer handles some arrow keys itself, without
        // its release message.
        if let (Some(press), Some(on_key)) = (KeyPress::from_event(event), &self.on_key) {
            if state.focus.is_focused() {
                if press.key == &Key::Named(Named::Escape) {
                    // Left uncaptured, so Escape also closes the dialog around the control.
                    state.focus.unfocus();
                    shell.request_redraw();
                } else {
                    match on_key(press) {
                        KeyResponse::Ignored => {}
                        KeyResponse::Captured => {
                            shell.capture_event();
                            return;
                        }
                        KeyResponse::Publish(message) => {
                            state.unsettled = true;
                            shell.publish(message);
                            shell.capture_event();
                            return;
                        }
                    }
                }
            }
        }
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
        let focus = &tree.state.downcast_ref::<State>().focus;
        if focus.ring_visible(self.on_key.is_some()) {
            draw_focus_ring(
                renderer,
                theme,
                self.palette,
                (self.ring_bounds)(layout),
                self.ring_radius,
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
    ) -> Option<overlay::Element<'b, M, Theme, Renderer>> {
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

impl<'a, M, Renderer> From<KeyStop<'a, M, Renderer>> for Element<'a, M, Theme, Renderer>
where
    M: 'a,
    Renderer: iced::advanced::Renderer + 'a,
{
    fn from(stop: KeyStop<'a, M, Renderer>) -> Self {
        Element::new(stop)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    /// iced controls that Tab cannot reach, and the files that wrap them.
    const STOCK: [&str; 3] = ["toggler", "pick_list", "slider"];
    const WRAPPERS: [&str; 3] = ["kit/toggle.rs", "kit/dropdown.rs", "kit/slider.rs"];

    /// Whether `line` calls the function `name` itself, not a method or a longer name.
    fn calls(line: &str, name: &str) -> bool {
        let call = format!("{name}(");
        line.match_indices(&call).any(|(at, _)| {
            let before = &line[..at];
            !before.ends_with(|c: char| c.is_alphanumeric() || c == '_' || c == '.')
                && !before.ends_with("fn ")
        })
    }

    fn sources(dir: &Path, found: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                sources(&path, found);
            } else if path.extension().is_some_and(|e| e == "rs") {
                found.push(path);
            }
        }
    }

    #[test]
    fn the_call_check_tells_stock_calls_from_wrappers_and_styles() {
        assert!(calls("    toggler(value)", "toggler"));
        assert!(calls("let s = widget::slider(0.0..=1.0)", "slider"));
        assert!(!calls("focus_slider(p, 0.0..=1.0)", "slider"));
        assert!(!calls(".style(p.pick_list())", "pick_list"));
        assert!(!calls("pub fn toggler(self)", "toggler"));
    }

    #[test]
    fn screens_use_the_keyboard_ready_controls() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        sources(&root, &mut files);
        assert!(files.len() > 100);
        let mut stock = Vec::new();
        for file in files {
            let name = file.strip_prefix(&root).unwrap().to_string_lossy();
            let name = name.replace('\\', "/");
            // This file holds the samples above.
            if WRAPPERS.contains(&name.as_str()) || name == "kit/key_stop.rs" {
                continue;
            }
            for (index, line) in fs::read_to_string(&file).unwrap().lines().enumerate() {
                let types = ["Toggler::new(", "PickList::new(", "Slider::new("];
                if STOCK.iter().any(|name| calls(line, name))
                    || types
                        .iter()
                        .any(|new| line.contains(new) && !line.contains("FocusSlider::new("))
                {
                    stock.push(format!("{name}:{}", index + 1));
                }
            }
        }
        assert!(
            stock.is_empty(),
            "use kit::toggle, kit::dropdown or kit::slider so the control works from the \
             keyboard: {stock:?}"
        );
    }
}
