//! "Dock" widget mode for Windows: the widget becomes an application desktop
//! toolbar (AppBar) on the top edge of the chosen display, so the work area
//! (and every maximised window) starts below it.
//!
//! - `dock` registers the window with `ABM_NEW` (its callback message comes
//!   from `RegisterWindowMessageW`), proposes the display's top strip with
//!   `ABM_QUERYPOS`, keeps the height the shell may have trimmed, commits it
//!   with `ABM_SETPOS` and moves the window to the rectangle the shell returns.
//!   The height is the widget's logical height at the display's effective DPI.
//! - A window subclass follows the shell:
//!   - `ABN_POSCHANGED` (the taskbar or another bar changed), `WM_DISPLAYCHANGE`
//!     and `WM_DPICHANGED` place the bar again;
//!   - `ABN_FULLSCREENAPP` drops the bar to the bottom while a full-screen app
//!     runs and brings it back on top afterwards;
//!   - `WM_WINDOWPOSCHANGING` pins position and size to the placed rectangle,
//!     so neither a drag nor the toolkit moves it;
//!   - `WM_ACTIVATE` and `WM_WINDOWPOSCHANGED` are forwarded as `ABM_ACTIVATE`
//!     and `ABM_WINDOWPOSCHANGED`, as the AppBar contract asks;
//!   - hiding the window gives the strip back and showing it reserves it again;
//!   - `TaskbarCreated` (Explorer restarted and forgot every bar) registers
//!     the bar again;
//!   - `WM_NCDESTROY` removes the bar with its window.
//! - `undock`, app exit and the panic hook ([`release_dock_reservations`]) send
//!   `ABM_REMOVE`.
//!
//! Crashes: Microsoft documents that an app must send `ABM_REMOVE` before its
//! bar's window is destroyed. Older reports describe the strip staying
//! reserved after a crash until Explorer restarts, while a Windows 11
//! measurement shows the shell freeing it within seconds once the process is
//! gone. The panic hook therefore removes the bars itself; only a hard kill
//! relies on the shell.
//!
//! Per-window state lives in one process-wide map keyed by window handle, so
//! the exit and panic paths can find every bar. Entries leave the map on
//! `undock` and `WM_NCDESTROY`, so a reused handle value never sees stale
//! state. The map lock is never held across a Win32 call: placing a bar sends
//! messages that re-enter the subclass on the same thread.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{LazyLock, Mutex, MutexGuard, OnceLock, PoisonError, TryLockError};

use raw_window_handle::RawWindowHandle;
use windows::core::{w, BOOL};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Shell::{
    DefSubclassProc, RemoveWindowSubclass, SHAppBarMessage, SetWindowSubclass, ABE_TOP,
    ABM_ACTIVATE, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, ABM_WINDOWPOSCHANGED,
    ABN_FULLSCREENAPP, ABN_POSCHANGED, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, IsWindowVisible, RegisterWindowMessageW, SetWindowPos, HWND_BOTTOM, HWND_TOPMOST,
    MONITORINFOF_PRIMARY, SET_WINDOW_POS_FLAGS, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, WINDOWPOS, WM_ACTIVATE, WM_DISPLAYCHANGE,
    WM_DPICHANGED, WM_MOVING, WM_NCDESTROY, WM_WINDOWPOSCHANGED, WM_WINDOWPOSCHANGING,
};

use super::desktop::{DisplayInfo, DisplayRect, DockRequest};

/// Subclass id; distinct from the desktop layer's so both procedures can be told apart.
const SUBCLASS_ID: usize = 0x0616;
/// The DPI Windows treats as 100% scale.
const BASE_DPI: f64 = 96.0;
/// Positions at or beyond this are where Windows parks minimised windows; never pinned.
const PARKED_COORDINATE: i32 = -30_000;

const REGISTER_FAILED: &str = "Windows did not let the widget reserve the top of the display";
const NO_DISPLAY: &str = "no display was found to dock the widget to";

