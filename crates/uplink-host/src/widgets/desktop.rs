//! Platform hook for the "on desktop" widget mode (always below every
//! application window).
//!
//! The manager falls back to `Window` mode (with the reason in the UI) when
//! [`DesktopLayer::availability`] says no or [`DesktopLayer::attach`] fails,
//! and calls [`DesktopLayer::detach`] before any mode change away from
//! `OnDesktop`.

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
