//! Window chrome hooks: title bar mode and anything that frames the main view.
//!
//! The default is a themed title bar on an undecorated window; the `title_bar` setting can
//! switch to the native frame at runtime. iced has no `set_decorations`, so [`ChromeState`]
//! tracks whether the native frame is currently shown and only toggles on a real change.

use std::sync::atomic::{AtomicBool, Ordering};

use iced::widget::stack;
use iced::window::{self, Direction};
use iced::{event, Element, Subscription, Task};

use super::ctx::{AppCtx, ViewCtx};
use super::Message;
use crate::config::{TitleBar as TitleBarMode, UiConfig};
use crate::kit::resize_edges::ResizeEdges;
use crate::kit::title_bar::{TitleBar, TitleBarActions};
use crate::platform::window_shape::{CornerShape, WindowShape};

const TITLE: &str = "Arcane Uplink";

/// Frame mode the main window was created with, read until the first runtime change.
static CREATED_NATIVE: AtomicBool = AtomicBool::new(false);
/// Whether the main window is maximised; `view` has no access to the shell state.
static MAXIMIZED: AtomicBool = AtomicBool::new(false);

/// Window actions raised by the themed title bar and resize edges.
#[derive(Debug, Clone)]
pub enum ChromeMessage {
    Drag,
    Resize(Direction),
    Minimize,
    ToggleMaximize,
    SystemMenu,
    Close,
    Maximized(bool),
    /// A window was resized or rescaled; the main window's corner shape is refitted.
    Geometry(window::Id),
}

/// Remembers whether the native frame is shown so a toggle is issued only on a real change.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DecorationTracker {
    native: Option<bool>,
}

impl DecorationTracker {
    pub fn new(native: bool) -> Self {
        Self {
            native: Some(native),
        }
    }

    /// Records the wanted state; returns true when the window must be toggled to reach it.
    pub fn sync(&mut self, want_native: bool, created_native: bool) -> bool {
        let current = self.native.unwrap_or(created_native);
        self.native = Some(want_native);
        current != want_native
    }
}

/// Owned state for the chrome hooks.
#[derive(Debug, Default)]
pub struct ChromeState {
    decorations: DecorationTracker,
    shape: Option<CornerShape>,
}

fn wants_native(config: &UiConfig) -> bool {
    config.title_bar == TitleBarMode::System
}

/// Height the themed title bar takes from the top of the main window; zero with the native frame.
pub fn title_bar_inset(config: &UiConfig) -> f32 {
    if wants_native(config) {
        0.0
    } else {
        crate::kit::title_bar::HEIGHT
    }
}

/// Adjusts the main window's creation settings (decorations, transparency).
pub fn configure_main_window(settings: &mut window::Settings, config: &UiConfig) {
    let native = wants_native(config);
    CREATED_NATIVE.store(native, Ordering::Relaxed);
    settings.decorations = native;
    settings.resizable = true;
}

/// Wraps the whole main window content, e.g. with a themed title bar.
pub fn wrap_main_view<'a>(content: Element<'a, Message>, ctx: &ViewCtx) -> Element<'a, Message> {
    if wants_native(ctx.config) {
        return content;
    }
    let maximized = MAXIMIZED.load(Ordering::Relaxed);
    let bar = TitleBar::new(
        TITLE,
        ctx.palette,
        TitleBarActions {
            drag: Message::Chrome(ChromeMessage::Drag),
            toggle_maximize: Message::Chrome(ChromeMessage::ToggleMaximize),
            system_menu: Message::Chrome(ChromeMessage::SystemMenu),
            minimize: Message::Chrome(ChromeMessage::Minimize),
            close: Message::Chrome(ChromeMessage::Close),
        },
    )
    .maximized(maximized)
    .view();
    let framed = iced::widget::column![bar, content];
    let edges = ResizeEdges::new(|d| Message::Chrome(ChromeMessage::Resize(d)))
        .corner_radius(CornerShape::for_config(ctx.config).radius())
        .enabled(!maximized)
        .view();
    stack![framed, edges].into()
}