/// One docked window.
#[derive(Debug, Clone)]
struct DockState {
    request: DockRequest,
    /// Registered with the shell; only while the window is shown.
    registered: bool,
    /// The last rectangle `ABM_QUERYPOS` approved; placing again stops when it is unchanged,
    /// which also ends the notification echo of our own `ABM_SETPOS`.
    queried: Option<RECT>,
    /// Where the bar was placed; the pin target.
    placed: Option<RECT>,
    /// A placement is running; notifications arriving inside it are ignored.
    placing: bool,
}

static DOCKED: LazyLock<Mutex<HashMap<isize, DockState>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn docked() -> MutexGuard<'static, HashMap<isize, DockState>> {
    DOCKED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs `f` on the window's state under a short lock; `None` when it is not docked.
fn with_state<R>(hwnd: HWND, f: impl FnOnce(&mut DockState) -> R) -> Option<R> {
    docked().get_mut(&key(hwnd)).map(f)
}

fn key(hwnd: HWND) -> isize {
    hwnd.0 as isize
}

/// The message the shell sends AppBar notifications with.
fn callback_message() -> u32 {
    static MESSAGE: OnceLock<u32> = OnceLock::new();
    // SAFETY: registers a constant, NUL-terminated message name.
    *MESSAGE.get_or_init(|| unsafe { RegisterWindowMessageW(w!("ArcaneUplink.WidgetDock")) })
}

/// Broadcast by Explorer when the taskbar is created again after a restart.
fn taskbar_created() -> u32 {
    static MESSAGE: OnceLock<u32> = OnceLock::new();
    // SAFETY: registers a constant, NUL-terminated message name.
    *MESSAGE.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) })
}

/// Pure placement rules, kept free of Win32 calls so they can be unit-tested.
pub(crate) struct AppBarRules;

impl AppBarRules {
    /// The rectangle proposed to `ABM_QUERYPOS` for a strip at the top of a display.
    pub(crate) fn proposed(strip: DisplayRect) -> RECT {
        RECT {
            left: strip.x,
            top: strip.y,
            right: strip.x.saturating_add_unsigned(strip.width),
            bottom: strip.y.saturating_add_unsigned(strip.height),
        }
    }

    /// `ABM_QUERYPOS` subtracts space other bars use without keeping the size, so a top
    /// bar keeps the top the shell approved and gets its own height back.
    pub(crate) fn after_query(approved: RECT, height: u32) -> RECT {
        RECT {
            bottom: approved.top.saturating_add_unsigned(height),
            ..approved
        }
    }

    /// Adjusts a pending `WM_WINDOWPOSCHANGING` so the bar stays at `placed`. Only the parts
    /// the change actually touches (no `SWP_NOMOVE` / `SWP_NOSIZE`) are rewritten; parking
    /// a window off-screen passes untouched. Returns `(x, y, cx, cy)`.
    pub(crate) fn pinned(
        flags: u32,
        pos: (i32, i32, i32, i32),
        placed: RECT,
    ) -> (i32, i32, i32, i32) {
        let (mut x, mut y, mut cx, mut cy) = pos;
        if x <= PARKED_COORDINATE || y <= PARKED_COORDINATE {
            return pos;
        }
        if flags & SWP_NOMOVE.0 == 0 {
            x = placed.left;
            y = placed.top;
        }
        if flags & SWP_NOSIZE.0 == 0 {
            cx = placed.right - placed.left;
            cy = placed.bottom - placed.top;
        }
        (x, y, cx, cy)
    }
}

/// One connected display with the handle its DPI is read through.
struct Monitor {
    info: DisplayInfo,
    handle: HMONITOR,
}

