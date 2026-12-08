//! Corner shape of the main window: whether this system can round it, and the native calls that
//! clip the window to a rounded rectangle.
//!
//! Windows rounds with a window region because `DWMWA_WINDOW_CORNER_PREFERENCE` only offers the
//! system radius. DWM never rounds a window that has a region, and the undecorated window has no
//! DWM shadow to lose, so the region alone decides the corners. DWM's own rounding is turned off
//! for the themed frame so that "off" stays square; the native frame gets the system default back.

use iced::window;

use crate::config::{TitleBar, UiConfig};

pub const SYSTEM_FRAME_REASON: &str = "The system frame draws its own corners";
pub const UNSUPPORTED_REASON: &str = "Rounded corners are not available on this system";

/// Whether the rounded corners setting can take effect, and when.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CornerSupport {
    /// The window shape follows the setting immediately.
    Live,
    /// The setting shows once the window is created again.
    AfterRestart,
    /// The setting has no effect here; the reason is shown beside it.
    Unavailable(&'static str),
}

impl CornerSupport {
    pub fn detect(config: &UiConfig) -> Self {
        Self::for_platform(config, cfg!(windows))
    }

    fn for_platform(config: &UiConfig, windows: bool) -> Self {
        if config.title_bar == TitleBar::System {
            Self::Unavailable(SYSTEM_FRAME_REASON)
        } else if windows {
            Self::Live
        } else {
            Self::Unavailable(UNSUPPORTED_REASON)
        }
    }
}

/// The corners the main window should have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CornerShape {
    /// The native frame owns the corners.
    SystemFrame,
    Square,
    /// Rounded by this many logical pixels.
    Rounded(u8),
}

impl CornerShape {
    pub fn for_config(config: &UiConfig) -> Self {
        Self::for_support(config, CornerSupport::detect(config))
    }

    fn for_support(config: &UiConfig, support: CornerSupport) -> Self {
        if config.title_bar == TitleBar::System {
            return Self::SystemFrame;
        }
        match support {
            CornerSupport::Live if config.rounded_corners => {
                Self::Rounded(config.effective_corner_radius())
            }
            _ => Self::Square,
        }
    }

    /// Logical corner radius the window content is clipped to; zero when square.
    pub fn radius(self) -> f32 {
        match self {
            Self::Rounded(radius) => f32::from(radius),
            Self::SystemFrame | Self::Square => 0.0,
        }
    }
}

/// Whether DWM may round the corners itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DwmCorners {
    SystemDefault,
    DoNotRound,
}

/// A rounded window region in window pixels, as passed to `CreateRoundRectRgn`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoundRegion {
    pub right: i32,
    pub bottom: i32,
    pub diameter: i32,
}

/// Window size in physical pixels, its DPI and whether it fills the screen in either direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub width: i32,
    pub height: i32,
    pub dpi: u32,
    pub edge_to_edge: bool,
}

/// The native state one shaping call leaves the window in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeShape {
    pub dwm: DwmCorners,
    pub region: Option<RoundRegion>,
}

impl NativeShape {
    pub fn resolve(shape: CornerShape, placement: Placement) -> Self {
        match shape {
            CornerShape::SystemFrame => Self {
                dwm: DwmCorners::SystemDefault,
                region: None,
            },
            CornerShape::Square => Self {
                dwm: DwmCorners::DoNotRound,
                region: None,
            },
            CornerShape::Rounded(radius) => {
                let sized = placement.width > 0 && placement.height > 0;
                let region = (sized && !placement.edge_to_edge).then(|| {
                    let (right, bottom) = region_size(placement.width, placement.height);
                    RoundRegion {
                        right,
                        bottom,
                        diameter: 2 * physical_radius(radius, placement.dpi),
                    }
                });
                Self {
                    dwm: DwmCorners::DoNotRound,
                    region,
                }
            }
        }
    }
}

/// Scales a logical radius to physical pixels at `dpi` (96 is 100 %); an unknown DPI of 0 counts
/// as 96.
pub fn physical_radius(logical: u8, dpi: u32) -> i32 {
    let dpi = if dpi == 0 { 96 } else { dpi };
    (f64::from(logical) * f64::from(dpi) / 96.0).round() as i32
}

/// Lower-right corner for a region covering a `width` x `height` window: GDI region shapes
/// exclude their right and bottom edge, so both reach one pixel past the window.
pub fn region_size(width: i32, height: i32) -> (i32, i32) {
    (width + 1, height + 1)
}

/// A screen rectangle in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Bounds {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Bounds {
    /// Maximised, fullscreen and snapped windows fill the work area's height or width; Windows
    /// never rounds those, so neither does the region.
    pub fn is_edge_to_edge(self, work: Bounds) -> bool {
        let spans_height = self.top <= work.top && self.bottom >= work.bottom;
        let spans_width = self.left <= work.left && self.right >= work.right;
        spans_height || spans_width
    }
}

/// Applies a [`CornerShape`] to a live window.
pub struct WindowShape;

