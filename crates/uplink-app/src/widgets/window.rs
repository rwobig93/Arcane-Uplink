//! One widget window: its creation settings, layering, geometry and frame.
//!
//! The whole frame is the drag handle, eight invisible edges resize it and a right press opens
//! the widget's menu, which also closes it. Closing only closes the window; the widget stays on
//! the Widgets page.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::widget::{container, mouse_area, stack, text};
use iced::window::{self, Direction, Level};
use iced::{Background, Border, Color, Element, Length, Point, Rectangle, Size, Task};
use serde_json::Value;
use uplink_host::widgets::config::{WidgetConfig, WidgetGeometry, WidgetMinSize, WidgetMode};
use uplink_host::widgets::desktop::{DisplayInfo, DisplayRect};
use uplink_host::widgets::window_host::{position_on_screen, ScreenRect};
use uplink_host::widgets::{DesktopLayer, DesktopStacking, DockRequest, WidgetManager};

use super::bodies::memory_grid::MemoryReading;
use super::bodies::Body;
use super::kind::WidgetKind;
use super::layout::{floored, frame_padding, FRAME_BORDER};
use super::lib::feed::FeedState;
use super::{MenuRequest, Message};
use crate::config::{HomeLocation, NetworkRateUnit};
use crate::features::network::LiveSnapshot;
use crate::kit::context_area::ContextArea;
use crate::kit::resize_edges::ResizeEdges;
use crate::motion::{FramePace, MotionClock};
use crate::platform::icon;
use crate::scale::{keep_inside, AppScale, Scales};
use crate::shell::ctx::SecondaryTransparency;
use crate::theme::color::with_alpha;
use crate::theme::Palette;

/// Resize zone thickness; thin because the full strip is only 48 px tall.
const GRIP: f32 = 5.0;
/// Positions at or beyond this are where Windows parks minimised windows; never persisted.
const PARKED_COORDINATE: f32 = -30_000.0;
const REFRESHED: &str = "Refreshed";
/// Two presses closer than this are a double-click, so the second must not start a window drag.
const DOUBLE_CLICK: Duration = Duration::from_millis(300);
/// How long a window must stay put before a fit-width strip is pulled back across its display,
/// so the correction does not fight a drag that is still going.
const SETTLE: Duration = Duration::from_millis(250);
/// Logical pixels a strip may be off its pinned place and still count as there; converting
/// between logical and physical pixels rounds by up to one.
const PIN_TOLERANCE: f32 = 1.0;

