//! One widget window: its creation settings, layering, geometry and frame.
//!
//! The whole frame is the drag handle, eight invisible edges resize it, a close button appears
//! while the pointer is over the widget and a right press opens the widget's menu. Closing only
//! closes the window; the widget stays on the Widgets page.

use std::sync::Arc;

use iced::widget::{button, container, hover, mouse_area, stack, text};
use iced::window::{self, Direction, Level};
use iced::{Background, Border, Color, Element, Length, Point, Rectangle, Size, Task};
use serde_json::Value;
use uplink_host::widgets::config::{WidgetConfig, WidgetGeometry, WidgetMinSize, WidgetMode};
use uplink_host::widgets::window_host::{position_on_screen, ScreenRect};
use uplink_host::widgets::{DesktopLayer, DesktopStacking};

use super::bodies::Body;
use super::kind::WidgetKind;
use super::layout::{floored, frame_padding, FRAME_BORDER};
use super::lib::feed::FeedState;
use super::{MenuRequest, Message};
use crate::config::NetworkRateUnit;
use crate::kit::context_area::ContextArea;
use crate::kit::resize_edges::ResizeEdges;
use crate::motion::{Animate, MotionClock};
use crate::platform::icon;
use crate::theme::color::with_alpha;
use crate::theme::{ButtonKind, Palette};

/// Resize zone thickness; thin because the full strip is only 48 px tall.
const GRIP: f32 = 5.0;
/// Positions at or beyond this are where Windows parks minimised windows; never persisted.
const PARKED_COORDINATE: f32 = -30_000.0;
const REFRESHED: &str = "Refreshed";

/// The window level a widget mode asks for. "On desktop" is a level only where the platform
/// layer says so (X11); on Windows it is a native subclass applied after creation.
pub fn level_for(mode: WidgetMode, stacking: DesktopStacking) -> Level {
    match (mode, stacking) {
        (WidgetMode::AlwaysOnTop, _) => Level::AlwaysOnTop,
        (WidgetMode::OnDesktop, DesktopStacking::AlwaysOnBottom) => Level::AlwaysOnBottom,
        _ => Level::Normal,
    }
}

/// The minimum a window of `config` starts with: the stored minimum when there is one (the
/// live minimum follows once a snapshot names the hardware), else the kind's minimum for its
/// settings. Unknown kinds keep their stored minimum.
pub fn min_size_for(config: &WidgetConfig) -> Size {
    let stored = || {
        let (width, height) = WidgetGeometry::effective_min(config.min_size);
        Size::new(width as f32, height as f32)
    };
    match WidgetKind::from_id(&config.kind) {
        Some(kind) if config.min_size.is_none() => kind.min_size_for_settings(&config.settings),
        _ => stored(),
    }
}

pub fn to_min_size(size: Size) -> WidgetMinSize {
    WidgetMinSize {
        width: f64::from(size.width),
        height: f64::from(size.height),
    }
}

/// Where a restored widget goes: its saved position while enough of it is on a screen,
/// otherwise wherever the OS places it. `screens` is `None` where they cannot be listed.
pub fn restore_position(
    geometry: &WidgetGeometry,
    screens: Option<&[ScreenRect]>,
) -> window::Position {
    let (Some(x), Some(y)) = (geometry.x, geometry.y) else {
        return window::Position::Default;
    };
    if screens.is_none_or(|screens| position_on_screen(geometry, screens)) {
        window::Position::Specific(Point::new(x as f32, y as f32))
    } else {
        window::Position::Default
    }
}

/// Creation settings: frameless, resizable, kept out of the taskbar, at the saved geometry.
pub fn creation_settings(
    config: &WidgetConfig,
    level: Level,
    visible: bool,
    min_size: Size,
) -> window::Settings {
    let geometry = config.geometry;
    window::Settings {
        size: Size::new(
            (geometry.width as f32).max(min_size.width),
            (geometry.height as f32).max(min_size.height),
        ),
        position: restore_position(&geometry, screens().as_deref()),
        min_size: Some(min_size),
        visible,
        resizable: true,
        decorations: false,
        transparent: false,
        level,
        icon: icon::window_icon(),
        exit_on_close_request: false,
        platform_specific: platform_specific(),
        ..window::Settings::default()
    }
}

