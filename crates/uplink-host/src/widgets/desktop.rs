//! Platform hook for the "on desktop" widget mode (always below every
//! application window) and the "dock" mode (spans the top of a display and
//! reserves that space).
//!
//! The manager falls back to `Window` mode (with the reason in the UI) when
//! [`DesktopLayer::availability`] says no or [`DesktopLayer::attach`] fails,
//! and calls [`DesktopLayer::detach`] before any mode change away from
//! `OnDesktop`. Docking follows the same pattern with
//! [`DesktopLayer::dock_availability`], [`DesktopLayer::dock`] and
//! [`DesktopLayer::undock`].

use std::sync::Arc;

use raw_window_handle::RawWindowHandle;
use serde::Serialize;

/// Whether "on desktop" can be used on this machine/session right now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeAvailability {
    pub available: bool,
    /// User-facing reason when unavailable (shown next to the disabled mode).
    pub reason: Option<String>,
    /// User-facing informational caveat shown next to the mode picker even
    /// when the mode is available. Distinct from `reason`: this is never an
    /// error and never causes a fallback to another mode.
    pub note: Option<String>,
}

impl ModeAvailability {
    pub fn available() -> Self {
        Self {
            available: true,
            reason: None,
            note: None,
        }
    }

    /// Available, but with an informational caveat: the mode still works and
    /// is not shown as an error, it just cannot do everything it does
    /// elsewhere.
    pub fn available_with_note(note: impl Into<String>) -> Self {
        Self {
            available: true,
            reason: None,
            note: Some(note.into()),
        }
    }

    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            available: false,
            reason: Some(reason.into()),
            note: None,
        }
    }
}

/// A rectangle in physical pixels, in virtual-screen (Windows) or root-window
/// (X11) coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// One display a widget can dock to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayInfo {
    /// The platform's name for the display (`\\.\DISPLAY2` on Windows, the RandR
    /// monitor name such as `HDMI-1` on X11); saved as a widget's `monitor`.
    pub id: String,
    pub primary: bool,
    pub bounds: DisplayRect,
}

impl DisplayInfo {
    /// The display named `monitor`, else the primary one, else the first. A saved display
    /// that is no longer connected therefore docks to the primary display.
    pub fn pick<'a>(displays: &'a [DisplayInfo], monitor: Option<&str>) -> Option<&'a DisplayInfo> {
        monitor
            .and_then(|id| displays.iter().find(|d| d.id == id))
            .or_else(|| displays.iter().find(|d| d.primary))
            .or_else(|| displays.first())
    }

    /// The display `rect` mostly sits on: the one it overlaps most, else the one whose centre is
    /// nearest to the centre of `rect`. `None` only when there are no displays.
    pub fn containing(displays: &[DisplayInfo], rect: DisplayRect) -> Option<&DisplayInfo> {
        let overlap = |d: &DisplayInfo| {
            let b = &d.bounds;
            let width = (i64::from(rect.x) + i64::from(rect.width))
                .min(i64::from(b.x) + i64::from(b.width))
                - i64::from(rect.x).max(i64::from(b.x));
            let height = (i64::from(rect.y) + i64::from(rect.height))
                .min(i64::from(b.y) + i64::from(b.height))
                - i64::from(rect.y).max(i64::from(b.y));
            width.max(0) * height.max(0)
        };
        let best = displays
            .iter()
            .map(|d| (d, overlap(d)))
            .filter(|(_, area)| *area > 0)
            .fold(None::<(&DisplayInfo, i64)>, |best, (d, area)| match best {
                Some((_, top)) if top >= area => best,
                _ => Some((d, area)),
            });
        if let Some((display, _)) = best {
            return Some(display);
        }
        // Doubled coordinates keep the centres integral.
        let centre = |x: i32, y: i32, w: u32, h: u32| {
            (
                2 * i64::from(x) + i64::from(w),
                2 * i64::from(y) + i64::from(h),
            )
        };
        let (cx, cy) = centre(rect.x, rect.y, rect.width, rect.height);
        displays.iter().min_by_key(|d| {
            let b = &d.bounds;
            let (dx, dy) = centre(b.x, b.y, b.width, b.height);
            (dx - cx).pow(2) + (dy - cy).pow(2)
        })
    }

    /// The strip a docked window of `height` physical pixels takes: the full width at the
    /// top of the display, never taller than the display.
    pub fn top_strip(&self, height: u32) -> DisplayRect {
        DisplayRect {
            x: self.bounds.x,
            y: self.bounds.y,
            width: self.bounds.width,
            height: height.clamp(1, self.bounds.height.max(1)),
        }
    }
}

