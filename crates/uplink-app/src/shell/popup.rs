//! Popup host: shows one [`ContextMenu`] at a time in its own small window next to a screen
//! position, or inline over its owner window where the platform cannot place windows.
//!
//! Windows places in physical pixels. iced positions are logical and winit converts them with the
//! scale of the monitor the window was created on, which is wrong on mixed-DPI desktops. So the
//! popup is created hidden, moved onto the anchor's monitor (a DPI change there resizes it to the
//! same logical size before anything is measured), measured, and moved next to the anchor inside
//! that monitor's work area. X11 opens at a logical position derived from the owner window.
//! Wayland lets clients neither position nor reliably focus arbitrary windows, so the menu is
//! drawn inline over its owner, as it is when placement fails.
//!
//! A popup closes on selection, Escape, focus loss (after a short grace period so the opening
//! click cannot close it), its owner closing, or another popup opening.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use iced::keyboard::{self, Key};
use iced::widget::{container, mouse_area, opaque, pin, responsive, space, stack};
use iced::window::{self, Level};
use iced::{event, Element, Event, Length, Point, Size, Subscription, Task};
use uplink_host::widgets::window_host::{clamp_to_monitor, WorkArea};

use super::app::{Message, WindowKind};
use super::ctx::SecondaryTransparency;
use crate::kit::context_menu::{ContextMenu, MenuFrame, MenuKey, MenuMessage};
use crate::platform::icon;
use crate::scale::AppScale;
use crate::theme::Palette;

/// Focus lost sooner than this after showing is re-checked instead of closing at once.
const FOCUS_GRACE: Duration = Duration::from_millis(150);
/// A toggling popup that just closed on focus loss is not reopened by a request this soon,
/// because the click that sent the request is what took the focus away.
const TOGGLE_GRACE: Duration = Duration::from_millis(300);
/// Where an inline menu goes when the anchor has no position inside the owner.
const INLINE_FALLBACK_AT: Point = Point::new(8.0, 8.0);

/// A point on the virtual screen in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenPoint {
    pub x: i32,
    pub y: i32,
}

impl ScreenPoint {
    pub fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }

    /// Rounds a fractional physical position, as tray-icon reports it.
    pub fn rounded(x: f64, y: f64) -> Self {
        Self::new(x.round() as i32, y.round() as i32)
    }
}

/// A rectangle on the virtual screen in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl ScreenRect {
    pub fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// A rectangle at a fractional physical position, as tray-icon reports its icon rect.
    pub fn rounded(x: f64, y: f64, width: u32, height: u32) -> Self {
        Self::new(x.round() as i32, y.round() as i32, width, height)
    }
}

/// Which side of the anchor a popup tries first; it flips when that side does not fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prefer {
    /// Above and to the left: the tray sits at a screen edge, usually bottom right.
    AboveLeft,
    /// Below and to the right, like a cursor menu.
    BelowRight,
}

/// What a popup belongs to; decides its owner window, placement preference and toggling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PopupKind {
    /// The tray icon menu, owned by the main window.
    Tray,
    /// A widget's menu, owned by that widget's window.
    Widget(String),
    /// An entity menu opened from a page row; owned by the main window.
    Entity,
}

impl PopupKind {
    pub fn prefer(&self) -> Prefer {
        match self {
            PopupKind::Tray => Prefer::AboveLeft,
            PopupKind::Widget(_) | PopupKind::Entity => Prefer::BelowRight,
        }
    }

    /// Whether asking for the open popup again closes it instead.
    pub fn toggles(&self) -> bool {
        matches!(self, PopupKind::Tray)
    }
}

/// Where a popup should appear.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Anchor {
    /// A physical screen point, plus an optional rectangle to keep clear (the tray icon).
    Screen {
        point: ScreenPoint,
        avoid: Option<ScreenRect>,
    },
    /// The pointer. `local` is its last logical position inside the owner window; Windows reads
    /// the real screen position instead, other platforms add the owner's position.
    Pointer { local: Point },
}

impl Anchor {
    fn local(&self) -> Option<Point> {
        match self {
            Anchor::Pointer { local } => Some(*local),
            Anchor::Screen { .. } => None,
        }
    }
}

