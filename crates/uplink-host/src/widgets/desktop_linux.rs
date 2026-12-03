//! "On desktop" widget layer for Linux.
//!
//! - **X11:** the window manager keeps a window below the others when it is
//!   created with the always-on-bottom level ([`DesktopStacking::AlwaysOnBottom`]),
//!   so nothing is attached natively; the UI requests the level and this layer
//!   only reports the capability.
//! - **Wayland:** the core protocol gives clients no way to control stacking
//!   order, so the mode is reported unavailable with a reason the UI shows next
//!   to the disabled option, and the widget runs as a normal window.
//!
//! Dock mode (`dock_x11.rs`) follows the same split: available on X11, and
//! reported unavailable on Wayland, where reserving screen space needs the
//! layer-shell protocol the toolkit cannot use.
//!
//! The session type is read from the environment (`WAYLAND_DISPLAY`,
//! `XDG_SESSION_TYPE`). An app moved onto XWayland with [`force_xwayland`] counts as X11,
//! where stacking levels work.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use raw_window_handle::RawWindowHandle;

use super::desktop::{DesktopLayer, DesktopStacking, DisplayInfo, DockRequest, ModeAvailability};

/// Shown next to the disabled mode on Wayland.
pub const WAYLAND_REASON: &str = "Wayland does not let apps place a window below every \
application, so widgets run as normal windows on this session";

/// Shown next to "Always on top" on Wayland.
pub const WAYLAND_ALWAYS_ON_TOP_REASON: &str = "Wayland does not let apps keep a window above \
the others. In KDE, add a window rule for the app id uplink-ui with \"Keep above\" set to Force, \
or turn on XWayland for widgets";

/// Shown next to the disabled dock mode on Wayland.
pub const WAYLAND_DOCK_REASON: &str = "Wayland does not let apps reserve space at the edge of the \
screen. Turn on XWayland for widgets to dock them";

static XWAYLAND_FORCED: AtomicBool = AtomicBool::new(false);

/// Whether this process was moved onto XWayland by [`force_xwayland`].
pub fn xwayland_forced() -> bool {
    XWAYLAND_FORCED.load(Ordering::Relaxed)
}

/// Whether the desktop session is Wayland, counting a process moved onto XWayland.
pub fn wayland_session() -> bool {
    xwayland_forced() || SessionType::detect() == SessionType::Wayland
}

/// Whether an X server (XWayland on a Wayland session) can be reached: `DISPLAY` is set.
pub fn xwayland_available() -> bool {
    display_is_set(std::env::var("DISPLAY").ok().as_deref())
}

fn display_is_set(display: Option<&str>) -> bool {
    display.is_some_and(|value| !value.is_empty())
}

/// Makes the toolkit connect through XWayland instead of Wayland by clearing the Wayland
/// variables it reads. Does nothing and returns `false` when no X display is reachable.
///
/// Call it before the toolkit starts and before any other thread can read the environment.
pub fn force_xwayland() -> bool {
    if !xwayland_available() {
        return false;
    }
    std::env::remove_var("WAYLAND_DISPLAY");
    std::env::remove_var("WAYLAND_SOCKET");
    XWAYLAND_FORCED.store(true, Ordering::Relaxed);
    true
}

/// How the current graphical session talks to the compositor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionType {
    X11,
    Wayland,
}

impl SessionType {
    pub fn detect() -> Self {
        if xwayland_forced() {
            return Self::X11;
        }
        Self::from_env(
            std::env::var("WAYLAND_DISPLAY").ok().as_deref(),
            std::env::var("XDG_SESSION_TYPE").ok().as_deref(),
        )
    }

    /// A non-empty `WAYLAND_DISPLAY` means a Wayland session; otherwise
    /// `XDG_SESSION_TYPE` decides, defaulting to X11 when neither is set.
    pub fn from_env(wayland_display: Option<&str>, session_type: Option<&str>) -> Self {
        if wayland_display.is_some_and(|value| !value.is_empty()) {
            return Self::Wayland;
        }
        match session_type.map(str::to_ascii_lowercase).as_deref() {
            Some("wayland") => Self::Wayland,
            _ => Self::X11,
        }
    }
}

pub fn layer() -> Arc<dyn DesktopLayer> {
    Arc::new(LinuxDesktopLayer::new(SessionType::detect()))
}

pub struct LinuxDesktopLayer {
    session: SessionType,
}

impl LinuxDesktopLayer {
    pub fn new(session: SessionType) -> Self {
        Self { session }
    }
}

impl DesktopLayer for LinuxDesktopLayer {
    fn availability(&self) -> ModeAvailability {
        match self.session {
            SessionType::X11 => ModeAvailability::available(),
            SessionType::Wayland => ModeAvailability::unavailable(WAYLAND_REASON),
        }
    }

    fn always_on_top_availability(&self) -> ModeAvailability {
        match self.session {
            SessionType::X11 => ModeAvailability::available(),
            SessionType::Wayland => ModeAvailability::unavailable(WAYLAND_ALWAYS_ON_TOP_REASON),
        }
    }

    fn stacking(&self) -> DesktopStacking {
        match self.session {
            SessionType::X11 => DesktopStacking::AlwaysOnBottom,
            SessionType::Wayland => DesktopStacking::Normal,
        }
    }