impl WindowShape {
    /// Must run on the window's thread (inside `window::run`). Other platforms have nothing to
    /// apply at runtime.
    pub fn apply(window: &dyn window::Window, shape: CornerShape) -> Result<(), String> {
        #[cfg(windows)]
        {
            native::apply(window, shape)
        }
        #[cfg(not(windows))]
        {
            let _ = (window, shape);
            Ok(())
        }
    }
}

#[cfg(windows)]
mod native {
    use std::cell::Cell;
    use std::ffi::c_void;

    use iced::window::raw_window_handle::RawWindowHandle;
    use iced::window::Window;
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DEFAULT, DWMWCP_DONOTROUND,
        DWM_WINDOW_CORNER_PREFERENCE,
    };
    use windows::Win32::Graphics::Gdi::{
        CreateRoundRectRgn, DeleteObject, GetMonitorInfoW, MonitorFromWindow, SetWindowRgn,
        MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsZoomed};

    use super::{Bounds, CornerShape, DwmCorners, NativeShape, Placement, RoundRegion};

    thread_local! {
        /// Last window and state applied; `SetWindowRgn` sends window-position messages, so
        /// resize events that change nothing must not call it again.
        static APPLIED: Cell<Option<(isize, NativeShape)>> = const { Cell::new(None) };
    }

    pub(super) fn apply(window: &dyn Window, shape: CornerShape) -> Result<(), String> {
        let hwnd = hwnd_of(window)?;
        let target = NativeShape::resolve(shape, placement(hwnd)?);
        let key = Some((hwnd.0 as isize, target));
        if APPLIED.get() == key {
            return Ok(());
        }
        // Windows 10 has no corner preference attribute and rejects it; the region still applies.
        if let Err(error) = set_dwm_corners(hwnd, target.dwm) {
            tracing::debug!(%error, "window corner preference not set");
        }
        set_region(hwnd, target.region)?;
        APPLIED.set(key);
        Ok(())
    }

    fn hwnd_of(window: &dyn Window) -> Result<HWND, String> {
        let raw = window
            .window_handle()
            .map_err(|error| format!("window handle unavailable: {error}"))?
            .as_raw();
        let RawWindowHandle::Win32(win32) = raw else {
            return Err("not a Win32 window".into());
        };
        Ok(HWND(win32.hwnd.get() as *mut c_void))
    }

    fn placement(hwnd: HWND) -> Result<Placement, String> {
        let mut rect = RECT::default();
        // SAFETY: `hwnd` is the live window this closure was handed; `rect` is writable.
        unsafe { GetWindowRect(hwnd, &mut rect) }.map_err(|error| format!("measure: {error}"))?;
        let window = Bounds {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        };
        // SAFETY: as above; these only read window state.
        let (zoomed, dpi) = unsafe { (IsZoomed(hwnd).as_bool(), GetDpiForWindow(hwnd)) };
        let edge_to_edge =
            zoomed || work_area(hwnd).is_some_and(|work| window.is_edge_to_edge(work));
        Ok(Placement {
            width: rect.right - rect.left,
            height: rect.bottom - rect.top,
            dpi,
            edge_to_edge,
        })
    }

    fn work_area(hwnd: HWND) -> Option<Bounds> {
        // SAFETY: MonitorFromWindow has no preconditions; the nearest flag always picks a monitor.
        let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..MONITORINFO::default()
        };
        // SAFETY: `info` is a correctly sized MONITORINFO the call fills in.
        if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
            return None;
        }
        let work = info.rcWork;
        Some(Bounds {
            left: work.left,
            top: work.top,
            right: work.right,
            bottom: work.bottom,
        })
    }

    fn set_dwm_corners(hwnd: HWND, corners: DwmCorners) -> windows::core::Result<()> {
        let preference: DWM_WINDOW_CORNER_PREFERENCE = match corners {
            DwmCorners::SystemDefault => DWMWCP_DEFAULT,
            DwmCorners::DoNotRound => DWMWCP_DONOTROUND,
        };
        // SAFETY: the attribute takes a pointer to a DWM_WINDOW_CORNER_PREFERENCE of that size.
        unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                std::ptr::from_ref(&preference).cast(),
                std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
            )
        }
    }

    fn set_region(hwnd: HWND, region: Option<RoundRegion>) -> Result<(), String> {
        let handle = match region {
            Some(r) => {
                // SAFETY: plain GDI object creation from integers.
                let rgn =
                    unsafe { CreateRoundRectRgn(0, 0, r.right, r.bottom, r.diameter, r.diameter) };
                if rgn.is_invalid() {
                    return Err("CreateRoundRectRgn failed".into());
                }
                Some(rgn)
            }
            None => None,
        };
        // SAFETY: `hwnd` is live; on success the system owns the region and frees it, so it is
        // never deleted here.
        if unsafe { SetWindowRgn(hwnd, handle, true) } == 0 {
            if let Some(rgn) = handle {
                // SAFETY: the call failed, so the region is still ours to free.
                let _ = unsafe { DeleteObject(rgn.into()) };
            }
            return Err("SetWindowRgn failed".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn placement(width: i32, height: i32, dpi: u32, edge_to_edge: bool) -> Placement {
        Placement {
            width,
            height,
            dpi,
            edge_to_edge,
        }
    }

    fn config(title_bar: TitleBar, rounded: bool, radius: u8) -> UiConfig {
        UiConfig {
            title_bar,
            rounded_corners: rounded,
            corner_radius: radius,
            ..UiConfig::default()
        }
    }

    #[test]
    fn logical_radius_scales_with_dpi() {
        assert_eq!(physical_radius(12, 96), 12);
        assert_eq!(physical_radius(12, 120), 15);
        assert_eq!(physical_radius(12, 144), 18);
        assert_eq!(physical_radius(12, 192), 24);
        assert_eq!(physical_radius(5, 120), 6);
        assert_eq!(physical_radius(7, 144), 11);
        assert_eq!(physical_radius(24, 0), 24);
    }

    #[test]
    fn region_reaches_one_pixel_past_the_window() {
        assert_eq!(region_size(1280, 800), (1281, 801));
    }

    #[test]
    fn system_frame_is_never_shaped_and_explains_why() {
        let system = config(TitleBar::System, true, 16);
        assert_eq!(
            CornerSupport::for_platform(&system, true),
            CornerSupport::Unavailable(SYSTEM_FRAME_REASON)
        );
        assert_eq!(
            CornerSupport::detect(&system),
            CornerSupport::Unavailable(SYSTEM_FRAME_REASON)
        );
        assert_eq!(CornerShape::for_config(&system), CornerShape::SystemFrame);
        let native = NativeShape::resolve(CornerShape::SystemFrame, placement(800, 600, 96, false));
        assert_eq!(native.dwm, DwmCorners::SystemDefault);
        assert_eq!(native.region, None);
    }

    #[test]
    fn current_platform_support() {
        let themed = config(TitleBar::Themed, true, 16);
        let expected = if cfg!(windows) {
            CornerSupport::Live
        } else {
            CornerSupport::Unavailable(UNSUPPORTED_REASON)
        };
        assert_eq!(CornerSupport::detect(&themed), expected);
        assert_eq!(
            CornerSupport::for_platform(&themed, false),
            CornerSupport::Unavailable(UNSUPPORTED_REASON)
        );
    }

    #[test]
    fn themed_frame_rounds_only_when_live_and_switched_on() {
        let on = config(TitleBar::Themed, true, 99);
        assert_eq!(
            CornerShape::for_support(&on, CornerSupport::Live),
            CornerShape::Rounded(24)
        );
        let unavailable = CornerSupport::Unavailable(UNSUPPORTED_REASON);
        assert_eq!(
            CornerShape::for_support(&on, unavailable),
            CornerShape::Square
        );
        let off = config(TitleBar::Themed, false, 12);
        assert_eq!(
            CornerShape::for_support(&off, CornerSupport::Live),
            CornerShape::Square
        );
        assert_eq!(CornerShape::Rounded(10).radius(), 10.0);
        assert_eq!(CornerShape::Square.radius(), 0.0);
    }

    #[test]
    fn square_turns_dwm_rounding_off_and_clears_the_region() {
        let native = NativeShape::resolve(CornerShape::Square, placement(800, 600, 96, false));
        assert_eq!(native.dwm, DwmCorners::DoNotRound);
        assert_eq!(native.region, None);
    }

    #[test]
    fn rounded_builds_a_region_at_the_physical_radius() {
        let native =
            NativeShape::resolve(CornerShape::Rounded(12), placement(1500, 900, 144, false));
        assert_eq!(native.dwm, DwmCorners::DoNotRound);
        assert_eq!(
            native.region,
            Some(RoundRegion {
                right: 1501,
                bottom: 901,
                diameter: 36,
            })
        );
    }

    #[test]
    fn edge_to_edge_or_unsized_windows_drop_the_region() {
        let filled = NativeShape::resolve(CornerShape::Rounded(12), placement(1500, 900, 96, true));
        assert_eq!(filled.region, None);
        assert_eq!(filled.dwm, DwmCorners::DoNotRound);
        let empty = NativeShape::resolve(CornerShape::Rounded(12), placement(0, 0, 96, false));
        assert_eq!(empty.region, None);
    }

    #[test]
    fn spanning_the_work_area_counts_as_edge_to_edge() {
        let work = Bounds {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let floating = Bounds {
            left: 100,
            top: 100,
            right: 1200,
            bottom: 900,
        };
        let snapped_left = Bounds {
            left: -7,
            top: 0,
            right: 967,
            bottom: 1047,
        };
        let top_half = Bounds {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 520,
        };
        let maximised = Bounds {
            left: -8,
            top: -8,
            right: 1928,
            bottom: 1048,
        };
        let quarter = Bounds {
            left: 0,
            top: 0,
            right: 960,
            bottom: 520,
        };
        assert!(!floating.is_edge_to_edge(work));
        assert!(snapped_left.is_edge_to_edge(work));
        assert!(top_half.is_edge_to_edge(work));
        assert!(maximised.is_edge_to_edge(work));
        assert!(!quarter.is_edge_to_edge(work));
    }
}