#[cfg(windows)]
fn platform_specific() -> window::settings::PlatformSpecific {
    window::settings::PlatformSpecific {
        drag_and_drop: false,
        skip_taskbar: true,
        undecorated_shadow: false,
        corner_preference: window::settings::platform::CornerPreference::Round,
    }
}

#[cfg(target_os = "linux")]
fn platform_specific() -> window::settings::PlatformSpecific {
    window::settings::PlatformSpecific {
        application_id: crate::platform::LINUX_APPLICATION_ID.to_string(),
        ..window::settings::PlatformSpecific::default()
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
fn platform_specific() -> window::settings::PlatformSpecific {
    window::settings::PlatformSpecific::default()
}

/// The virtual screen (every monitor's bounding box) on Windows, in physical pixels. Logical
/// positions never exceed their physical value, so the check only errs towards keeping a
/// saved position.
#[cfg(windows)]
fn screens() -> Option<Vec<ScreenRect>> {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };
    // SAFETY: GetSystemMetrics only reads system values and has no preconditions.
    let (x, y, width, height) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    (width > 0 && height > 0).then(|| {
        vec![ScreenRect {
            x: f64::from(x),
            y: f64::from(y),
            width: f64::from(width),
            height: f64::from(height),
        }]
    })
}

/// iced cannot list monitors here, so saved positions are trusted.
#[cfg(not(windows))]
fn screens() -> Option<Vec<ScreenRect>> {
    None
}

/// The work area of the monitor showing a window, in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorkArea {
    pub rect: Rectangle,
    /// `false` when only the monitor's size is known and its left edge is estimated.
    pub origin_known: bool,
}

impl WorkArea {
    /// Left edge of the display width the window expands to.
    pub fn left(&self, window_x: f32) -> f32 {
        if self.origin_known || self.rect.width <= 0.0 {
            self.rect.x
        } else {
            (window_x / self.rect.width).floor() * self.rect.width
        }
    }
}

/// Looks up the work area of the monitor showing window `id`.
#[cfg(windows)]
fn work_area(id: window::Id) -> Task<Option<WorkArea>> {
    window::scale_factor(id).then(move |scale| {
        window::run(id, move |handle| {
            use iced::window::raw_window_handle::RawWindowHandle;
            let raw = handle.window_handle().ok()?.as_raw();
            let RawWindowHandle::Win32(win32) = raw else {
                return None;
            };
            let [left, top, right, bottom] = monitor::work_area(win32.hwnd.get())?;
            let scale = if scale > 0.0 { scale } else { 1.0 };
            Some(WorkArea {
                rect: Rectangle::new(
                    Point::new(left as f32 / scale, top as f32 / scale),
                    Size::new((right - left) as f32 / scale, (bottom - top) as f32 / scale),
                ),
                origin_known: true,
            })
        })
    })
}

#[cfg(not(windows))]
fn work_area(id: window::Id) -> Task<Option<WorkArea>> {
    window::monitor_size(id).map(|size| {
        size.map(|size| WorkArea {
            rect: Rectangle::new(Point::ORIGIN, size),
            origin_known: false,
        })
    })
}