    fn attach(&self, _window: RawWindowHandle) -> Result<(), String> {
        match self.session {
            SessionType::X11 => Ok(()),
            SessionType::Wayland => Err(WAYLAND_REASON.to_string()),
        }
    }

    fn detach(&self, _window: RawWindowHandle) -> Result<(), String> {
        Ok(())
    }

    fn dock_availability(&self) -> ModeAvailability {
        match self.session {
            SessionType::X11 => ModeAvailability::available(),
            SessionType::Wayland => ModeAvailability::unavailable(WAYLAND_DOCK_REASON),
        }
    }

    fn displays(&self) -> Vec<DisplayInfo> {
        match self.session {
            SessionType::X11 => x11::displays(),
            SessionType::Wayland => Vec::new(),
        }
    }

    fn dock(&self, window: RawWindowHandle, request: &DockRequest) -> Result<(), String> {
        match self.session {
            SessionType::X11 => x11::dock(window, request),
            SessionType::Wayland => Err(WAYLAND_DOCK_REASON.to_string()),
        }
    }

    fn undock(&self, window: RawWindowHandle) -> Result<(), String> {
        match self.session {
            SessionType::X11 => x11::undock(window),
            SessionType::Wayland => Ok(()),
        }
    }
}

/// The X11 dock on Linux; elsewhere (where this module is only built for its tests) docking
/// reports itself unsupported.
#[cfg(target_os = "linux")]
use super::dock_x11 as x11;

#[cfg(not(target_os = "linux"))]
mod x11 {
    use raw_window_handle::RawWindowHandle;

    use super::super::desktop::{DisplayInfo, DockRequest, DOCK_NOT_SUPPORTED};

    pub fn displays() -> Vec<DisplayInfo> {
        Vec::new()
    }

    pub fn dock(_window: RawWindowHandle, _request: &DockRequest) -> Result<(), String> {
        Err(DOCK_NOT_SUPPORTED.to_string())
    }

    pub fn undock(_window: RawWindowHandle) -> Result<(), String> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use raw_window_handle::XlibWindowHandle;

    use super::*;

    fn handle() -> RawWindowHandle {
        RawWindowHandle::Xlib(XlibWindowHandle::new(1))
    }

    #[test]
    fn a_wayland_display_means_wayland() {
        assert_eq!(
            SessionType::from_env(Some("wayland-0"), None),
            SessionType::Wayland
        );
        assert_eq!(
            SessionType::from_env(Some("wayland-0"), Some("x11")),
            SessionType::Wayland
        );
    }

    #[test]
    fn the_session_type_decides_without_a_wayland_display() {
        assert_eq!(
            SessionType::from_env(None, Some("Wayland")),
            SessionType::Wayland
        );
        assert_eq!(SessionType::from_env(None, Some("x11")), SessionType::X11);
        assert_eq!(
            SessionType::from_env(Some(""), Some("x11")),
            SessionType::X11
        );
        assert_eq!(SessionType::from_env(None, None), SessionType::X11);
    }

    #[test]
    fn always_on_top_is_unavailable_on_wayland_with_the_kwin_rule_hint() {
        let availability =
            LinuxDesktopLayer::new(SessionType::Wayland).always_on_top_availability();
        assert!(!availability.available);
        let reason = availability.reason.unwrap();
        assert!(reason.contains("uplink-ui") && reason.contains("Keep above"));
    }

    #[test]
    fn always_on_top_is_available_on_x11() {
        let layer = LinuxDesktopLayer::new(SessionType::X11);
        assert!(layer.always_on_top_availability().available);
    }

    #[test]
    fn xwayland_needs_a_non_empty_display() {
        assert!(display_is_set(Some(":0")));
        assert!(!display_is_set(Some("")));
        assert!(!display_is_set(None));
    }

    #[test]
    fn x11_asks_for_the_bottom_level_and_attach_is_a_no_op() {
        let layer = LinuxDesktopLayer::new(SessionType::X11);
        assert!(layer.availability().available);
        assert_eq!(layer.stacking(), DesktopStacking::AlwaysOnBottom);
        assert!(layer.attach(handle()).is_ok());
        assert!(layer.detach(handle()).is_ok());
    }

    #[test]
    fn docking_is_unavailable_on_wayland_with_the_xwayland_hint() {
        let layer = LinuxDesktopLayer::new(SessionType::Wayland);
        let availability = layer.dock_availability();
        assert!(!availability.available);
        assert!(availability.reason.unwrap().contains("XWayland"));
        assert!(layer.displays().is_empty());
        let request = DockRequest {
            monitor: None,
            height: 48.0,
            scale: 1.0,
        };
        assert!(layer.dock(handle(), &request).is_err());
        assert!(layer.undock(handle()).is_ok());
    }

    #[test]
    fn docking_is_available_on_x11() {
        assert!(
            LinuxDesktopLayer::new(SessionType::X11)
                .dock_availability()
                .available
        );
    }

    #[test]
    fn wayland_is_unavailable_with_a_reason_and_stays_a_normal_window() {
        let layer = LinuxDesktopLayer::new(SessionType::Wayland);
        let availability = layer.availability();
        assert!(!availability.available);
        assert_eq!(availability.reason.as_deref(), Some(WAYLAND_REASON));
        assert_eq!(layer.stacking(), DesktopStacking::Normal);
        assert!(layer.attach(handle()).is_err());
        assert!(layer.detach(handle()).is_ok());
    }
}
