//! "Dock" widget mode for X11 (also XWayland when the app was moved onto it).
//!
//! - The window type becomes `_NET_WM_WINDOW_TYPE_DOCK` and
//!   `_NET_WM_STRUT_PARTIAL` (plus the older `_NET_WM_STRUT`) reserves the top
//!   strip of the chosen display, so the window manager keeps other windows
//!   out of it. The toolkit has no window-type setting, so the type is changed
//!   after creation and a shown window is unmapped and mapped again, because
//!   window managers read the type when a window is mapped.
//! - Displays come from RandR 1.5 monitors (`HDMI-1`, `DP-2`); without RandR
//!   the whole screen is one display.
//! - The height is the widget's logical height at the window's scale factor.
//! - Struts are measured from the edge of the whole X screen, not the monitor
//!   (EWMH). A top strut on a monitor that has another monitor above it also
//!   covers that monitor's columns above it; the spec has no way to avoid it.
//! - Nothing needs releasing on a crash: the X server destroys a client's
//!   windows, and their struts with them, when its connection closes.
//!
//! Every call opens its own short-lived connection; the toolkit's connection
//! is not reachable from here.

use raw_window_handle::RawWindowHandle;
use x11rb::connection::Connection;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xproto::{
    AtomEnum, ConfigureWindowAux, ConnectionExt as _, MapState, PropMode, Window,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use super::desktop::{DisplayInfo, DisplayRect, DockRequest};

/// Id of the single display reported when RandR monitors cannot be read.
const WHOLE_SCREEN: &str = "screen";

/// Pure strut rules, kept free of X calls so they can be unit-tested.
pub(crate) struct StrutRules;

impl StrutRules {
    /// `_NET_WM_STRUT_PARTIAL` for a strip at the top of a display: left, right, top,
    /// bottom, then start/end pairs for each edge. Only the top edge is used, limited to
    /// the strip's columns.
    pub(crate) fn top(strip: DisplayRect) -> [u32; 12] {
        let left = strip.x.max(0) as u32;
        let top = (strip.y.max(0) as u32).saturating_add(strip.height);
        let end = left.saturating_add(strip.width).saturating_sub(1);
        [0, 0, top, 0, 0, 0, 0, 0, left, end, 0, 0]
    }
}

fn window_of(handle: RawWindowHandle) -> Result<Window, String> {
    match handle {
        RawWindowHandle::Xlib(xlib) => {
            u32::try_from(xlib.window).map_err(|_| "the X window id is out of range".to_string())
        }
        RawWindowHandle::Xcb(xcb) => Ok(xcb.window.get()),
        other => Err(format!("not an X11 window handle: {other:?}")),
    }
}

/// A short-lived connection to the X server the app runs on.
struct X11 {
    conn: RustConnection,
    root: Window,
    screen: DisplayRect,
}

impl X11 {
    fn connect() -> Result<Self, String> {
        let (conn, number) = x11rb::connect(None)
            .map_err(|err| format!("could not connect to the X server: {err}"))?;
        let screen = conn
            .setup()
            .roots
            .get(number)
            .ok_or("the X server reported no screen")?;
        let (root, screen) = (
            screen.root,
            DisplayRect {
                x: 0,
                y: 0,
                width: u32::from(screen.width_in_pixels),
                height: u32::from(screen.height_in_pixels),
            },
        );
        Ok(Self { conn, root, screen })
    }

    fn atom(&self, name: &str) -> Result<u32, String> {
        self.conn
            .intern_atom(false, name.as_bytes())
            .map_err(fail)?
            .reply()
            .map(|reply| reply.atom)
            .map_err(fail)
    }

    fn displays(&self) -> Vec<DisplayInfo> {
        let monitors = self
            .conn
            .randr_get_monitors(self.root, true)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .map(|reply| reply.monitors)
            .unwrap_or_default();
        let displays: Vec<DisplayInfo> = monitors
            .iter()
            .map(|monitor| DisplayInfo {
                id: self.atom_name(monitor.name),
                primary: monitor.primary,
                bounds: DisplayRect {
                    x: i32::from(monitor.x),
                    y: i32::from(monitor.y),
                    width: u32::from(monitor.width),
                    height: u32::from(monitor.height),
                },
            })
            .collect();
        if displays.is_empty() {
            return vec![DisplayInfo {
                id: WHOLE_SCREEN.to_string(),
                primary: true,
                bounds: self.screen,
            }];
        }
        displays
    }

    fn atom_name(&self, atom: u32) -> String {
        self.conn
            .get_atom_name(atom)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .map(|reply| String::from_utf8_lossy(&reply.name).into_owned())
            .unwrap_or_else(|| format!("monitor-{atom}"))
    }

    fn set_window_type(&self, window: Window, kind: &str) -> Result<(), String> {
        let property = self.atom("_NET_WM_WINDOW_TYPE")?;
        let value = self.atom(kind)?;
        self.conn
            .change_property32(
                PropMode::REPLACE,
                window,
                property,
                AtomEnum::ATOM,
                &[value],
            )
            .map_err(fail)?
            .check()
            .map_err(fail)
    }

    fn has_window_type(&self, window: Window, kind: &str) -> Result<bool, String> {
        let property = self.atom("_NET_WM_WINDOW_TYPE")?;
        let value = self.atom(kind)?;
        let reply = self
            .conn
            .get_property(false, window, property, AtomEnum::ATOM, 0, 32)
            .map_err(fail)?
            .reply()
            .map_err(fail)?;
        Ok(reply
            .value32()
            .is_some_and(|mut atoms| atoms.any(|a| a == value)))
    }

    fn set_struts(&self, window: Window, strut: &[u32; 12]) -> Result<(), String> {
        let partial = self.atom("_NET_WM_STRUT_PARTIAL")?;
        let legacy = self.atom("_NET_WM_STRUT")?;
        self.conn
            .change_property32(
                PropMode::REPLACE,
                window,
                partial,
                AtomEnum::CARDINAL,
                strut,
            )
            .map_err(fail)?
            .check()
            .map_err(fail)?;
        self.conn
            .change_property32(
                PropMode::REPLACE,
                window,
                legacy,
                AtomEnum::CARDINAL,
                &strut[..4],
            )
            .map_err(fail)?
            .check()
            .map_err(fail)
    }

    fn clear_struts(&self, window: Window) -> Result<(), String> {
        for name in ["_NET_WM_STRUT_PARTIAL", "_NET_WM_STRUT"] {
            let property = self.atom(name)?;
            self.conn
                .delete_property(window, property)
                .map_err(fail)?
                .check()
                .map_err(fail)?;
        }
        Ok(())
    }

    /// Unmaps and maps a shown window so the window manager reads its type again.
    fn remap_if_shown(&self, window: Window) -> Result<(), String> {
        let shown = self
            .conn
            .get_window_attributes(window)
            .map_err(fail)?
            .reply()
            .map_err(fail)?
            .map_state
            == MapState::VIEWABLE;
        if shown {
            self.conn.unmap_window(window).map_err(fail)?;
            self.conn.map_window(window).map_err(fail)?;
        }
        Ok(())
    }

    fn move_to(&self, window: Window, strip: DisplayRect) -> Result<(), String> {
        let geometry = ConfigureWindowAux::new()
            .x(strip.x)
            .y(strip.y)
            .width(strip.width)
            .height(strip.height);
        self.conn
            .configure_window(window, &geometry)
            .map_err(fail)?;
        Ok(())
    }

    fn sync(&self) -> Result<(), String> {
        self.conn.sync().map_err(fail)
    }
}

fn fail(err: impl std::fmt::Display) -> String {
    format!("the X server refused a dock request: {err}")
}

/// The displays RandR reports, or the whole screen as one.
pub fn displays() -> Vec<DisplayInfo> {
    X11::connect().map(|x| x.displays()).unwrap_or_default()
}

/// Makes the window a dock at the top of the requested display.
pub fn dock(handle: RawWindowHandle, request: &DockRequest) -> Result<(), String> {
    let window = window_of(handle)?;
    let x = X11::connect()?;
    let displays = x.displays();
    let display = DisplayInfo::pick(&displays, request.monitor.as_deref())
        .ok_or("no display was found to dock the widget to")?;
    let strip = display.top_strip(request.physical_height(request.scale));
    let was_dock = x.has_window_type(window, "_NET_WM_WINDOW_TYPE_DOCK")?;
    x.set_window_type(window, "_NET_WM_WINDOW_TYPE_DOCK")?;
    x.set_struts(window, &StrutRules::top(strip))?;
    x.move_to(window, strip)?;
    if !was_dock {
        x.remap_if_shown(window)?;
        x.move_to(window, strip)?;
    }
    x.sync()
}

/// Drops the struts and makes the window a normal one again. A no-op when not docked.
pub fn undock(handle: RawWindowHandle) -> Result<(), String> {
    let window = window_of(handle)?;
    let x = X11::connect()?;
    if !x.has_window_type(window, "_NET_WM_WINDOW_TYPE_DOCK")? {
        return Ok(());
    }
    x.clear_struts(window)?;
    x.set_window_type(window, "_NET_WM_WINDOW_TYPE_NORMAL")?;
    x.remap_if_shown(window)?;
    x.sync()
}

#[cfg(test)]
mod tests {
    use raw_window_handle::{WaylandWindowHandle, XcbWindowHandle, XlibWindowHandle};
    use std::num::NonZeroU32;
    use std::ptr::NonNull;

    use super::*;
    use crate::widgets::desktop::tests::display;

    #[test]
    fn the_strut_reserves_the_top_of_the_display_within_its_columns() {
        let right = display("HDMI-1", false, 2560, 0, 1920, 1080);
        assert_eq!(
            StrutRules::top(right.top_strip(48)),
            [0, 0, 48, 0, 0, 0, 0, 0, 2560, 4479, 0, 0]
        );
    }

    #[test]
    fn a_display_lower_on_the_screen_reserves_down_to_its_strip() {
        let lower = display("DP-2", false, 0, 1440, 1920, 1080);
        let strut = StrutRules::top(lower.top_strip(60));
        assert_eq!(strut[2], 1500);
        assert_eq!((strut[8], strut[9]), (0, 1919));
    }

    #[test]
    fn xlib_and_xcb_handles_give_the_window_id() {
        assert_eq!(
            window_of(RawWindowHandle::Xlib(XlibWindowHandle::new(42))),
            Ok(42)
        );
        assert_eq!(
            window_of(RawWindowHandle::Xcb(XcbWindowHandle::new(
                NonZeroU32::new(7).unwrap()
            ))),
            Ok(7)
        );
        let wayland = RawWindowHandle::Wayland(WaylandWindowHandle::new(NonNull::dangling()));
        assert!(window_of(wayland).is_err());
    }
}