/// Runs after every configuration change that was applied to the shell.
pub fn on_config_changed(ctx: &mut AppCtx, main: window::Id, config: &UiConfig) -> Task<Message> {
    let native = wants_native(config);
    let created = CREATED_NATIVE.load(Ordering::Relaxed);
    let frame = if ctx.chrome.decorations.sync(native, created) {
        window::toggle_decorations(main)
    } else {
        Task::none()
    };
    let shape = CornerShape::for_config(config);
    if ctx.chrome.shape.replace(shape) == Some(shape) {
        return frame;
    }
    // The frame change resizes the client area, so the shape is fitted after it.
    frame.chain(reshape(main, config))
}

/// Fits the corner shape once the main window exists.
pub fn on_main_opened(ctx: &mut AppCtx, main: window::Id) -> Task<Message> {
    ctx.chrome.shape = Some(CornerShape::for_config(&ctx.ui));
    reshape(main, &ctx.ui)
}

/// Window geometry events that can change the main window's corner shape.
pub fn subscription() -> Subscription<Message> {
    event::listen_with(|event, _status, id| match event {
        iced::Event::Window(window::Event::Resized(_) | window::Event::Rescaled(_)) => {
            Some(Message::Chrome(ChromeMessage::Geometry(id)))
        }
        _ => None,
    })
}

/// Applies the configured corner shape to the main window; repeated calls with nothing new are
/// cheap because the platform layer skips unchanged shapes.
fn reshape(main: window::Id, config: &UiConfig) -> Task<Message> {
    let shape = CornerShape::for_config(config);
    window::run(main, move |w| {
        if let Err(error) = WindowShape::apply(w, shape) {
            tracing::debug!(%error, ?shape, "window corner shape not applied");
        }
    })
    .discard()
}

/// Applies a window action from the themed chrome to the main window.
pub fn update(message: ChromeMessage, main: window::Id, config: &UiConfig) -> Task<Message> {
    match message {
        ChromeMessage::Drag => window::drag(main),
        ChromeMessage::Resize(direction) => window::drag_resize(main, direction),
        ChromeMessage::Minimize => window::minimize(main, true),
        ChromeMessage::ToggleMaximize => window::toggle_maximize(main).chain(
            window::is_maximized(main).map(|m| Message::Chrome(ChromeMessage::Maximized(m))),
        ),
        ChromeMessage::SystemMenu => window::show_system_menu(main),
        ChromeMessage::Close => Task::done(Message::CloseRequested(main)),
        ChromeMessage::Maximized(state) => {
            MAXIMIZED.store(state, Ordering::Relaxed);
            reshape(main, config)
        }
        ChromeMessage::Geometry(id) if id == main => reshape(main, config),
        ChromeMessage::Geometry(_) => Task::none(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggles_only_on_real_change() {
        let mut tracker = DecorationTracker::new(false);
        assert!(!tracker.sync(false, false));
        assert!(tracker.sync(true, false));
        assert!(!tracker.sync(true, false));
        assert!(tracker.sync(false, false));
    }

    #[test]
    fn unknown_state_falls_back_to_creation_mode() {
        let mut tracker = DecorationTracker::default();
        assert!(!tracker.sync(true, true));
        let mut tracker = DecorationTracker::default();
        assert!(tracker.sync(false, true));
    }

    #[test]
    fn configure_follows_title_bar_setting() {
        let mut config = UiConfig::default();
        let mut settings = window::Settings::default();
        configure_main_window(&mut settings, &config);
        assert!(!settings.decorations);
        config.title_bar = TitleBarMode::System;
        configure_main_window(&mut settings, &config);
        assert!(settings.decorations);
        CREATED_NATIVE.store(false, Ordering::Relaxed);
    }
}