/// Monitor lookup through user32 directly; the Gdi bindings are not part of this crate's
/// `windows` feature set.
#[cfg(windows)]
mod monitor {
    #[repr(C)]
    #[derive(Default)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct MonitorInfo {
        size: u32,
        monitor: Rect,
        work: Rect,
        flags: u32,
    }

    const MONITOR_DEFAULTTONEAREST: u32 = 2;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn MonitorFromWindow(hwnd: isize, flags: u32) -> isize;
        fn GetMonitorInfoW(monitor: isize, info: *mut MonitorInfo) -> i32;
    }

    /// `[left, top, right, bottom]` of the work area in physical pixels.
    pub fn work_area(hwnd: isize) -> Option<[i32; 4]> {
        // SAFETY: `hwnd` is a live window handle owned by this thread (the call runs inside a
        // window task); the defaulting flag never returns a null monitor for a valid window.
        let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        if monitor == 0 {
            return None;
        }
        let mut info = MonitorInfo {
            size: std::mem::size_of::<MonitorInfo>() as u32,
            ..MonitorInfo::default()
        };
        // SAFETY: `info` is a properly sized, initialised MONITORINFO the call fills in.
        let ok = unsafe { GetMonitorInfoW(monitor, &mut info) };
        let work = &info.work;
        (ok != 0 && work.right > work.left).then_some([
            work.left,
            work.top,
            work.right,
            work.bottom,
        ])
    }
}

/// Runs a desktop-layer call on the window's own thread, as the layer requires.
fn on_window_thread(
    id: window::Id,
    desktop: Arc<dyn DesktopLayer>,
    attach: bool,
) -> Task<Result<(), String>> {
    window::run(id, move |handle| {
        let raw = handle
            .window_handle()
            .map_err(|error| format!("window handle unavailable: {error}"))?
            .as_raw();
        if attach {
            desktop.attach(raw)
        } else {
            desktop.detach(raw)
        }
    })
}

/// The tasks that move an open window from layer `from` to `to`. Attaching reports back
/// through [`Message::LayerApplied`].
pub fn relayer(
    widget: &str,
    id: window::Id,
    from: WidgetMode,
    to: WidgetMode,
    desktop: &Arc<dyn DesktopLayer>,
) -> Task<Message> {
    let mut steps = Vec::new();
    if from == WidgetMode::OnDesktop && to != WidgetMode::OnDesktop {
        steps.push(on_window_thread(id, Arc::clone(desktop), false).discard());
    }
    steps.push(window::set_level(id, level_for(to, desktop.stacking())));
    if to == WidgetMode::OnDesktop {
        let widget = widget.to_owned();
        steps.push(
            on_window_thread(id, Arc::clone(desktop), true).map(move |result| {
                Message::LayerApplied {
                    id: widget.clone(),
                    result,
                }
            }),
        );
    }
    chain(steps)
}

/// Detaches (when on the desktop layer) and closes the window.
pub fn destroy(
    id: window::Id,
    layer: WidgetMode,
    desktop: &Arc<dyn DesktopLayer>,
) -> Task<Message> {
    let mut steps = Vec::new();
    if layer == WidgetMode::OnDesktop {
        steps.push(on_window_thread(id, Arc::clone(desktop), false).discard());
    }
    steps.push(window::close(id));
    chain(steps)
}

/// Turns pointer passthrough on or off for an open window.
pub fn passthrough(id: window::Id, enabled: bool) -> Task<Message> {
    if enabled {
        window::enable_mouse_passthrough(id)
    } else {
        window::disable_mouse_passthrough(id)
    }
}

/// Runs tasks one after the other.
pub fn chain(tasks: Vec<Task<Message>>) -> Task<Message> {
    tasks
        .into_iter()
        .reduce(Task::chain)
        .unwrap_or_else(Task::none)
}

/// State of one open widget window.
#[derive(Debug)]
pub struct WidgetWindow {
    pub widget: String,
    pub window: window::Id,
    kind: Option<WidgetKind>,
    pub layer: WidgetMode,
    pub visible: bool,
    pub size: Size,
    pub position: Option<Point>,
    pub min_size: Size,
    expanded_from: Option<(Point, Size)>,
    pub feed: FeedState,
    body: Body,
    /// Passthrough as last applied to the window.
    click_through: bool,
    /// The "Refreshed" note while it shows, tagged so only the latest refresh clears it.
    refreshed: Option<u64>,
}

