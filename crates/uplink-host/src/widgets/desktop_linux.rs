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
//! The session type is read from the environment (`WAYLAND_DISPLAY`,
//! `XDG_SESSION_TYPE`); an app forced onto XWayland is expected to clear
//! `WAYLAND_DISPLAY` and so counts as X11.

use std::sync::Arc;

use raw_window_handle::RawWindowHandle;

use super::desktop::{DesktopLayer, DesktopStacking, ModeAvailability};

/// Shown next to the disabled mode on Wayland.
pub const WAYLAND_REASON: &str = "Wayland does not let apps place a window below every \
application, so widgets run as normal windows on this session";

/// How the current graphical session talks to the compositor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionType {
    X11,
    Wayland,
}

impl SessionType {
    pub fn detect() -> Self {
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
    fn x11_asks_for_the_bottom_level_and_attach_is_a_no_op() {
        let layer = LinuxDesktopLayer::new(SessionType::X11);
        assert!(layer.availability().available);
        assert_eq!(layer.stacking(), DesktopStacking::AlwaysOnBottom);
        assert!(layer.attach(handle()).is_ok());
        assert!(layer.detach(handle()).is_ok());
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