/// Whether the session lets an app read and set a window's position, which fitting to the
/// screen width needs. Wayland does neither.
pub fn can_fit_width() -> bool {
    #[cfg(target_os = "linux")]
    {
        use uplink_host::widgets::desktop_linux::SessionType;
        SessionType::detect() == SessionType::X11
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

/// The window level a widget mode asks for. "On desktop" is a level only where the platform
/// layer says so (X11); on Windows it is a native subclass applied after creation. A docked
/// widget stays above other windows, like a taskbar.
pub fn level_for(mode: WidgetMode, stacking: DesktopStacking) -> Level {
    match (mode, stacking) {
        (WidgetMode::AlwaysOnTop | WidgetMode::Dock, _) => Level::AlwaysOnTop,
        (WidgetMode::OnDesktop, DesktopStacking::AlwaysOnBottom) => Level::AlwaysOnBottom,
        _ => Level::Normal,
    }
}

/// The minimum a window of `config` starts with: the stored minimum when there is one (the
/// kind's minimum replaces it as the window opens, see [`WidgetWindow::wanted_min_size`]),
/// else the kind's minimum. Unknown kinds keep their stored minimum.
pub fn min_size_for(config: &WidgetConfig) -> Size {
    let stored = || {
        let (width, height) = WidgetGeometry::effective_min(config.min_size);
        Size::new(width as f32, height as f32)
    };
    match WidgetKind::from_id(&config.kind) {
        Some(kind) if config.min_size.is_none() => kind.min_size(),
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
    transparency: SecondaryTransparency,
    app: AppScale,
) -> window::Settings {
    let geometry = config.geometry;
    let mut settings = window::Settings {
        size: Size::new(
            (geometry.width as f32).max(min_size.width),
            (geometry.height as f32).max(min_size.height),
        ),
        position: restore_position(&geometry, screens().as_deref()),
        // Unlike the size, iced does not apply the interface scale to it.
        min_size: Some(app.to_points(min_size)),
        visible,
        resizable: true,
        decorations: false,
        level,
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
        undecorated_shadow: false,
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

/// The work area of the monitor showing a window, in points; the sizes it is asked about and
/// answers with are points too.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorkArea {
    pub rect: Rectangle,
    /// `false` when only the monitor's size is known and its left edge is estimated.
    pub origin_known: bool,
}

impl WorkArea {
    /// Where a window of `window_height` at `position` goes to span the display width, and the
    /// size it gets. A known area pulls the rectangle back inside it; an estimated one only
    /// offers the width and the guessed left edge.
    pub fn expanded(&self, position: Point, window_height: f32, min_width: f32) -> Rectangle {
        let width = self.rect.width.max(min_width);
        let mut left = self.left(position.x);
        let mut top = position.y;
        if self.origin_known {
            left = left
                .min(self.rect.x + self.rect.width - width)
                .max(self.rect.x);
            top = top
                .min(self.rect.y + self.rect.height - window_height)
                .max(self.rect.y);
        }
        Rectangle::new(Point::new(left, top), Size::new(width, window_height))
    }

    /// Left edge of the display width the window expands to.
    pub fn left(&self, window_x: f32) -> f32 {
        if self.origin_known || self.rect.width <= 0.0 {
            self.rect.x
        } else {
            (window_x / self.rect.width).floor() * self.rect.width
        }
    }

    /// The area of the display a window (`window`, physical pixels) mostly sits on, in points at
    /// the system `scale`. Built from display bounds where there is no per-monitor work area
    /// (X11), so panels and docks on that display are not subtracted: a strip pinned to it stays
    /// inside the display, not clear of its panels. `None` when no display is listed.
    pub fn of_display(displays: &[DisplayInfo], window: DisplayRect, scale: f32) -> Option<Self> {
        let bounds = DisplayInfo::containing(displays, window)?.bounds;
        let scale = if scale > 0.0 { scale } else { 1.0 };
        Some(Self {
            rect: Rectangle::new(
                Point::new(bounds.x as f32 / scale, bounds.y as f32 / scale),
                Size::new(bounds.width as f32 / scale, bounds.height as f32 / scale),
            ),
            origin_known: true,
        })
    }

    /// Whether a window of `size` is a fit-width strip on this area: as wide as the area, or
    /// still exactly as wide as it was last fitted (`fitted`), which differs from this area's
    /// width right after a move to another display.
    pub fn holds_fit_width(&self, size: Size, fitted: Option<f32>) -> bool {
        size.width + PIN_TOLERANCE >= self.rect.width
            || fitted.is_some_and(|width| (size.width - width).abs() <= PIN_TOLERANCE)
    }

    /// Where a fit-width window at `position` of `size` belongs: at the area's left edge, as
    /// wide as the area (or its minimum, when wider), with its top kept inside the area.
    /// `None` when it is already there, so the move this causes settles without another, and
    /// for an estimated area, whose left edge is only a guess.
    pub fn pin_to_width(&self, position: Point, size: Size, min_width: f32) -> Option<Rectangle> {
        if !self.origin_known {
            return None;
        }
        let target = self.expanded(position, size.height, min_width);
        let off = |now: f32, wanted: f32| (now - wanted).abs() > PIN_TOLERANCE;
        (off(position.x, target.x) || off(position.y, target.y) || off(size.width, target.width))
            .then_some(target)
    }
}

/// What keeps a fit-width strip across its display, shared between a window and the pins
/// waiting for it to settle.
#[derive(Debug, Default)]
struct WidthPin {
    /// Counts moves and resizes; a pending pin gives way when a later one arrived.
    turn: AtomicU64,
    /// Bits of the logical width the strip was last fitted to; zero when it is not fitted.
    fitted: AtomicU32,
}

impl WidthPin {
    /// Starts a new turn and returns it.
    fn next_turn(&self) -> u64 {
        self.turn.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn is_latest(&self, turn: u64) -> bool {
        self.turn.load(Ordering::Relaxed) == turn
    }

    fn fitted(&self) -> Option<f32> {
        let width = f32::from_bits(self.fitted.load(Ordering::Relaxed));
        (width > 0.0).then_some(width)
    }

    fn set_fitted(&self, width: Option<f32>) {
        let bits = width.filter(|width| *width > 0.0).map_or(0, f32::to_bits);
        self.fitted.store(bits, Ordering::Relaxed);
    }

    /// Decides for a settled window at `position` of `size` on `area`: remembers whether it is
    /// a fit-width strip and returns where it has to go, if anywhere.
    fn settle(
        &self,
        area: &WorkArea,
        position: Point,
        size: Size,
        min_width: f32,
    ) -> Option<Rectangle> {
        if !area.holds_fit_width(size, self.fitted()) {
            self.set_fitted(None);
            return None;
        }
        let target = area.pin_to_width(position, size, min_width);
        self.set_fitted(Some(target.map_or(size.width, |target| target.width)));
        target
    }
}

/// A window's place and the area it belongs to, read together so they share one scale factor.
#[derive(Debug, Clone, Copy)]
enum PinLookup {
    /// The user is still dragging or resizing the window; only Windows can tell.
    #[cfg_attr(not(windows), allow(dead_code))]
    Moving,
    Found {
        position: Point,
        size: Size,
        area: WorkArea,
    },
}

/// One pending pin of a window's width, run once the window has settled.
#[derive(Clone)]
struct PinJob {
    window: window::Id,
    pin: Arc<WidthPin>,
    turn: u64,
    min_width: f32,
    app: AppScale,
    desktop: Arc<dyn DesktopLayer>,
}

impl PinJob {
    fn after_settling(self) -> Task<Message> {
        Task::future(async { tokio::time::sleep(SETTLE).await }).then(move |()| self.clone().run())
    }

    fn run(self) -> Task<Message> {
        if !self.pin.is_latest(self.turn) {
            return Task::none();
        }
        pin_lookup(self.window, self.app, Arc::clone(&self.desktop)).then(
            move |lookup| match lookup {
                // Checked again later rather than fought now: a move inside the drag loop is
                // undone by the next pointer motion.
                Some(PinLookup::Moving) => self.clone().after_settling(),
                Some(PinLookup::Found {
                    position,
                    size,
                    area,
                }) => self.apply(position, self.app.to_points(size), &area),
                None => Task::none(),
            },
        )
    }

    fn apply(&self, position: Point, size: Size, area: &WorkArea) -> Task<Message> {
        if !self.pin.is_latest(self.turn) {
            return Task::none();
        }
        let min_width = self.min_width * self.app.factor();
        let target = self.pin.settle(area, position, size, min_width);
        let mut steps = Vec::new();
        if let Some(target) = target {
            steps.push(window::move_to(self.window, target.position()));
            if (target.width - size.width).abs() > PIN_TOLERANCE {
                steps.push(window::resize(
                    self.window,
                    self.app.to_content(target.size()),
                ));
            }
        }
        steps.push(hold_fit_width(
            self.window,
            &self.desktop,
            self.pin.fitted().is_some(),
        ));
        chain(steps)
    }
}

/// Holds the strip across the work area of the display it is on while the user drags it
/// (`hold`), or lets it move freely again. The settle pin stays the fallback for display and
/// scale changes and for drags to another display.
#[cfg(windows)]
fn hold_fit_width(id: window::Id, desktop: &Arc<dyn DesktopLayer>, hold: bool) -> Task<Message> {
    let desktop = Arc::clone(desktop);
    window::run(id, move |handle| {
        use iced::window::raw_window_handle::RawWindowHandle;
        let Ok(raw) = handle.window_handle().map(|handle| handle.as_raw()) else {
            return;
        };
        let RawWindowHandle::Win32(win32) = raw else {
            return;
        };
        let area = hold
            .then(|| monitor::work_area(win32.hwnd.get()))
            .flatten()
            .map(|[left, top, right, bottom]| DisplayRect {
                x: left,
                y: top,
                width: (right - left).max(0) as u32,
                height: (bottom - top).max(0) as u32,
            });
        let _ = match area {
            Some(area) => desktop.hold_width(raw, area),
            None => desktop.release_width(raw),
        };
    })
    .discard()
}

#[cfg(not(windows))]
fn hold_fit_width(_id: window::Id, _desktop: &Arc<dyn DesktopLayer>, _hold: bool) -> Task<Message> {
    Task::none()
}

/// Reads where window `id` is and the area it should span; `None` where positions cannot be
/// read (Wayland) or no area is known.
fn pin_lookup(
    id: window::Id,
    app: AppScale,
    desktop: Arc<dyn DesktopLayer>,
) -> Task<Option<PinLookup>> {
    window::position(id).then(move |position| {
        let Some(position) = position else {
            return Task::done(None);
        };
        let desktop = Arc::clone(&desktop);
        window::size(id).then(move |size| {
            let desktop = Arc::clone(&desktop);
            window::scale_factor(id).then(move |system| {
                let scales = Scales::new(system, app);
                area_to_pin(id, position, size, scales, Arc::clone(&desktop))
            })
        })
    })
}

/// The work area of the monitor showing the window, unless the user is moving or resizing it.
#[cfg(windows)]
fn area_to_pin(
    id: window::Id,
    position: Point,
    size: Size,
    scales: Scales,
    _desktop: Arc<dyn DesktopLayer>,
) -> Task<Option<PinLookup>> {
    window::run(id, move |handle| {
        use iced::window::raw_window_handle::RawWindowHandle;
        let raw = handle.window_handle().ok()?.as_raw();
        let RawWindowHandle::Win32(win32) = raw else {
            return None;
        };
        let hwnd = win32.hwnd.get();
        if monitor::in_move_loop(hwnd) {
            return Some(PinLookup::Moving);
        }
        let area = area_of(scales, monitor::work_area(hwnd)?);
        Some(PinLookup::Found {
            position,
            size,
            area,
        })
    })
}

/// The bounds of the display the window mostly sits on; see [`WorkArea::of_display`].
#[cfg(not(windows))]
fn area_to_pin(
    _id: window::Id,
    position: Point,
    size: Size,
    scales: Scales,
    desktop: Arc<dyn DesktopLayer>,
) -> Task<Option<PinLookup>> {
    let window = scales.physical_rect(position, size);
    let area = WorkArea::of_display(&desktop.displays(), window, scales.system());
    Task::done(area.map(|area| PinLookup::Found {
        position,
        size,
        area,
    }))
}

/// A work area `[left, top, right, bottom]` in physical pixels, in points.
#[cfg(windows)]
fn area_of(scales: Scales, [left, top, right, bottom]: [i32; 4]) -> WorkArea {
    WorkArea {
        rect: scales.area_points(DisplayRect {
            x: left,
            y: top,
            width: (right - left).max(0) as u32,
            height: (bottom - top).max(0) as u32,
        }),
        origin_known: true,
    }
}

/// Looks up the work area of the monitor showing window `id`, drawn at the interface scale `app`.
#[cfg(windows)]
pub(crate) fn work_area(id: window::Id, app: AppScale) -> Task<Option<WorkArea>> {
    window::scale_factor(id).then(move |system| {
        window::run(id, move |handle| {
            use iced::window::raw_window_handle::RawWindowHandle;
            let raw = handle.window_handle().ok()?.as_raw();
            let RawWindowHandle::Win32(win32) = raw else {
                return None;
            };
            let scales = Scales::new(system, app);
            Some(area_of(scales, monitor::work_area(win32.hwnd.get())?))
        })
    })
}

#[cfg(not(windows))]
pub(crate) fn work_area(id: window::Id, app: AppScale) -> Task<Option<WorkArea>> {
    window::monitor_size(id).map(move |size| {
        size.map(|size| WorkArea {
            rect: Rectangle::new(Point::ORIGIN, app.to_points(size)),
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

    /// Whether `hwnd` is inside the system's modal move or size loop, i.e. the user is still
    /// dragging or resizing it.
    pub fn in_move_loop(hwnd: isize) -> bool {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            GetGUIThreadInfo, GetWindowThreadProcessId, GUITHREADINFO, GUI_INMOVESIZE,
        };
        let window = HWND(hwnd as *mut std::ffi::c_void);
        // SAFETY: `hwnd` is a live window handle; the call only reads its owning thread.
        let thread = unsafe { GetWindowThreadProcessId(window, None) };
        if thread == 0 {
            return false;
        }
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..GUITHREADINFO::default()
        };
        // SAFETY: `info` is a properly sized, initialised GUITHREADINFO the call fills in.
        let read = unsafe { GetGUIThreadInfo(thread, &mut info) }.is_ok();
        read && info.flags.contains(GUI_INMOVESIZE) && info.hwndMoveSize == window
    }
}

/// Where a widget docks, and where it goes back to when it leaves the dock.
#[derive(Debug, Clone, PartialEq)]
pub struct Placement {
    pub monitor: Option<String>,
    /// The saved floating geometry; its height is also the docked height.
    pub geometry: WidgetGeometry,
    pub app: AppScale,
}

impl Placement {
    pub fn of(config: &WidgetConfig, app: AppScale) -> Self {
        Self {
            monitor: config.monitor.clone(),
            geometry: config.geometry,
            app,
        }
    }
}

/// One desktop-layer call.
#[derive(Debug, Clone)]
enum LayerCall {
    Attach,
    Detach,
    Dock(DockRequest),
    Undock,
}

/// Runs a desktop-layer call on the window's own thread, as the layer requires.
fn on_window_thread(
    id: window::Id,
    desktop: Arc<dyn DesktopLayer>,
    call: LayerCall,
) -> Task<Result<(), String>> {
    window::run(id, move |handle| {
        let raw = handle
            .window_handle()
            .map_err(|error| format!("window handle unavailable: {error}"))?
            .as_raw();
        match &call {
            LayerCall::Attach => desktop.attach(raw),
            LayerCall::Detach => desktop.detach(raw),
            LayerCall::Dock(request) => desktop.dock(raw, request),
            LayerCall::Undock => desktop.undock(raw),
        }
    })
}

/// Docks the window at its current scale factor, which X11 uses for the docked height.
fn dock_window(
    id: window::Id,
    desktop: &Arc<dyn DesktopLayer>,
    placement: &Placement,
) -> Task<Result<(), String>> {
    let desktop = Arc::clone(desktop);
    let monitor = placement.monitor.clone();
    // The desktop layer multiplies by the system scale alone.
    let height = placement.geometry.height * f64::from(placement.app.factor());
    window::scale_factor(id).then(move |scale| {
        let request = DockRequest {
            monitor: monitor.clone(),
            height,
            scale: f64::from(scale),
        };
        on_window_thread(id, Arc::clone(&desktop), LayerCall::Dock(request))
    })
}

/// Leaves the dock and puts the window back at its saved floating geometry.
fn undock_window(
    id: window::Id,
    desktop: &Arc<dyn DesktopLayer>,
    placement: &Placement,
) -> Task<Message> {
    let geometry = placement.geometry;
    let mut steps = vec![on_window_thread(id, Arc::clone(desktop), LayerCall::Undock).discard()];
    if let (Some(x), Some(y)) = (geometry.x, geometry.y) {
        steps.push(window::move_to(id, Point::new(x as f32, y as f32)));
    }
    steps.push(window::resize(
        id,
        Size::new(geometry.width as f32, geometry.height as f32),
    ));
    chain(steps)
}

fn applied(widget: &str, task: Task<Result<(), String>>) -> Task<Message> {
    let widget = widget.to_owned();
    task.map(move |result| Message::LayerApplied {
        id: widget.clone(),
        result,
    })
}

/// The tasks that move an open window from layer `from` to `to`. Attaching and docking
/// report back through [`Message::LayerApplied`]; docking again from `Dock` applies a new
/// display.
pub fn relayer(
    widget: &str,
    id: window::Id,
    from: WidgetMode,
    to: WidgetMode,
    desktop: &Arc<dyn DesktopLayer>,
    placement: &Placement,
) -> Task<Message> {
    let mut steps = Vec::new();
    if from == WidgetMode::OnDesktop && to != WidgetMode::OnDesktop {
        steps.push(on_window_thread(id, Arc::clone(desktop), LayerCall::Detach).discard());
    }
    if from == WidgetMode::Dock && to != WidgetMode::Dock {
        steps.push(undock_window(id, desktop, placement));
    }
    steps.push(window::set_level(id, level_for(to, desktop.stacking())));
    match to {
        WidgetMode::OnDesktop => steps.push(applied(
            widget,
            on_window_thread(id, Arc::clone(desktop), LayerCall::Attach),
        )),
        WidgetMode::Dock => steps.push(applied(widget, dock_window(id, desktop, placement))),
        WidgetMode::Window | WidgetMode::AlwaysOnTop => {}
    }
    chain(steps)
}

/// The display a widget with no saved display should dock to so it stays where it is: the
/// one `window` mostly sits on. `None` when a display is already saved or none can be listed.
pub fn display_to_pin(
    saved: Option<&str>,
    displays: &[DisplayInfo],
    window: DisplayRect,
) -> Option<String> {
    if saved.is_some() {
        return None;
    }
    DisplayInfo::containing(displays, window).map(|display| display.id.clone())
}

/// The window's outer rectangle in physical pixels; `None` where the session does not report
/// window positions (Wayland).
fn physical_rect(id: window::Id, app: AppScale) -> Task<Option<DisplayRect>> {
    window::position(id).then(move |position| {
        let Some(position) = position else {
            return Task::done(None);
        };
        window::size(id).then(move |size| {
            window::scale_factor(id)
                .map(move |system| Some(Scales::new(system, app).physical_rect(position, size)))
        })
    })
}

/// Docks a window that has no saved display on the display it currently sits on, and saves
/// that display so the dock keeps it. Falls back to a plain [`relayer`] when the position or
/// the displays are unknown. The saved display makes the manager push the config once more,
/// which docks the window to that same display again; the dock call is idempotent.
pub fn dock_on_current_display(
    widget: &str,
    id: window::Id,
    from: WidgetMode,
    desktop: &Arc<dyn DesktopLayer>,
    placement: &Placement,
    manager: &Arc<WidgetManager>,
) -> Task<Message> {
    let widget = widget.to_owned();
    let desktop = Arc::clone(desktop);
    let placement = placement.clone();
    let manager = Arc::clone(manager);
    physical_rect(id, placement.app).then(move |rect| {
        let pinned = rect.and_then(|rect| {
            display_to_pin(placement.monitor.as_deref(), &desktop.displays(), rect)
        });
        let mut placement = placement.clone();
        if let Some(display) = pinned {
            let _ = manager.set_monitor(&widget, Some(display.clone()));
            placement.monitor = Some(display);
        }
        relayer(&widget, id, from, WidgetMode::Dock, &desktop, &placement)
    })
}

/// Detaches or undocks (when on such a layer) and closes the window.
pub fn destroy(
    id: window::Id,
    layer: WidgetMode,
    desktop: &Arc<dyn DesktopLayer>,
) -> Task<Message> {
    let mut steps = Vec::new();
    match layer {
        WidgetMode::OnDesktop => {
            steps.push(on_window_thread(id, Arc::clone(desktop), LayerCall::Detach).discard());
        }
        WidgetMode::Dock => {
            steps.push(on_window_thread(id, Arc::clone(desktop), LayerCall::Undock).discard());
        }
        WidgetMode::Window | WidgetMode::AlwaysOnTop => {}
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
    /// The display it docks to, as last applied.
    pub monitor: Option<String>,
    pub visible: bool,
    pub size: Size,
    pub position: Option<Point>,
    pub min_size: Size,
    /// The interface scale the window is drawn at.
    pub app: AppScale,
    /// Where the window was moved to keep it on screen at a larger scale; arriving there is not
    /// the user moving it.
    held: Option<Point>,
    expanded_from: Option<(Point, Size)>,
    pin: Arc<WidthPin>,
    last_press: Option<Instant>,
    pub feed: FeedState,
    body: Body,
    /// Passthrough as last applied to the window.
    click_through: bool,
    /// Whether rings and charts ease; off snaps them like reduced motion does.
    smooth: bool,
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
            monitor: config.monitor.clone(),
            visible,
            size,
            position: config
                .geometry
                .x
                .zip(config.geometry.y)
                .map(|(x, y)| Point::new(x as f32, y as f32)),
            min_size,
            app: AppScale::default(),
            held: None,
            expanded_from: None,
            pin: Arc::default(),
            last_press: None,
            feed: FeedState::default(),
            body: Body::new(&config.kind, &config.settings),
            click_through: config.click_through,
            smooth: config.smooth_animations,
            refreshed: None,
        }
    }

    /// Follows the stored smooth animations setting.
    pub fn set_smooth(&mut self, smooth: bool) {
        self.smooth = smooth;
    }

    /// The app's clock with this widget's setting applied: motion is on only while the widget
    /// is smooth and the app is not on reduced motion.
    pub fn clock(&self, base: &MotionClock) -> MotionClock {
        MotionClock::new(base.now(), base.reduced() || !self.smooth)
    }

    pub fn kind(&self) -> Option<WidgetKind> {
        self.kind
    }

    /// Docked windows are placed by the dock: no dragging, resizing or fitting to width.
    pub fn docked(&self) -> bool {
        self.layer == WidgetMode::Dock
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

    #[cfg(test)]
    pub fn body(&self) -> &Body {
        &self.body
    }

    /// Whether the body draws the Network screen's live feed.
    pub fn reads_network(&self) -> bool {
        self.body.reads_network()
    }

    /// Whether the body draws the on-demand memory breakdown.
    pub fn reads_memory(&self) -> bool {
        self.body.reads_memory()
    }

    /// Takes a memory reading; bodies that do not draw it ignore it.
    pub fn apply_memory(&mut self, reading: &Result<MemoryReading, String>, base: &MotionClock) {
        let clock = self.clock(base);
        self.body.apply_memory(reading, &clock);
    }

    /// Takes the Network screen's live feed; bodies that do not draw it ignore it.
    pub fn apply_network(&mut self, live: &LiveSnapshot, home: Option<HomeLocation>) {
        self.body.apply_network(live, home);
    }

    /// Re-derives the body from the window's feed.
    pub fn refresh(&mut self, unit: NetworkRateUnit, clock: &MotionClock) {
        self.body.apply(&self.feed, unit, &self.clock(clock));
    }

    /// The kind's minimum, when it differs from the current one. Persisting it also lowers a
    /// larger minimum stored by a build whose strips grew with their tile count, which would
    /// otherwise keep clamping the saved geometry up to it.
    pub fn wanted_min_size(&self) -> Option<Size> {
        let wanted = self.kind?.min_size();
        (wanted != self.min_size).then_some(wanted)
    }

    /// The narrowest width the shown tiles fit at the current height without scrolling, never
    /// below the minimum.
    pub fn collapsed_width(&self) -> f32 {
        let tiles = self.body.tile_count().unwrap_or(0);
        self.kind
            .map_or(0.0, |kind| kind.fit_width(tiles, self.size.height))
            .max(self.min_size.width)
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

    /// Records a move to `position` (points); `false` when there is nothing to save: the parking
    /// position of a minimised window, or where [`Self::keep_on_screen`] put it.
    pub fn moved(&mut self, position: Point) -> bool {
        if position.x <= PARKED_COORDINATE || position.y <= PARKED_COORDINATE {
            return false;
        }
        self.position = Some(position);
        let near = |held: Point| {
            (held.x - position.x).abs() <= PIN_TOLERANCE
                && (held.y - position.y).abs() <= PIN_TOLERANCE
        };
        if self.held.is_some_and(near) {
            return false;
        }
        self.held = None;
        true
    }

    /// Records a resize; `false` for the zero size a minimised window reports, and for the
    /// rounding of a size through both scales, which would otherwise creep into the saved one.
    pub fn resized(&mut self, size: Size) -> bool {
        if size.width <= 0.0
            || size.height <= 0.0
            || ((size.width - self.size.width).abs() < PIN_TOLERANCE
                && (size.height - self.size.height).abs() < PIN_TOLERANCE)
        {
            return false;
        }
        self.size = size;
        true
    }

    /// Lays the window out for the interface scale `app`: the same content, so a larger or
    /// smaller window. A fit-width strip keeps its width on screen. A docked window is sized by
    /// docking it again.
    pub fn rescale(&mut self, app: AppScale) -> Task<Message> {
        self.app = app;
        let min_size = window::set_min_size(self.window, Some(self.min_size));
        if self.docked() {
            return min_size;
        }
        if let Some(width) = self.pin.fitted() {
            self.size.width = width / app.factor();
        }
        min_size.chain(window::resize(self.window, self.size))
    }

    /// Asks for the work area the window is on, which [`Self::keep_within`] needs.
    pub fn keep_on_screen(&self, desktop: &Arc<dyn DesktopLayer>) -> Task<Message> {
        let id = self.widget.clone();
        pin_lookup(self.window, self.app, Arc::clone(desktop)).then(move |lookup| match lookup {
            Some(PinLookup::Found { area, .. }) => Task::done(Message::Area(id.clone(), area)),
            _ => Task::none(),
        })
    }

    /// Where the window belongs on `area` given the `saved` position: there, or pulled back far
    /// enough that the interface scale does not push it off screen. `None` when it is already.
    pub fn keep_within(&mut self, saved: Option<Point>, area: &WorkArea) -> Option<Point> {
        let current = self.position?;
        if self.docked() || !area.origin_known {
            return None;
        }
        let saved = saved.unwrap_or(current);
        let target = keep_inside(
            saved,
            AppScale::smallest(self.size),
            self.app.to_points(self.size),
            area.rect,
        );
        self.held = (target != saved).then_some(target);
        (target != current).then_some(target)
    }

    /// Starts a window drag on a press. The second press of a double-click starts none, so the
    /// drag cannot fight the resize the double-click triggers.
    pub fn drag(&mut self, now: Instant) -> Task<Message> {
        if self.docked() {
            return Task::none();
        }
        let repeated = self
            .last_press
            .is_some_and(|last| now.saturating_duration_since(last) <= DOUBLE_CLICK);
        self.last_press = Some(now);
        if repeated {
            Task::none()
        } else {
            window::drag(self.window)
        }
    }

    /// Double-click on a full strip: back to the size it had before expanding, or out to the
    /// display width.
    pub fn toggle_expand(&mut self) -> Task<Message> {
        if self.docked() || !self.kind.is_some_and(WidgetKind::expands_to_display_width) {
            return Task::none();
        }
        if let Some((position, size)) = self.expanded_from.take() {
            self.pin.set_fitted(None);
            return chain(vec![
                window::move_to(self.window, position),
                window::resize(self.window, size),
            ]);
        }
        let widget = self.widget.clone();
        let id = self.window;
        let app = self.app;
        window::position(id).then(move |position| {
            let widget = widget.clone();
            work_area(id, app).map(move |area| Message::Expand {
                id: widget.clone(),
                position,
                area,
            })
        })
    }

    /// Expands to the display width the work-area lookup found, keeping the height. Does
    /// nothing when the window's position could not be read, as the result would land wherever
    /// the compositor puts it. A window already that wide (expanded in an earlier session, so
    /// there is nothing to return to) collapses to the narrowest width its tiles fit at this
    /// height instead.
    pub fn expand(&mut self, position: Option<Point>, area: Option<WorkArea>) -> Task<Message> {
        let (Some(position), Some(area)) = (position, area) else {
            return Task::none();
        };
        let size = self.app.to_points(self.size);
        if size.width + 1.0 >= area.rect.width {
            self.pin.set_fitted(None);
            return window::resize(
                self.window,
                Size::new(self.collapsed_width(), self.size.height),
            );
        }
        self.expanded_from = Some((position, self.size));
        let min_width = self.min_size.width * self.app.factor();
        let target = area.expanded(position, size.height, min_width);
        self.pin.set_fitted(Some(target.width));
        chain(vec![
            window::move_to(self.window, target.position()),
            window::resize(self.window, self.app.to_content(target.size())),
        ])
    }

    /// Once the window settles after a move or resize, pulls a fit-width strip back across
    /// the display it sits on: at the left edge, as wide as the display, its top inside it.
    /// A strip moved to another display takes that display's width. Docked windows, kinds
    /// that cannot fit the width and sessions without window positions (Wayland) are left
    /// alone.
    pub fn keep_fit_width(&self, desktop: &Arc<dyn DesktopLayer>) -> Task<Message> {
        if self.docked()
            || !self.kind.is_some_and(WidgetKind::expands_to_display_width)
            || !can_fit_width()
        {
            return Task::none();
        }
        PinJob {
            window: self.window,
            pin: Arc::clone(&self.pin),
            turn: self.pin.next_turn(),
            min_width: self.min_size.width,
            app: self.app,
            desktop: Arc::clone(desktop),
        }
        .after_settling()
    }

    /// Drops the pending [`Self::keep_fit_width`], so it cannot move a window that has since
    /// been docked.
    pub fn cancel_fit_width(&self) {
        self.pin.next_turn();
    }

    pub fn view<'a>(&'a self, palette: &Palette, clock: &MotionClock) -> Element<'a, Message> {
        let p = *palette;
        let id = self.widget.clone();
        let clock = self.clock(clock);
        let body = container(self.body.view(&p, &clock, Some(FramePace::for_widgets())))
            .padding(frame_padding())
            .width(Length::Fill)
            .height(Length::Fill)
            .clip(true);
        let mut handle = mouse_area(body).on_press(Message::Drag(id.clone()));
        if !self.docked() && self.kind.is_some_and(WidgetKind::expands_to_display_width) {
            handle = handle.on_double_click(Message::ToggleExpand(id.clone()));
        }
        // The resize edges sit above this layer and take presses over it.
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
        if let Some(problem) = self.body.problem(&self.feed) {
            base = base.push(status_badge(problem, p.warning, &p));
        } else if self.refreshed.is_some() {
            base = base.push(status_badge(REFRESHED, p.success, &p));
        }
        if self.docked() {
            return base.into();
        }
        let edges =
            ResizeEdges::new(move |direction: Direction| Message::Resize(id.clone(), direction))
                .grip(GRIP)
                .view();
        stack![base, edges].into()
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
mod tests;