impl WidgetWindow {
    pub fn new(
        config: &WidgetConfig,
        window: window::Id,
        layer: WidgetMode,
        visible: bool,
        size: Size,
        min_size: Size,
    ) -> Self {
        Self {
            widget: config.id.clone(),
            window,
            kind: WidgetKind::from_id(&config.kind),
            layer,
            visible,
            size,
            position: config
                .geometry
                .x
                .zip(config.geometry.y)
                .map(|(x, y)| Point::new(x as f32, y as f32)),
            min_size,
            expanded_from: None,
            feed: FeedState::default(),
            body: Body::new(&config.kind, &config.settings),
            click_through: config.click_through,
            refreshed: None,
        }
    }

    pub fn kind(&self) -> Option<WidgetKind> {
        self.kind
    }

    /// Whether a full strip is stretched to the display width and can go back.
    pub fn expanded(&self) -> bool {
        self.expanded_from.is_some()
    }

    pub fn click_through(&self) -> bool {
        self.click_through
    }

    /// Follows the stored click-through setting; the passthrough task when it changed.
    pub fn set_click_through(&mut self, enabled: bool) -> Option<Task<Message>> {
        if self.click_through == enabled {
            return None;
        }
        self.click_through = enabled;
        Some(passthrough(self.window, enabled))
    }

    /// Shows the "Refreshed" note under `tag` until [`Self::clear_refreshed`] gets the same tag.
    pub fn show_refreshed(&mut self, tag: u64) {
        self.refreshed = Some(tag);
    }

    /// Hides the note unless a later refresh replaced it; `true` when it was hidden.
    pub fn clear_refreshed(&mut self, tag: u64) -> bool {
        if self.refreshed == Some(tag) {
            self.refreshed = None;
            return true;
        }
        false
    }

    /// Re-derives the body from the window's feed.
    pub fn refresh(&mut self, unit: NetworkRateUnit, clock: &MotionClock) {
        self.body.apply(&self.feed, unit, clock);
    }

    /// The minimum the shown tiles need, when it differs from the current one. Waits for a
    /// snapshot, which is what decides how many drive and GPU tiles there are.
    pub fn wanted_min_size(&self) -> Option<Size> {
        self.feed.snapshot.as_ref()?;
        let kind = self.kind?;
        let wanted = kind.live_min_size(self.body.tile_count().unwrap_or(0));
        (wanted != self.min_size).then_some(wanted)
    }

    /// New settings pushed from the Widgets page.
    pub fn set_settings(&mut self, settings: &Value, unit: NetworkRateUnit, clock: &MotionClock) {
        self.body.set_settings(settings);
        self.refresh(unit, clock);
    }

    /// Applies a new minimum; also grows the window when it is currently below it, because a
    /// minimum only constrains future resizes.
    pub fn set_min_size(&mut self, min_size: Size) -> Task<Message> {
        let min_size = floored(min_size);
        self.min_size = min_size;
        let mut steps = vec![window::set_min_size(self.window, Some(min_size))];
        if self.size.width < min_size.width || self.size.height < min_size.height {
            let grown = Size::new(
                self.size.width.max(min_size.width),
                self.size.height.max(min_size.height),
            );
            self.size = grown;
            steps.push(window::resize(self.window, grown));
        }
        chain(steps)
    }

    /// Records a move; `false` for the parking position of a minimised window.
    pub fn moved(&mut self, position: Point) -> bool {
        if position.x <= PARKED_COORDINATE || position.y <= PARKED_COORDINATE {
            return false;
        }
        self.position = Some(position);
        true
    }

    /// Records a resize; `false` for the zero size a minimised window reports.
    pub fn resized(&mut self, size: Size) -> bool {
        if size.width <= 0.0 || size.height <= 0.0 {
            return false;
        }
        self.size = size;
        true
    }

