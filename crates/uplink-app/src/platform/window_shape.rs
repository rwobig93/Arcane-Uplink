//! Corner shape of the main window: whether this system can round it, and the native call that
//! keeps DWM from rounding it a second time.
//!
//! The app paints its own rounded corners on a transparent window (`shell::rounded_surface`), so
//! the native side only decides who owns the corners: the native frame keeps the system default,
//! the themed frame turns DWM's rounding and border off so that only the painted shape shows.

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
    /// What is known before the main window decided: nothing can be rounded yet.
    pub fn detect(config: &UiConfig) -> Self {
        if config.title_bar == TitleBar::System {
            Self::Unavailable(SYSTEM_FRAME_REASON)
        } else {
            Self::Unavailable(UNSUPPORTED_REASON)
        }
    }
}

/// Who owns the corners of the main window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CornerShape {
    /// The native frame owns the corners.
    SystemFrame,
    /// The window draws its own shape; the system adds no rounding.
    Painted,
}

impl CornerShape {
    pub fn for_config(config: &UiConfig) -> Self {
        if config.title_bar == TitleBar::System {
            Self::SystemFrame
        } else {
            Self::Painted
        }
    }

    pub fn dwm(self) -> DwmCorners {
        match self {
            Self::SystemFrame => DwmCorners::SystemDefault,
            Self::Painted => DwmCorners::DoNotRound,
        }
    }
}

/// Whether DWM may round the corners itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DwmCorners {
    SystemDefault,
    DoNotRound,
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
    /// Maximised, fullscreen and snapped windows fill the work area's height or width; those
    /// stay square.
    pub fn is_edge_to_edge(self, work: Bounds) -> bool {
        let spans_height = self.top <= work.top && self.bottom >= work.bottom;
        let spans_width = self.left <= work.left && self.right >= work.right;
        spans_height || spans_width
    }
}

/// Native window calls for the main window.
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

    /// Whether the window is maximised or fills the work area's height or width (snapped), so a
    /// painted rounded window must turn square. Must run on the window's thread.
    pub fn fills_work_area(window: &dyn window::Window) -> bool {
        #[cfg(windows)]
        {
            native::fills_work_area(window)
        }
        #[cfg(not(windows))]
        {
            let _ = window;
            false
        }
    }
}

#[cfg(windows)]
mod native {
    use std::cell::Cell;
    use std::ffi::c_void;

    use iced::window::raw_window_handle::RawWindowHandle;
    use iced::window::Window;
    use windows::Win32::Foundation::{E_INVALIDARG, HWND, RECT};
    use windows::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DEFAULT, DWMWCP_DONOTROUND,
        DWM_WINDOW_CORNER_PREFERENCE,
    };
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsZoomed};

    use super::{Bounds, CornerShape, DwmCorners};

    thread_local! {
        /// Last window and preference applied; resize events that change nothing must not call
        /// DWM again.
        static APPLIED: Cell<Option<(isize, DwmCorners)>> = const { Cell::new(None) };
    }

    pub(super) fn apply(window: &dyn Window, shape: CornerShape) -> Result<(), String> {
        let hwnd = hwnd_of(window)?;
        let target = shape.dwm();
        let key = Some((hwnd.0 as isize, target));
        if APPLIED.get() == key {
            return Ok(());
        }
        set_dwm_corners(hwnd, target)?;
        APPLIED.set(key);
        Ok(())
    }

    pub(super) fn fills_work_area(window: &dyn Window) -> bool {
        let Ok(hwnd) = hwnd_of(window) else {
            return false;
        };
        // SAFETY: `hwnd` is the live window this closure was handed.
        if unsafe { IsZoomed(hwnd) }.as_bool() {
            return true;
        }
        let mut rect = RECT::default();
        // SAFETY: as above; `rect` is writable.
        if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
            return false;
        }
        let bounds = Bounds {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        };
        work_area(hwnd).is_some_and(|work| bounds.is_edge_to_edge(work))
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

    fn set_dwm_corners(hwnd: HWND, corners: DwmCorners) -> Result<(), String> {
        let preference: DWM_WINDOW_CORNER_PREFERENCE = match corners {
            DwmCorners::SystemDefault => DWMWCP_DEFAULT,
            DwmCorners::DoNotRound => DWMWCP_DONOTROUND,
        };
        // SAFETY: the attribute takes a pointer to a DWM_WINDOW_CORNER_PREFERENCE of that size.
        let result = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                std::ptr::from_ref(&preference).cast(),
                std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
            )
        };
        match result {
            Ok(()) => Ok(()),
            // Windows 10 does not know the attribute and does not round windows either.
            Err(error) if error.code() == E_INVALIDARG => Ok(()),
            Err(error) => Err(format!("window corner preference not set: {error}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(title_bar: TitleBar, rounded: bool) -> UiConfig {
        UiConfig {
            title_bar,
            rounded_corners: rounded,
            ..UiConfig::default()
        }
    }

    #[test]
    fn system_frame_keeps_the_system_corners_and_explains_why() {
        let system = config(TitleBar::System, true);
        assert_eq!(
            CornerSupport::detect(&system),
            CornerSupport::Unavailable(SYSTEM_FRAME_REASON)
        );
        let shape = CornerShape::for_config(&system);
        assert_eq!(shape, CornerShape::SystemFrame);
        assert_eq!(shape.dwm(), DwmCorners::SystemDefault);
    }

    #[test]
    fn nothing_is_rounded_before_the_surface_decided() {
        assert_eq!(
            CornerSupport::detect(&config(TitleBar::Themed, true)),
            CornerSupport::Unavailable(UNSUPPORTED_REASON)
        );
    }

    #[test]
    fn the_themed_frame_turns_dwm_rounding_off_whether_or_not_it_is_rounded() {
        for rounded in [false, true] {
            let shape = CornerShape::for_config(&config(TitleBar::Themed, rounded));
            assert_eq!(shape, CornerShape::Painted);
            assert_eq!(shape.dwm(), DwmCorners::DoNotRound);
        }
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