/// Every connected display, in the order Windows lists them.
fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn collect(
        monitor: HMONITOR,
        _hdc: HDC,
        _clip: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        // SAFETY: `data` is the `&mut Vec<Monitor>` passed below, alive for the whole call.
        let list = unsafe { &mut *(data.0 as *mut Vec<Monitor>) };
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: `info` is a sized MONITORINFOEXW, which GetMonitorInfoW accepts through
        // its leading MONITORINFO.
        let ok = unsafe { GetMonitorInfoW(monitor, (&raw mut info).cast::<MONITORINFO>()) };
        if ok.as_bool() {
            let rect = info.monitorInfo.rcMonitor;
            let name_len = info
                .szDevice
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(info.szDevice.len());
            list.push(Monitor {
                info: DisplayInfo {
                    id: String::from_utf16_lossy(&info.szDevice[..name_len]),
                    primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
                    bounds: DisplayRect {
                        x: rect.left,
                        y: rect.top,
                        width: rect.right.saturating_sub(rect.left).max(0) as u32,
                        height: rect.bottom.saturating_sub(rect.top).max(0) as u32,
                    },
                },
                handle: monitor,
            });
        }
        BOOL(1)
    }

    let mut list: Vec<Monitor> = Vec::new();
    // SAFETY: the callback only runs during this call and writes to `list` through the
    // pointer passed as its data.
    let _ =
        unsafe { EnumDisplayMonitors(None, None, Some(collect), LPARAM((&raw mut list) as isize)) };
    list
}

/// Every connected display.
pub fn displays() -> Vec<DisplayInfo> {
    monitors().into_iter().map(|m| m.info).collect()
}

/// The display's effective DPI, 96 when it cannot be read.
fn monitor_dpi(monitor: HMONITOR) -> u32 {
    let (mut x, mut y) = (0u32, 0u32);
    // SAFETY: plain query on a monitor handle from EnumDisplayMonitors.
    match unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y) } {
        Ok(()) if y > 0 => y,
        _ => BASE_DPI as u32,
    }
}

fn appbar_data(hwnd: HWND) -> APPBARDATA {
    APPBARDATA {
        cbSize: std::mem::size_of::<APPBARDATA>() as u32,
        hWnd: hwnd,
        uCallbackMessage: callback_message(),
        uEdge: ABE_TOP,
        ..APPBARDATA::default()
    }
}

/// `ABM_REMOVE` for one window. Callable from any thread.
fn remove_bar(hwnd: HWND) {
    let mut data = appbar_data(hwnd);
    // SAFETY: `data` is a filled APPBARDATA; removing an unregistered bar is a no-op.
    unsafe { SHAppBarMessage(ABM_REMOVE, &mut data) };
}

fn hwnd_of(handle: RawWindowHandle) -> Result<HWND, String> {
    match handle {
        RawWindowHandle::Win32(win32) => Ok(HWND(win32.hwnd.get() as *mut c_void)),
        other => Err(format!("not a Win32 window handle: {other:?}")),
    }
}

/// Docks the window, or applies a new request to a docked one. Must run on the window's
/// thread.
pub fn dock(handle: RawWindowHandle, request: &DockRequest) -> Result<(), String> {
    let hwnd = hwnd_of(handle)?;
    release_hold(hwnd);
    let fresh = {
        let mut map = docked();
        match map.get_mut(&key(hwnd)) {
            Some(state) => {
                state.request = request.clone();
                state.queried = None;
                false
            }
            None => {
                map.insert(
                    key(hwnd),
                    DockState {
                        request: request.clone(),
                        registered: false,
                        queried: None,
                        placed: None,
                        placing: false,
                    },
                );
                true
            }
        }
    };
    if fresh {
        // SAFETY: called on the owning thread; the procedure is a `'static` fn and removes
        // itself on `WM_NCDESTROY`.
        let subclassed = unsafe { SetWindowSubclass(hwnd, Some(dock_proc), SUBCLASS_ID, 0) };
        if !subclassed.as_bool() {
            docked().remove(&key(hwnd));
            return Err(REGISTER_FAILED.to_string());
        }
    }
    // SAFETY: plain query on a window owned by this thread.
    if unsafe { IsWindowVisible(hwnd) }.as_bool() {
        if let Err(err) = reserve(hwnd) {
            let _ = undock(handle);
            return Err(err);
        }
    }
    Ok(())
}

/// Gives the strip back and stops pinning the window. A no-op when not docked.
pub fn undock(handle: RawWindowHandle) -> Result<(), String> {
    let hwnd = hwnd_of(handle)?;
    let state = docked().remove(&key(hwnd));
    // SAFETY: removes our own subclass on the owning thread; harmless when absent.
    let _ = unsafe { RemoveWindowSubclass(hwnd, Some(dock_proc), SUBCLASS_ID) };
    if state.is_some_and(|s| s.registered) {
        remove_bar(hwnd);
    }
    Ok(())
}