/// A request to show `menu`; selected item actions are dispatched as shell messages.
#[derive(Debug, Clone)]
pub struct PopupRequest {
    pub kind: PopupKind,
    pub menu: ContextMenu<Message>,
    pub anchor: Anchor,
    /// Opened from the keyboard: the first selectable item starts highlighted.
    pub from_keyboard: bool,
    /// Control that takes keyboard focus back when the menu is dismissed without a choice.
    pub restore_focus: Option<iced::widget::Id>,
}

impl PopupRequest {
    pub fn new(kind: PopupKind, menu: ContextMenu<Message>, anchor: Anchor) -> Self {
        Self {
            kind,
            menu,
            anchor,
            from_keyboard: false,
            restore_focus: None,
        }
    }

    pub fn from_keyboard(mut self, from_keyboard: bool) -> Self {
        self.from_keyboard = from_keyboard;
        self
    }

    pub fn restore_focus(mut self, id: Option<iced::widget::Id>) -> Self {
        self.restore_focus = id;
        self
    }

    pub fn into_message(self) -> Message {
        Message::Popup(PopupMessage::Open(Box::new(self)))
    }
}

#[derive(Debug, Clone)]
pub enum PopupMessage {
    Open(Box<PopupRequest>),
    Menu(MenuMessage),
    /// The popup window finished placement; `false` falls back to the inline menu.
    Placed {
        window: window::Id,
        placed: bool,
    },
    /// The logical screen position resolved for popup `seq`, or `None` when it is unknown.
    Resolved {
        seq: u64,
        at: Option<Point>,
    },
    Event(window::Id, PopupEvent),
    FocusCheck(window::Id),
    Dismiss,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PopupEvent {
    Focused,
    Unfocused,
    Key(Key),
}

/// The shell state the host reads and updates: owner lookup and the window registry.
pub struct PopupEnv<'a> {
    pub main: window::Id,
    pub windows: &'a mut HashMap<window::Id, WindowKind>,
    pub transparency: SecondaryTransparency,
    /// The interface scale, which positions and the pointer's place in a window differ by.
    pub scale: AppScale,
}

/// How popups are shown. Each platform picks one at runtime; all are compiled everywhere so their
/// state handling is tested on every OS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
enum Strategy {
    /// A window placed in physical pixels (Windows).
    Physical,
    /// A window opened at a logical position (X11 and others).
    Logical,
    /// Drawn inside the owner window (Wayland).
    Inline,
}