    /// Double-click on a full strip: back to the size it had before expanding, or out to the
    /// display width.
    pub fn toggle_expand(&mut self) -> Task<Message> {
        if !self.kind.is_some_and(WidgetKind::expands_to_display_width) {
            return Task::none();
        }
        if let Some((position, size)) = self.expanded_from.take() {
            return chain(vec![
                window::move_to(self.window, position),
                window::resize(self.window, size),
            ]);
        }
        let widget = self.widget.clone();
        let id = self.window;
        window::position(id).then(move |position| {
            let widget = widget.clone();
            work_area(id).map(move |area| Message::Expand {
                id: widget.clone(),
                position,
                area,
            })
        })
    }

    /// Expands to the display width the work-area lookup found, keeping the height. A window
    /// already that wide (expanded in an earlier session, so there is nothing to return to)
    /// collapses to its live minimum width instead.
    pub fn expand(&mut self, position: Option<Point>, area: Option<WorkArea>) -> Task<Message> {
        let Some(area) = area else {
            return Task::none();
        };
        let position = position.or(self.position).unwrap_or(Point::ORIGIN);
        if self.size.width + 1.0 >= area.rect.width {
            return window::resize(
                self.window,
                Size::new(self.min_size.width, self.size.height),
            );
        }
        self.expanded_from = Some((position, self.size));
        let left = area.left(position.x);
        let width = area.rect.width.max(self.min_size.width);
        chain(vec![
            window::move_to(self.window, Point::new(left, position.y)),
            window::resize(self.window, Size::new(width, self.size.height)),
        ])
    }

    pub fn view<'a>(&'a self, palette: &Palette, clock: &MotionClock) -> Element<'a, Message> {
        let p = *palette;
        let id = self.widget.clone();
        let body = container(self.body.view(&p, clock))
            .padding(frame_padding())
            .width(Length::Fill)
            .height(Length::Fill)
            .clip(true);
        let mut handle = mouse_area(body).on_press(Message::Drag(id.clone()));
        if self.kind.is_some_and(WidgetKind::expands_to_display_width) {
            handle = handle.on_double_click(Message::ToggleExpand(id.clone()));
        }
        // Resize edges and the close button sit above this layer and take presses over them.
        let menu_id = id.clone();
        let handle = ContextArea::new(handle, move |local| {
            Message::Menu(MenuRequest::Open {
                id: menu_id.clone(),
                local,
            })
        });
        let framed = container(handle)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_| container::Style {
                text_color: Some(p.text),
                background: Some(Background::Color(p.panel)),
                border: Border {
                    color: p.border,
                    width: FRAME_BORDER,
                    radius: 0.0.into(),
                },
                ..container::Style::default()
            });
        let mut base = stack![framed];
        if let Some(problem) = &self.feed.problem {
            base = base.push(status_badge(problem, p.warning, &p));
        } else if self.refreshed.is_some() {
            base = base.push(status_badge(REFRESHED, p.success, &p));
        }
        let close = container(
            button(text("×").size(12).color(p.text_secondary))
                .padding([0, 5])
                .style(p.button(ButtonKind::Ghost))
                .on_press(Message::Close(id.clone())),
        )
        .padding([GRIP + 1.0, GRIP + 2.0])
        .align_right(Length::Fill)
        .align_top(Length::Fill);
        let edges =
            ResizeEdges::new(move |direction: Direction| Message::Resize(id.clone(), direction))
                .grip(GRIP)
                .view();
        stack![hover(base, close), edges].into()
    }
}

impl Animate for WidgetWindow {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        self.visible && self.body.is_animating(clock)
    }
}