/// Sends `ABM_REMOVE` for every docked window and forgets them, so nothing registers again.
/// Callable from any thread, including the panic hook; skips the work when the map is held
/// by the panicking thread itself.
pub fn release_dock_reservations() {
    let mut map = match DOCKED.try_lock() {
        Ok(map) => map,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(TryLockError::WouldBlock) => return,
    };
    let registered: Vec<isize> = map
        .drain()
        .filter(|(_, state)| state.registered)
        .map(|(hwnd, _)| hwnd)
        .collect();
    drop(map);
    for hwnd in registered {
        remove_bar(HWND(hwnd as *mut c_void));
    }
}

/// Registers the bar with the shell when it is not yet, then places it.
fn reserve(hwnd: HWND) -> Result<(), String> {
    let Some(registered) = with_state(hwnd, |s| s.registered) else {
        return Ok(());
    };
    if !registered {
        let mut data = appbar_data(hwnd);
        // SAFETY: `data` is a filled APPBARDATA for a window owned by this thread.
        if unsafe { SHAppBarMessage(ABM_NEW, &mut data) } == 0 {
            return Err(REGISTER_FAILED.to_string());
        }
        with_state(hwnd, |s| {
            s.registered = true;
            s.queried = None;
        });
    }
    place(hwnd)
}

/// Asks the shell for the strip and moves the window into it.
fn place(hwnd: HWND) -> Result<(), String> {
    let Some(request) = with_state(hwnd, |s| {
        (s.registered && !s.placing).then(|| {
            s.placing = true;
            s.request.clone()
        })
    })
    .flatten() else {
        return Ok(());
    };
    let result = place_once(hwnd, &request);
    with_state(hwnd, |s| s.placing = false);
    result
}

fn place_once(hwnd: HWND, request: &DockRequest) -> Result<(), String> {
    let monitors = monitors();
    let infos: Vec<DisplayInfo> = monitors.iter().map(|m| m.info.clone()).collect();
    let display = DisplayInfo::pick(&infos, request.monitor.as_deref()).ok_or(NO_DISPLAY)?;
    let monitor = monitors
        .iter()
        .find(|m| m.info.id == display.id)
        .map(|m| m.handle)
        .ok_or(NO_DISPLAY)?;
    let scale = f64::from(monitor_dpi(monitor)) / BASE_DPI;
    let strip = display.top_strip(request.physical_height(scale));

    let mut data = appbar_data(hwnd);
    data.rc = AppBarRules::proposed(strip);
    // SAFETY: `data` is a filled APPBARDATA for a registered bar.
    unsafe { SHAppBarMessage(ABM_QUERYPOS, &mut data) };
    data.rc = AppBarRules::after_query(data.rc, strip.height);
    let approved = data.rc;
    if with_state(hwnd, |s| s.queried == Some(approved)).unwrap_or(true) {
        return Ok(());
    }
    // SAFETY: as above; the shell may adjust `rc` once more.
    unsafe { SHAppBarMessage(ABM_SETPOS, &mut data) };
    let placed = data.rc;
    with_state(hwnd, |s| {
        s.queried = Some(approved);
        s.placed = Some(placed);
    });
    // SAFETY: moves a window owned by this thread; the pin lets exactly this rectangle pass.
    unsafe {
        SetWindowPos(
            hwnd,
            None,
            placed.left,
            placed.top,
            placed.right - placed.left,
            placed.bottom - placed.top,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )
    }
    .map_err(|err| format!("could not move the widget to the top of the display: {err}"))
}

/// Places the bar again from scratch (the display, its scale or the shell changed).
fn replace(hwnd: HWND) {
    with_state(hwnd, |s| s.queried = None);
    let _ = place(hwnd);
}