/// What a docked widget asks for.
#[derive(Debug, Clone, PartialEq)]
pub struct DockRequest {
    /// [`DisplayInfo::id`] of the display to span; `None` for the primary display.
    pub monitor: Option<String>,
    /// The widget's height in logical pixels.
    pub height: f64,
    /// The window's current scale factor, used where the platform cannot tell the target
    /// display's own scale (X11).
    pub scale: f64,
}

impl DockRequest {
    /// `height` in physical pixels at `scale`, at least one pixel.
    pub fn physical_height(&self, scale: f64) -> u32 {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        (self.height * scale)
            .round()
            .clamp(1.0, f64::from(u32::MAX)) as u32
    }
}

/// Shown next to the disabled dock mode where no platform support exists.
pub const DOCK_NOT_SUPPORTED: &str = "Docking is not available on this platform";

/// Window level a widget window asks its toolkit for at creation, for layers
/// that are a plain window property rather than a native subclass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopStacking {
    Normal,
    /// Below every application window (X11 keep-below).
    AlwaysOnBottom,
}

/// Keeps a widget window below all application windows.
///
/// Windows are identified by their raw handle. Every call must run on the
/// thread that owns the window (the UI thread): the native layer subclasses
/// the window procedure, which only works from there.
pub trait DesktopLayer: Send + Sync {
    fn availability(&self) -> ModeAvailability;

    /// Whether "always on top" can be honoured; the toolkit ignores the level on Wayland.
    fn always_on_top_availability(&self) -> ModeAvailability {
        ModeAvailability::available()
    }

    /// The level the window should be created with while in "on desktop".
    fn stacking(&self) -> DesktopStacking {
        DesktopStacking::Normal
    }

    /// Puts the window into the bottom layer. `Err` is shown to the user and
    /// the widget falls back to `Window` mode.
    fn attach(&self, window: RawWindowHandle) -> Result<(), String>;

    /// Restores normal stacking. Called before switching to another mode or
    /// closing; must be a no-op when not attached.
    fn detach(&self, window: RawWindowHandle) -> Result<(), String>;

    /// Whether "dock" can be used in this session.
    fn dock_availability(&self) -> ModeAvailability {
        ModeAvailability::unavailable(DOCK_NOT_SUPPORTED)
    }

    /// The displays a widget can dock to; empty where they cannot be listed.
    fn displays(&self) -> Vec<DisplayInfo> {
        Vec::new()
    }

    /// Moves the window to the top of the requested display, spanning its width, and
    /// reserves that strip so other windows stay out of it. Calling it again on a docked
    /// window applies the new request. `Err` is shown to the user and the widget falls back
    /// to `Window` mode.
    fn dock(&self, _window: RawWindowHandle, _request: &DockRequest) -> Result<(), String> {
        Err(DOCK_NOT_SUPPORTED.to_string())
    }

    /// Gives the reserved strip back and restores normal window behavior; the caller puts
    /// the window back where it was. Must be a no-op when not docked.
    fn undock(&self, _window: RawWindowHandle) -> Result<(), String> {
        Ok(())
    }

    /// Keeps a fit-width strip across `area` (physical pixels, the work area of its display)
    /// while the user drags it, so it only moves vertically. Pointer positions outside the
    /// area are not held, so a drag to another display still goes there. A no-op where the
    /// platform cannot hold a window during a drag, and for a docked window.
    fn hold_width(&self, _window: RawWindowHandle, _area: DisplayRect) -> Result<(), String> {
        Ok(())
    }

    /// Stops the hold of [`Self::hold_width`]. Must be a no-op when not held.
    fn release_width(&self, _window: RawWindowHandle) -> Result<(), String> {
        Ok(())
    }
}

/// Gives back every strip reserved by a docked widget in this process. Safe to call from
/// any thread and more than once; used on exit and from the panic hook, because Windows
/// documents that an app must remove its reservation itself. X11 needs nothing here: the
/// server destroys a client's windows, and with them their struts, when it disconnects.
pub fn release_dock_reservations() {
    #[cfg(windows)]
    super::dock_windows::release_dock_reservations();
}

/// Layer for platforms with no implementation.
pub struct UnavailableDesktopLayer {
    reason: &'static str,
}

impl UnavailableDesktopLayer {
    pub const NOT_SUPPORTED: &'static str = "On desktop mode is not available on this platform";

    pub fn new(reason: &'static str) -> Self {
        Self { reason }
    }
}