/// Small notice over the body (a feed problem, or "Refreshed" after a manual refresh); it never
/// takes layout space, so a 48 px strip keeps its tiles.
fn status_badge<'a>(message: &'a str, color: Color, p: &Palette) -> Element<'a, Message> {
    let p = *p;
    container(
        container(
            text(message)
                .size(10)
                .color(color)
                .wrapping(text::Wrapping::None),
        )
        .padding([1, 4])
        .clip(true)
        .style(move |_| container::Style {
            background: Some(Background::Color(with_alpha(p.panel, 0.92))),
            border: Border {
                color: with_alpha(color, 0.6),
                width: 1.0,
                radius: 3.0.into(),
            },
            ..container::Style::default()
        }),
    )
    .padding([2, GRIP as u16 + 2])
    .align_left(Length::Fill)
    .align_bottom(Length::Fill)
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geometry(x: Option<f64>, y: Option<f64>) -> WidgetGeometry {
        WidgetGeometry {
            x,
            y,
            width: 940.0,
            height: 48.0,
        }
    }

    const SCREEN: ScreenRect = ScreenRect {
        x: 0.0,
        y: 0.0,
        width: 1920.0,
        height: 1080.0,
    };

    #[test]
    fn modes_map_to_levels() {
        assert_eq!(
            level_for(WidgetMode::Window, DesktopStacking::Normal),
            Level::Normal
        );
        assert_eq!(
            level_for(WidgetMode::AlwaysOnTop, DesktopStacking::AlwaysOnBottom),
            Level::AlwaysOnTop
        );
        assert_eq!(
            level_for(WidgetMode::OnDesktop, DesktopStacking::AlwaysOnBottom),
            Level::AlwaysOnBottom
        );
        assert_eq!(
            level_for(WidgetMode::OnDesktop, DesktopStacking::Normal),
            Level::Normal
        );
    }

    #[test]
    fn saved_positions_are_restored_only_while_on_a_screen() {
        let on = geometry(Some(100.0), Some(50.0));
        assert!(matches!(
            restore_position(&on, Some(&[SCREEN])),
            window::Position::Specific(p) if p == Point::new(100.0, 50.0)
        ));
        assert!(matches!(
            restore_position(&geometry(Some(5000.0), Some(50.0)), Some(&[SCREEN])),
            window::Position::Default
        ));
        assert!(matches!(
            restore_position(&geometry(None, None), Some(&[SCREEN])),
            window::Position::Default
        ));
        assert!(matches!(
            restore_position(&geometry(Some(5000.0), Some(50.0)), None),
            window::Position::Specific(_)
        ));
    }

    #[test]
    fn unknown_kinds_keep_their_stored_minimum() {
        let config = WidgetConfig {
            id: "a".into(),
            kind: "from-the-future".into(),
            mode: WidgetMode::Window,
            open: true,
            geometry: geometry(None, None),
            min_size: Some(WidgetMinSize {
                width: 300.0,
                height: 90.0,
            }),
            settings: Value::Null,
            click_through: false,
        };
        assert_eq!(min_size_for(&config), Size::new(300.0, 90.0));
        let full = WidgetConfig {
            kind: "full".into(),
            settings: serde_json::json!({ "tiles": ["memory", "cpu-load"] }),
            ..config
        };
        assert_eq!(min_size_for(&full), Size::new(300.0, 90.0));
        let unsized_full = WidgetConfig {
            min_size: None,
            ..full
        };
        assert_eq!(min_size_for(&unsized_full), Size::new(204.0, 48.0));
    }

    #[test]
    fn an_estimated_work_area_snaps_to_the_monitor_the_window_is_on() {
        let estimated = WorkArea {
            rect: Rectangle::new(Point::ORIGIN, Size::new(1920.0, 1040.0)),
            origin_known: false,
        };
        assert_eq!(estimated.left(2500.0), 1920.0);
        assert_eq!(estimated.left(300.0), 0.0);
        let known = WorkArea {
            rect: Rectangle::new(Point::new(-1280.0, 0.0), Size::new(1280.0, 1000.0)),
            origin_known: true,
        };
        assert_eq!(known.left(-500.0), -1280.0);
    }
}