impl Strategy {
    fn current() -> Self {
        #[cfg(windows)]
        {
            Self::Physical
        }
        #[cfg(target_os = "linux")]
        {
            use uplink_host::widgets::desktop_linux::SessionType;
            match SessionType::detect() {
                SessionType::Wayland => Self::Inline,
                SessionType::X11 => Self::Logical,
            }
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            Self::Logical
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Surface {
    /// Waiting for the screen position.
    Pending,
    Window(window::Id),
    Inline {
        owner: window::Id,
        at: Point,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloseReason {
    Selected,
    Dismissed,
    FocusLost,
    Replaced,
    Toggled,
    OwnerClosed,
}

#[derive(Debug)]
struct OpenPopup {
    seq: u64,
    kind: PopupKind,
    menu: ContextMenu<Message>,
    anchor: Anchor,
    owner: Option<window::Id>,
    surface: Surface,
    hovered: Option<usize>,
    restore_focus: Option<iced::widget::Id>,
    shown_at: Option<Instant>,
    focused: bool,
}

impl OpenPopup {
    /// The window whose focus and keys drive the menu.
    fn focus_window(&self) -> Option<window::Id> {
        match self.surface {
            Surface::Window(id) => Some(id),
            Surface::Inline { owner, .. } => Some(owner),
            Surface::Pending => None,
        }
    }

    fn inline_surface(&self) -> Option<Surface> {
        self.owner.map(|owner| Surface::Inline {
            owner,
            at: self.anchor.local().unwrap_or(INLINE_FALLBACK_AT),
        })
    }
}

/// Owns at most one open popup.
#[derive(Debug)]
pub struct PopupHost {
    strategy: Strategy,
    open: Option<OpenPopup>,
    last_focus_loss: Option<(PopupKind, Instant)>,
    seq: u64,
}

impl Default for PopupHost {
    fn default() -> Self {
        Self::new()
    }
}

impl PopupHost {
    pub fn new() -> Self {
        Self::with_strategy(Strategy::current())
    }

    fn with_strategy(strategy: Strategy) -> Self {
        Self {
            strategy,
            open: None,
            last_focus_loss: None,
            seq: 0,
        }
    }

    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    pub fn kind(&self) -> Option<&PopupKind> {
        self.open.as_ref().map(|popup| &popup.kind)
    }

    /// The popup's own window, when it has one.
    pub fn window(&self) -> Option<window::Id> {
        match self.open.as_ref()?.surface {
            Surface::Window(id) => Some(id),
            _ => None,
        }
    }

    pub fn update(&mut self, message: PopupMessage, env: PopupEnv<'_>) -> Task<Message> {
        self.update_at(message, env, Instant::now())
    }

    fn update_at(
        &mut self,
        message: PopupMessage,
        env: PopupEnv<'_>,
        now: Instant,
    ) -> Task<Message> {
        match message {
            PopupMessage::Open(request) => self.open(*request, env, now),
            PopupMessage::Menu(MenuMessage::Hover(index)) => {
                if let Some(popup) = &mut self.open {
                    popup.hovered = Some(index);
                }
                Task::none()
            }
            PopupMessage::Menu(MenuMessage::Select(index)) => self.select(index, now),
            PopupMessage::Placed { window, placed } => self.placed(window, placed, now),
            PopupMessage::Resolved { seq, at } => self.resolved(seq, at, env, now),
            PopupMessage::Event(id, event) => self.on_event(id, event, now),
            PopupMessage::FocusCheck(id) => {
                let lost = self
                    .open
                    .as_ref()
                    .is_some_and(|popup| popup.focus_window() == Some(id) && !popup.focused);
                if lost {
                    self.close(CloseReason::FocusLost, now)
                } else {
                    Task::none()
                }
            }
            PopupMessage::Dismiss => self.close(CloseReason::Dismissed, now),
        }
    }

    /// Closes the popup when its window or its owner closed.
    pub fn on_window_closed(&mut self, id: window::Id) -> Task<Message> {
        let Some(popup) = &self.open else {
            return Task::none();
        };
        if popup.surface == Surface::Window(id) {
            self.open = None;
            return Task::none();
        }
        let owner_closed = popup.owner == Some(id)
            || matches!(popup.surface, Surface::Inline { owner, .. } if owner == id);
        if owner_closed {
            return self.close(CloseReason::OwnerClosed, Instant::now());
        }
        Task::none()
    }

    pub fn close_all(&mut self) -> Task<Message> {
        self.close(CloseReason::Dismissed, Instant::now())
    }

    pub fn subscription(&self) -> Subscription<Message> {
        if self.open.is_some() {
            event::listen_with(popup_event)
        } else {
            Subscription::none()
        }
    }

    /// The content of popup window `id`.
    pub fn view(&self, id: window::Id, p: Palette) -> Element<'_, Message> {
        match &self.open {
            Some(popup) if popup.surface == Surface::Window(id) => popup
                .menu
                .view_framed(p, popup.hovered, MenuFrame::Window)
                .map(menu_message),
            _ => space().into(),
        }
    }

    /// The inline menu to layer over window `owner`, with a scrim that dismisses on any click
    /// outside it.
    pub fn overlay(&self, owner: window::Id, p: Palette) -> Option<Element<'_, Message>> {
        let popup = self.open.as_ref()?;
        let Surface::Inline { owner: on, at } = popup.surface else {
            return None;
        };
        if on != owner {
            return None;
        }
        let menu = &popup.menu;
        let size = menu.size();
        let prefer = popup.kind.prefer();
        let hovered = popup.hovered;
        let placed = responsive(move |bounds| {
            let origin = place_inline(at, size, bounds, prefer);
            pin(opaque(menu.view(p, hovered).map(menu_message)))
                .position(origin)
                .into()
        });
        let dismiss = Message::Popup(PopupMessage::Dismiss);
        let scrim = mouse_area(container(space()).width(Length::Fill).height(Length::Fill))
            .on_press(dismiss.clone())
            .on_right_press(dismiss);
        Some(stack![scrim, placed].into())
    }

    fn open(&mut self, request: PopupRequest, env: PopupEnv<'_>, now: Instant) -> Task<Message> {
        let PopupRequest {
            kind,
            menu,
            anchor,
            from_keyboard,
            restore_focus,
        } = request;
        let recent_loss = self.last_focus_loss.take();
        if kind.toggles() {
            if self.open.as_ref().is_some_and(|popup| popup.kind == kind) {
                return self.close(CloseReason::Toggled, now);
            }
            let just_lost = recent_loss.is_some_and(|(closed, at)| {
                closed == kind && now.saturating_duration_since(at) < TOGGLE_GRACE
            });
            if just_lost {
                return Task::none();
            }
        }
        let replaced = self.close(CloseReason::Replaced, now);
        if menu.is_empty() {
            return replaced;
        }
        self.seq += 1;
        let hovered = from_keyboard.then(|| menu.nav().first()).flatten();
        let mut popup = OpenPopup {
            seq: self.seq,
            owner: owner_of(&kind, env.main, env.windows),
            kind,
            menu,
            anchor,
            surface: Surface::Pending,
            hovered,
            restore_focus,
            shown_at: None,
            focused: false,
        };
        let shown = match self.strategy {
            Strategy::Physical => {
                let (id, opened) = open_window(
                    popup.menu.size(),
                    window::Position::Default,
                    env.transparency,
                );
                env.windows.insert(id, WindowKind::Popup);
                popup.surface = Surface::Window(id);
                let target = physical_anchor(anchor);
                let prefer = popup.kind.prefer();
                opened.then(move |id| place_physical(id, target, prefer))
            }
            Strategy::Logical => resolve_logical(popup.owner, anchor, popup.seq, env.scale),
            Strategy::Inline => match popup.inline_surface() {
                Some(surface) => {
                    popup.surface = surface;
                    popup.shown_at = Some(now);
                    Task::none()
                }
                None => return replaced,
            },
        };
        self.open = Some(popup);
        Task::batch([replaced, shown])
    }

    fn resolved(
        &mut self,
        seq: u64,
        at: Option<Point>,
        env: PopupEnv<'_>,
        now: Instant,
    ) -> Task<Message> {
        let Some(popup) = self
            .open
            .as_mut()
            .filter(|popup| popup.seq == seq && popup.surface == Surface::Pending)
        else {
            return Task::none();
        };
        let Some(at) = at else {
            return self.fall_back_inline(now);
        };
        let size = popup.menu.size();
        let placed = env.scale.to_points(size);
        let origin = match popup.kind.prefer() {
            Prefer::AboveLeft => Point::new(at.x - placed.width, at.y - placed.height),
            Prefer::BelowRight => at,
        };
        let (id, opened) = open_window(size, window::Position::Specific(origin), env.transparency);
        env.windows.insert(id, WindowKind::Popup);
        popup.surface = Surface::Window(id);
        opened.map(|window| {
            Message::Popup(PopupMessage::Placed {
                window,
                placed: true,
            })
        })
    }

    fn placed(&mut self, window: window::Id, placed: bool, now: Instant) -> Task<Message> {
        let Some(popup) = self
            .open
            .as_mut()
            .filter(|popup| popup.surface == Surface::Window(window))
        else {
            return Task::none();
        };
        if placed {
            popup.shown_at = Some(now);
            return window::set_mode(window, window::Mode::Windowed)
                .chain(window::gain_focus(window));
        }
        Task::batch([window::close(window), self.fall_back_inline(now)])
    }

    fn fall_back_inline(&mut self, now: Instant) -> Task<Message> {
        let Some(popup) = &mut self.open else {
            return Task::none();
        };
        match popup.inline_surface() {
            Some(surface) => {
                popup.surface = surface;
                popup.shown_at = Some(now);
                popup.focused = false;
            }
            None => self.open = None,
        }
        Task::none()
    }

    fn on_event(&mut self, id: window::Id, event: PopupEvent, now: Instant) -> Task<Message> {
        let Some(popup) = self
            .open
            .as_mut()
            .filter(|popup| popup.focus_window() == Some(id))
        else {
            return Task::none();
        };
        match event {
            PopupEvent::Focused => {
                popup.focused = true;
                Task::none()
            }
            PopupEvent::Unfocused => {
                popup.focused = false;
                let Some(shown_at) = popup.shown_at else {
                    return Task::none();
                };
                let elapsed = now.saturating_duration_since(shown_at);
                if elapsed >= FOCUS_GRACE {
                    return self.close(CloseReason::FocusLost, now);
                }
                let wait = FOCUS_GRACE - elapsed;
                Task::perform(async move { tokio::time::sleep(wait).await }, move |()| {
                    Message::Popup(PopupMessage::FocusCheck(id))
                })
            }
            PopupEvent::Key(key) => match popup.menu.nav().on_key(popup.hovered, &key) {
                MenuKey::Move(index) => {
                    popup.hovered = Some(index);
                    Task::none()
                }
                MenuKey::Activate(index) => self.select(index, now),
                MenuKey::Dismiss => self.close(CloseReason::Dismissed, now),
                MenuKey::Ignored => Task::none(),
            },
        }
    }

    fn select(&mut self, index: usize, now: Instant) -> Task<Message> {
        let Some(action) = self
            .open
            .as_ref()
            .and_then(|popup| popup.menu.action(index).cloned())
        else {
            return Task::none();
        };
        self.close(CloseReason::Selected, now)
            .chain(Task::done(action))
    }

    fn close(&mut self, reason: CloseReason, now: Instant) -> Task<Message> {
        let Some(popup) = self.open.take() else {
            return Task::none();
        };
        self.last_focus_loss = (reason == CloseReason::FocusLost).then_some((popup.kind, now));
        let closed = match popup.surface {
            Surface::Window(id) => window::close(id),
            Surface::Pending | Surface::Inline { .. } => Task::none(),
        };
        match popup.restore_focus {
            Some(id) if reason == CloseReason::Dismissed => {
                Task::batch([closed, iced::widget::operation::focus(id)])
            }
            _ => closed,
        }
    }
}

fn menu_message(message: MenuMessage) -> Message {
    Message::Popup(PopupMessage::Menu(message))
}

fn popup_event(event: Event, _status: event::Status, id: window::Id) -> Option<Message> {
    let event = match event {
        Event::Window(window::Event::Focused) => PopupEvent::Focused,
        Event::Window(window::Event::Unfocused) => PopupEvent::Unfocused,
        Event::Keyboard(keyboard::Event::KeyPressed { key, .. }) => PopupEvent::Key(key),
        _ => return None,
    };
    Some(Message::Popup(PopupMessage::Event(id, event)))
}

fn owner_of(
    kind: &PopupKind,
    main: window::Id,
    windows: &HashMap<window::Id, WindowKind>,
) -> Option<window::Id> {
    match kind {
        PopupKind::Tray | PopupKind::Entity => Some(main),
        PopupKind::Widget(widget) => windows.iter().find_map(|(id, window)| {
            matches!(window, WindowKind::Widget(w) if w == widget).then_some(*id)
        }),
    }
}

/// Creates the popup window hidden at `size`; it is shown once placed.
fn open_window(
    size: Size,
    position: window::Position,
    transparency: SecondaryTransparency,
) -> (window::Id, Task<window::Id>) {
    window::open(window_settings(size, position, transparency))
}

fn window_settings(
    size: Size,
    position: window::Position,
    transparency: SecondaryTransparency,
) -> window::Settings {
    let mut settings = window::Settings {
        size,
        position,
        visible: false,
        resizable: false,
        minimizable: false,
        decorations: false,
        level: Level::AlwaysOnTop,
        icon: icon::window_icon(),
        exit_on_close_request: false,
        platform_specific: platform_specific(),
        ..window::Settings::default()
    };
    transparency.apply(&mut settings);
    settings
}

#[cfg(windows)]
fn platform_specific() -> window::settings::PlatformSpecific {
    window::settings::PlatformSpecific {
        drag_and_drop: false,
        skip_taskbar: true,
        undecorated_shadow: true,
        corner_preference: window::settings::platform::CornerPreference::Round,
    }
}

#[cfg(target_os = "linux")]
fn platform_specific() -> window::settings::PlatformSpecific {
    window::settings::PlatformSpecific {
        application_id: crate::platform::linux_application_id().to_string(),
        ..window::settings::PlatformSpecific::default()
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
fn platform_specific() -> window::settings::PlatformSpecific {
    window::settings::PlatformSpecific::default()
}

fn physical_anchor(anchor: Anchor) -> Option<(ScreenPoint, Option<ScreenRect>)> {
    match anchor {
        Anchor::Screen { point, avoid } => Some((point, avoid)),
        Anchor::Pointer { .. } => native::cursor().map(|point| (point, None)),
    }
}

fn place_physical(
    id: window::Id,
    target: Option<(ScreenPoint, Option<ScreenRect>)>,
    prefer: Prefer,
) -> Task<Message> {
    let placed = move |placed| Message::Popup(PopupMessage::Placed { window: id, placed });
    let Some((point, avoid)) = target else {
        return Task::done(placed(false));
    };
    window::run(id, move |handle| {
        native::place(handle, point, avoid, prefer)
    })
    .map(placed)
}

/// Asks for the screen position of the anchor in points: the owner's position plus the pointer's
/// place inside it, or a physical point divided by the owner's system scale.
fn resolve_logical(
    owner: Option<window::Id>,
    anchor: Anchor,
    seq: u64,
    app: AppScale,
) -> Task<Message> {
    let resolved = move |at| Message::Popup(PopupMessage::Resolved { seq, at });
    match (owner, anchor) {
        (Some(owner), Anchor::Pointer { local }) => window::position(owner).map(move |origin| {
            let local = app.moved_to(local);
            resolved(origin.map(|origin| Point::new(origin.x + local.x, origin.y + local.y)))
        }),
        (Some(owner), Anchor::Screen { point, .. }) => {
            window::scale_factor(owner).map(move |scale| {
                let scale = if scale > 0.0 { scale } else { 1.0 };
                resolved(Some(Point::new(
                    point.x as f32 / scale,
                    point.y as f32 / scale,
                )))
            })
        }
        (None, Anchor::Screen { point, .. }) => {
            Task::done(resolved(Some(Point::new(point.x as f32, point.y as f32))))
        }
        (None, Anchor::Pointer { .. }) => Task::done(resolved(None)),
    }
}

/// Start of a span of `len` beside the anchor span `[lo, hi]`: ending at `lo` (`before`) or
/// starting at `hi`, flipping to the other side when the preferred one leaves `[min, max]` and the
/// other does not.
fn flip(lo: f64, hi: f64, len: f64, min: f64, max: f64, before: bool) -> f64 {
    let before_start = lo - len;
    let after_start = hi;
    let fits_before = before_start >= min;
    let fits_after = after_start + len <= max;
    if before {
        if fits_before || !fits_after {
            before_start
        } else {
            after_start
        }
    } else if fits_after || !fits_before {
        after_start
    } else {
        before_start
    }
}

/// Top-left corner, in physical pixels, of a popup of `size` next to `anchor`: beside the anchor
/// point horizontally, above or below `avoid` (or the point) vertically, then clamped into the
/// monitor work area.
pub fn place(
    anchor: ScreenPoint,
    avoid: Option<ScreenRect>,
    size: (u32, u32),
    work: WorkArea,
    prefer: Prefer,
) -> ScreenPoint {
    let before = prefer == Prefer::AboveLeft;
    let (width, height) = (f64::from(size.0), f64::from(size.1));
    let (top, bottom) = match avoid {
        Some(rect) => (
            f64::from(rect.y),
            f64::from(rect.y) + f64::from(rect.height),
        ),
        None => (f64::from(anchor.y), f64::from(anchor.y)),
    };
    let left = f64::from(work.x);
    let upper = f64::from(work.y);
    let x = flip(
        f64::from(anchor.x),
        f64::from(anchor.x),
        width,
        left,
        left + f64::from(work.width),
        before,
    );
    let y = flip(
        top,
        bottom,
        height,
        upper,
        upper + f64::from(work.height),
        before,
    );
    let (x, y) = clamp_to_monitor(x as i32, y as i32, size, &[work]);
    ScreenPoint::new(x, y)
}

/// Top-left corner, in the owner's logical pixels, of an inline menu of `size` at `at`, kept
/// inside `bounds`.
pub fn place_inline(at: Point, size: Size, bounds: Size, prefer: Prefer) -> Point {
    let before = prefer == Prefer::AboveLeft;
    let axis = |anchor: f32, len: f32, max: f32| {
        let start = flip(
            f64::from(anchor),
            f64::from(anchor),
            f64::from(len),
            0.0,
            f64::from(max),
            before,
        ) as f32;
        start.min(max - len).max(0.0)
    };
    Point::new(
        axis(at.x, size.width, bounds.width),
        axis(at.y, size.height, bounds.height),
    )
}

#[cfg(windows)]
mod native {
    use std::ffi::c_void;

    use iced::window::raw_window_handle::RawWindowHandle;
    use uplink_host::widgets::window_host::WorkArea;
    use windows::Win32::Foundation::{HWND, POINT, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetWindowRect, SetWindowPos, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    };

    use super::{place as place_at, Prefer, ScreenPoint, ScreenRect};

    #[repr(C)]
    #[derive(Default)]
    struct MonitorInfo {
        size: u32,
        monitor: RECT,
        work: RECT,
        flags: u32,
    }

    const MONITOR_DEFAULTTONEAREST: u32 = 2;

    // The Gdi bindings are not part of this crate's `windows` feature set.
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MonitorFromPoint(point: POINT, flags: u32) -> isize;
        fn GetMonitorInfoW(monitor: isize, info: *mut MonitorInfo) -> i32;
    }

    pub fn cursor() -> Option<ScreenPoint> {
        let mut point = POINT::default();
        // SAFETY: `point` is a valid, writable POINT.
        unsafe { GetCursorPos(&mut point) }.ok()?;
        Some(ScreenPoint::new(point.x, point.y))
    }

    /// The work area of the monitor nearest `point`, in physical pixels.
    fn work_area_at(point: ScreenPoint) -> Option<WorkArea> {
        // SAFETY: MonitorFromPoint has no preconditions; the nearest-monitor flag never returns
        // null while a monitor exists.
        let monitor = unsafe {
            MonitorFromPoint(
                POINT {
                    x: point.x,
                    y: point.y,
                },
                MONITOR_DEFAULTTONEAREST,
            )
        };
        if monitor == 0 {
            return None;
        }
        let mut info = MonitorInfo {
            size: std::mem::size_of::<MonitorInfo>() as u32,
            ..MonitorInfo::default()
        };
        // SAFETY: `info` is a properly sized, initialised MONITORINFO the call fills in.
        let ok = unsafe { GetMonitorInfoW(monitor, &mut info) };
        let work = info.work;
        (ok != 0 && work.right > work.left && work.bottom > work.top).then_some(WorkArea {
            x: work.left,
            y: work.top,
            width: (work.right - work.left) as u32,
            height: (work.bottom - work.top) as u32,
        })
    }

    pub fn place(
        window: &dyn iced::window::Window,
        anchor: ScreenPoint,
        avoid: Option<ScreenRect>,
        prefer: Prefer,
    ) -> bool {
        match try_place(window, anchor, avoid, prefer) {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!("popup placement failed, drawing the menu inline: {error}");
                false
            }
        }
    }

    fn try_place(
        window: &dyn iced::window::Window,
        anchor: ScreenPoint,
        avoid: Option<ScreenRect>,
        prefer: Prefer,
    ) -> Result<(), String> {
        let raw = window
            .window_handle()
            .map_err(|error| format!("window handle unavailable: {error}"))?
            .as_raw();
        let RawWindowHandle::Win32(win32) = raw else {
            return Err("not a Win32 window".into());
        };
        let hwnd = HWND(win32.hwnd.get() as *mut c_void);
        let work = work_area_at(anchor).ok_or("no monitor near the anchor")?;
        let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
        // Landing on the target monitor first lets a DPI change there resize the window (winit
        // keeps its logical size) before it is measured.
        // SAFETY: `hwnd` is the live popup window and this runs on its thread.
        unsafe { SetWindowPos(hwnd, None, work.x, work.y, 0, 0, flags) }
            .map_err(|error| format!("move to monitor: {error}"))?;
        let mut rect = RECT::default();
        // SAFETY: as above; `rect` is a valid, writable RECT.
        unsafe { GetWindowRect(hwnd, &mut rect) }.map_err(|error| format!("measure: {error}"))?;
        let size = (
            (rect.right - rect.left).max(0) as u32,
            (rect.bottom - rect.top).max(0) as u32,
        );
        let at = place_at(anchor, avoid, size, work, prefer);
        // SAFETY: as above.
        unsafe { SetWindowPos(hwnd, None, at.x, at.y, 0, 0, flags) }
            .map_err(|error| format!("move to anchor: {error}"))
    }
}

#[cfg(not(windows))]
mod native {
    use super::{Prefer, ScreenPoint, ScreenRect};

    /// The pointer's screen position is not readable here; the owner-relative position is used.
    pub fn cursor() -> Option<ScreenPoint> {
        None
    }

    pub fn place(
        _window: &dyn iced::window::Window,
        _anchor: ScreenPoint,
        _avoid: Option<ScreenRect>,
        _prefer: Prefer,
    ) -> bool {
        false
    }
}

#[cfg(test)]
mod tests;