impl DesktopLayer for UnavailableDesktopLayer {
    fn availability(&self) -> ModeAvailability {
        ModeAvailability::unavailable(self.reason)
    }

    fn attach(&self, _window: RawWindowHandle) -> Result<(), String> {
        Err(self.reason.to_string())
    }

    fn detach(&self, _window: RawWindowHandle) -> Result<(), String> {
        Ok(())
    }
}

/// The desktop layer for the running platform.
pub fn platform_desktop_layer() -> Arc<dyn DesktopLayer> {
    #[cfg(windows)]
    {
        super::desktop_windows::layer()
    }
    #[cfg(target_os = "linux")]
    {
        super::desktop_linux::layer()
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        Arc::new(UnavailableDesktopLayer::new(
            UnavailableDesktopLayer::NOT_SUPPORTED,
        ))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn display(id: &str, primary: bool, x: i32, y: i32, w: u32, h: u32) -> DisplayInfo {
        DisplayInfo {
            id: id.to_string(),
            primary,
            bounds: DisplayRect {
                x,
                y,
                width: w,
                height: h,
            },
        }
    }

    /// A primary display with a second one to its left at negative coordinates.
    pub(crate) fn two_displays() -> Vec<DisplayInfo> {
        vec![
            display(r"\\.\DISPLAY1", true, 0, 0, 2560, 1440),
            display(r"\\.\DISPLAY2", false, -1920, 200, 1920, 1080),
        ]
    }

    #[test]
    fn the_named_display_is_picked() {
        let displays = two_displays();
        let picked = DisplayInfo::pick(&displays, Some(r"\\.\DISPLAY2")).unwrap();
        assert_eq!(picked.bounds.x, -1920);
    }

    #[test]
    fn no_choice_or_a_missing_display_falls_back_to_the_primary() {
        let displays = two_displays();
        assert!(DisplayInfo::pick(&displays, None).unwrap().primary);
        assert!(
            DisplayInfo::pick(&displays, Some("HDMI-9"))
                .unwrap()
                .primary
        );
        assert_eq!(DisplayInfo::pick(&[], None), None);
    }

    fn rect(x: i32, y: i32, width: u32, height: u32) -> DisplayRect {
        DisplayRect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn the_display_with_the_largest_overlap_contains_a_rect() {
        let displays = two_displays();
        // Straddles the seam at x = 0, mostly on the left display.
        let on_left = DisplayInfo::containing(&displays, rect(-600, 300, 800, 200)).unwrap();
        assert_eq!(on_left.id, r"\\.\DISPLAY2");
        let on_right = DisplayInfo::containing(&displays, rect(-100, 300, 800, 200)).unwrap();
        assert_eq!(on_right.id, r"\\.\DISPLAY1");
    }

    #[test]
    fn a_rect_off_every_display_goes_to_the_nearest_centre() {
        let displays = two_displays();
        let far_left = DisplayInfo::containing(&displays, rect(-9000, 0, 400, 100)).unwrap();
        assert_eq!(far_left.id, r"\\.\DISPLAY2");
        let far_right = DisplayInfo::containing(&displays, rect(9000, 0, 400, 100)).unwrap();
        assert_eq!(far_right.id, r"\\.\DISPLAY1");
    }

    #[test]
    fn no_displays_contain_nothing() {
        assert_eq!(DisplayInfo::containing(&[], rect(0, 0, 10, 10)), None);
    }

    #[test]
    fn without_a_primary_the_first_display_is_used() {
        let displays = vec![display("DP-1", false, 0, 0, 1920, 1080)];
        assert_eq!(DisplayInfo::pick(&displays, None).unwrap().id, "DP-1");
    }

    #[test]
    fn the_top_strip_spans_the_display_width_at_its_top_edge() {
        let displays = two_displays();
        let strip = DisplayInfo::pick(&displays, Some(r"\\.\DISPLAY2"))
            .unwrap()
            .top_strip(72);
        assert_eq!(
            strip,
            DisplayRect {
                x: -1920,
                y: 200,
                width: 1920,
                height: 72
            }
        );
        let tall = displays[0].top_strip(5000);
        assert_eq!(tall.height, 1440);
        assert_eq!(displays[0].top_strip(0).height, 1);
    }

    #[test]
    fn the_physical_height_follows_the_scale() {
        let request = DockRequest {
            monitor: None,
            height: 48.0,
            scale: 1.5,
        };
        assert_eq!(request.physical_height(1.5), 72);
        assert_eq!(request.physical_height(1.0), 48);
        assert_eq!(request.physical_height(0.0), 48);
        assert_eq!(request.physical_height(f64::NAN), 48);
    }
}