fn set_z_order(hwnd: HWND, after: HWND) {
    // SAFETY: z-order change only, on a window owned by this thread.
    let _ = unsafe {
        SetWindowPos(
            hwnd,
            Some(after),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    };
}

fn notify_shell(hwnd: HWND, message: u32) {
    if with_state(hwnd, |s| s.registered).unwrap_or(false) {
        let mut data = appbar_data(hwnd);
        // SAFETY: `data` is a filled APPBARDATA for a registered bar.
        unsafe { SHAppBarMessage(message, &mut data) };
    }
}

/// Subclass procedure installed while a widget is docked.
unsafe extern "system" fn dock_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _ref_data: usize,
) -> LRESULT {
    if msg == callback_message() {
        match wparam.0 as u32 {
            ABN_POSCHANGED => {
                let _ = place(hwnd);
            }
            ABN_FULLSCREENAPP => {
                set_z_order(
                    hwnd,
                    if lparam.0 != 0 {
                        HWND_BOTTOM
                    } else {
                        HWND_TOPMOST
                    },
                );
            }
            _ => {}
        }
        return LRESULT(0);
    }
    if msg == taskbar_created()
        && with_state(hwnd, |s| std::mem::replace(&mut s.registered, false)).unwrap_or(false)
    {
        let _ = reserve(hwnd);
    }
    match msg {
        WM_WINDOWPOSCHANGING => {
            // SAFETY: for this message lParam points to a writable WINDOWPOS.
            if let Some(pos) = unsafe { (lparam.0 as *mut WINDOWPOS).as_mut() } {
                if let Some(placed) = with_state(hwnd, |s| s.placed).flatten() {
                    let (x, y, cx, cy) =
                        AppBarRules::pinned(pos.flags.0, (pos.x, pos.y, pos.cx, pos.cy), placed);
                    (pos.x, pos.y, pos.cx, pos.cy) = (x, y, cx, cy);
                }
            }
        }
        WM_WINDOWPOSCHANGED => {
            // SAFETY: for this message lParam points to a WINDOWPOS.
            let flags = unsafe { (lparam.0 as *const WINDOWPOS).as_ref() }
                .map_or(SET_WINDOW_POS_FLAGS(0), |pos| pos.flags);
            // SAFETY: forwards to the next procedure in the subclass chain first, so the
            // toolkit sees the change before the bar reacts to it.
            let result = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
            if flags.contains(SWP_HIDEWINDOW) {
                let was = with_state(hwnd, |s| {
                    s.queried = None;
                    s.placed = None;
                    std::mem::replace(&mut s.registered, false)
                });
                if was == Some(true) {
                    remove_bar(hwnd);
                }
            } else if flags.contains(SWP_SHOWWINDOW) {
                let _ = reserve(hwnd);
            } else {
                notify_shell(hwnd, ABM_WINDOWPOSCHANGED);
            }
            return result;
        }
        WM_ACTIVATE => notify_shell(hwnd, ABM_ACTIVATE),
        WM_DISPLAYCHANGE => replace(hwnd),
        WM_DPICHANGED => {
            // SAFETY: the toolkit applies the new scale first; the bar is then sized for it.
            let result = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
            replace(hwnd);
            return result;
        }
        WM_NCDESTROY => {
            let state = docked().remove(&key(hwnd));
            if state.is_some_and(|s| s.registered) {
                remove_bar(hwnd);
            }
            // SAFETY: the window is going away; drop our subclass with it.
            let _ = unsafe { RemoveWindowSubclass(hwnd, Some(dock_proc), id) };
        }
        _ => {}
    }
    // SAFETY: forwards to the next procedure in the subclass chain.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

/// Subclass id for the fit-width hold; distinct from the dock's.
const HOLD_SUBCLASS_ID: usize = 0x0617;

/// Work areas fit-width strips are held to while dragged, keyed by window handle.
static HELD: LazyLock<Mutex<HashMap<isize, RECT>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn held() -> MutexGuard<'static, HashMap<isize, RECT>> {
    HELD.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Pure rules for dragging a fit-width strip, kept free of Win32 calls so they can be
/// unit-tested.
pub(crate) struct FitWidthRules;

impl FitWidthRules {
    /// The rectangle a `WM_MOVING` proposal becomes while the strip is held to `area`: left
    /// edge and width stay those of the area, the top follows the drag inside it. A pointer
    /// outside the area (another display) or a parked window passes untouched, as does an
    /// empty area.
    pub(crate) fn moving(area: RECT, proposed: RECT, pointer: Option<(i32, i32)>) -> RECT {
        if area.right <= area.left
            || area.bottom <= area.top
            || proposed.left <= PARKED_COORDINATE
            || proposed.top <= PARKED_COORDINATE
        {
            return proposed;
        }
        if pointer.is_some_and(|(x, y)| {
            x < area.left || x >= area.right || y < area.top || y >= area.bottom
        }) {
            return proposed;
        }
        let height = proposed.bottom - proposed.top;
        let top = proposed
            .top
            .min(area.bottom.saturating_sub(height))
            .max(area.top);
        RECT {
            left: area.left,
            top,
            right: area.right,
            bottom: top.saturating_add(height),
        }
    }
}

/// Holds the strip to the horizontal extent of `area` (physical pixels) while it is dragged,
/// so it moves only vertically; replaces an earlier hold. A docked window is left to the dock.
/// Must run on the window's thread.
pub fn hold_width(handle: RawWindowHandle, area: DisplayRect) -> Result<(), String> {
    let hwnd = hwnd_of(handle)?;
    if docked().contains_key(&key(hwnd)) {
        return Ok(());
    }
    let rect = RECT {
        left: area.x,
        top: area.y,
        right: area.x.saturating_add_unsigned(area.width),
        bottom: area.y.saturating_add_unsigned(area.height),
    };
    let fresh = held().insert(key(hwnd), rect).is_none();
    if fresh {
        // SAFETY: called on the owning thread; the procedure is a `'static` fn and removes
        // itself on `WM_NCDESTROY`.
        let subclassed = unsafe { SetWindowSubclass(hwnd, Some(hold_proc), HOLD_SUBCLASS_ID, 0) };
        if !subclassed.as_bool() {
            held().remove(&key(hwnd));
            return Err("could not hold the widget across the display".to_string());
        }
    }
    Ok(())
}

/// Stops holding the strip. A no-op when it is not held.
pub fn release_width(handle: RawWindowHandle) -> Result<(), String> {
    release_hold(hwnd_of(handle)?);
    Ok(())
}

fn release_hold(hwnd: HWND) {
    if held().remove(&key(hwnd)).is_some() {
        // SAFETY: removes our own subclass on the owning thread.
        let _ = unsafe { RemoveWindowSubclass(hwnd, Some(hold_proc), HOLD_SUBCLASS_ID) };
    }
}

unsafe extern "system" fn hold_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _ref_data: usize,
) -> LRESULT {
    match msg {
        WM_MOVING => {
            // SAFETY: for this message lParam points to a writable RECT.
            if let Some(rect) = unsafe { (lparam.0 as *mut RECT).as_mut() } {
                let area = held().get(&key(hwnd)).copied();
                if let Some(area) = area {
                    let mut cursor = POINT::default();
                    // SAFETY: fills a local POINT.
                    let pointer = unsafe { GetCursorPos(&mut cursor) }
                        .is_ok()
                        .then_some((cursor.x, cursor.y));
                    *rect = FitWidthRules::moving(area, *rect, pointer);
                }
            }
        }
        WM_NCDESTROY => {
            held().remove(&key(hwnd));
            // SAFETY: the window is going away; drop our subclass with it.
            let _ = unsafe { RemoveWindowSubclass(hwnd, Some(hold_proc), HOLD_SUBCLASS_ID) };
        }
        _ => {}
    }
    // SAFETY: forwards to the next procedure in the subclass chain.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::desktop::tests::two_displays;

    #[test]
    fn the_appbar_rect_comes_from_the_chosen_display_in_a_monitor_list() {
        let displays = two_displays();
        let request = DockRequest {
            monitor: Some(r"\\.\DISPLAY2".to_string()),
            height: 48.0,
            scale: 1.0,
        };
        let display = DisplayInfo::pick(&displays, request.monitor.as_deref()).unwrap();
        let strip = display.top_strip(request.physical_height(1.5));
        let proposed = AppBarRules::proposed(strip);
        assert_eq!(
            (proposed.left, proposed.top, proposed.right, proposed.bottom),
            (-1920, 200, 0, 272)
        );
    }

    #[test]
    fn a_missing_display_docks_on_the_primary_one() {
        let displays = two_displays();
        let display = DisplayInfo::pick(&displays, Some(r"\\.\DISPLAY7")).unwrap();
        let proposed = AppBarRules::proposed(display.top_strip(48));
        assert_eq!(
            (proposed.left, proposed.top, proposed.right, proposed.bottom),
            (0, 0, 2560, 48)
        );
    }

    #[test]
    fn the_height_is_restored_below_a_bar_the_shell_kept_above() {
        // The shell pushed the top down past a 40 px taskbar and kept the old bottom.
        let approved = RECT {
            left: 0,
            top: 40,
            right: 2560,
            bottom: 48,
        };
        let rect = AppBarRules::after_query(approved, 48);
        assert_eq!(
            (rect.left, rect.top, rect.right, rect.bottom),
            (0, 40, 2560, 88)
        );
    }

    #[test]
    fn moves_and_resizes_are_pinned_to_the_placed_rect() {
        let placed = RECT {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 48,
        };
        assert_eq!(
            AppBarRules::pinned(0, (300, 400, 940, 48), placed),
            (0, 0, 2560, 48)
        );
        assert_eq!(
            AppBarRules::pinned(SWP_NOSIZE.0, (300, 400, 940, 60), placed),
            (0, 0, 940, 60)
        );
        assert_eq!(
            AppBarRules::pinned(SWP_NOMOVE.0, (300, 400, 940, 60), placed),
            (300, 400, 2560, 48)
        );
    }

    #[test]
    fn a_parked_window_is_not_pinned() {
        let placed = RECT {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 48,
        };
        let parked = (-32000, -32000, 160, 28);
        assert_eq!(AppBarRules::pinned(0, parked, placed), parked);
    }

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn proposed_rect_keeps_left_and_width_and_clamps_top() {
        let area = rect(0, 0, 1920, 1040);
        let sideways = rect(300, 700, 2220, 1000);
        assert_eq!(
            FitWidthRules::moving(area, sideways, Some((500, 900))),
            rect(0, 700, 1920, 1000)
        );
        let low = rect(300, 1000, 2220, 1300);
        assert_eq!(
            FitWidthRules::moving(area, low, Some((500, 1030))),
            rect(0, 740, 1920, 1040)
        );
        let high = rect(-20, -50, 1900, 250);
        assert_eq!(
            FitWidthRules::moving(area, high, Some((500, 10))),
            rect(0, 0, 1920, 300)
        );
    }

    #[test]
    fn a_pointer_beyond_the_area_moves_the_strip_freely() {
        let area = rect(0, 0, 1920, 1040);
        let proposed = rect(1800, 10, 3720, 60);
        assert_eq!(
            FitWidthRules::moving(area, proposed, Some((2500, 30))),
            proposed
        );
    }

    #[test]
    fn parked_windows_and_unknown_areas_pass_through() {
        let area = rect(0, 0, 1920, 1040);
        let parked = rect(-32000, -32000, -31000, -31950);
        assert_eq!(FitWidthRules::moving(area, parked, None), parked);
        let proposed = rect(300, 10, 2220, 60);
        assert_eq!(
            FitWidthRules::moving(rect(0, 0, 0, 0), proposed, None),
            proposed
        );
    }

    #[test]
    fn releasing_a_window_that_was_never_held_is_a_no_op() {
        use raw_window_handle::Win32WindowHandle;
        use std::num::NonZeroIsize;

        let handle = RawWindowHandle::Win32(Win32WindowHandle::new(NonZeroIsize::new(2).unwrap()));
        assert!(release_width(handle).is_ok());
    }

    #[test]
    fn undocking_a_window_that_was_never_docked_is_a_no_op() {
        use raw_window_handle::Win32WindowHandle;
        use std::num::NonZeroIsize;

        let handle = RawWindowHandle::Win32(Win32WindowHandle::new(NonZeroIsize::new(1).unwrap()));
        assert!(undock(handle).is_ok());
        release_dock_reservations();
    }
}
