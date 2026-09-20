//! Platform hook for the "on desktop" widget mode (always below every
//! application window).
//!
//! Extension point for 6-15 (Windows) and 6-16 (Linux): add
//! `desktop_windows.rs` / `desktop_linux.rs` implementing [`DesktopLayer`],
//! declare them in `widgets/mod.rs`, and return them from
//! [`platform_desktop_layer`]. Nothing else in the widget framework needs to
//! change: the manager already falls back to `Window` mode (with a UI note)
//! when [`DesktopLayer::availability`] says no or [`DesktopLayer::attach`]
//! fails, and calls [`DesktopLayer::detach`] before any mode change away from
//! `OnDesktop`.

use std::sync::Arc;

use serde::Serialize;
use tauri::WebviewWindow;

/// Whether "on desktop" can be used on this machine/session right now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeAvailability {
    pub available: bool,
    /// User-facing reason when unavailable (shown next to the mode picker).
    pub reason: Option<String>,
    /// User-facing informational caveat shown next to the mode picker even
    /// when the mode is available (for example, "on desktop" working like a
    /// normal window on Wayland). Distinct from `reason`: this is never an
    /// error and never causes a fallback to another mode.
    pub note: Option<String>,
}

impl ModeAvailability {
    /// For the platform implementations (6-15 / 6-16).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn available() -> Self {
        Self {
            available: true,
            reason: None,
            note: None,
        }
    }

    /// Available, but with an informational caveat (8-8): the mode still
    /// works and is not shown as an error, it just cannot do everything it
    /// does elsewhere.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn available_with_note(note: impl Into<String>) -> Self {
        Self {
            available: true,
            reason: None,
            note: Some(note.into()),
        }
    }

    // Windows (6-15) is always available; Linux (6-16/8-8) never reports
    // unavailable either (X11 works, Wayland gets a note instead) - only the
    // as-yet-unimplemented platforms fall back to this.
    #[cfg_attr(any(windows, target_os = "linux"), allow(dead_code))]
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            available: false,
            reason: Some(reason.into()),
            note: None,
        }
    }
}

/// Keeps a widget window below all application windows.
pub trait DesktopLayer: Send + Sync {
    fn availability(&self) -> ModeAvailability;
    /// Puts `window` into the bottom layer. `Err` is shown to the user and
    /// the widget falls back to `Window` mode.
    fn attach(&self, window: &WebviewWindow) -> Result<(), String>;
    /// Restores normal stacking. Called before switching to another mode or
    /// closing; must be a no-op when not attached.
    fn detach(&self, window: &WebviewWindow) -> Result<(), String>;
}

/// Placeholder until the platform implementation lands.
#[cfg_attr(any(windows, target_os = "linux"), allow(dead_code))]
pub struct UnavailableDesktopLayer {
    reason: &'static str,
}

#[cfg_attr(any(windows, target_os = "linux"), allow(dead_code))]
impl UnavailableDesktopLayer {
    pub const NOT_YET: &'static str = "On desktop mode is not available on this platform yet";

    pub fn new(reason: &'static str) -> Self {
        Self { reason }
    }
}

impl DesktopLayer for UnavailableDesktopLayer {
    fn availability(&self) -> ModeAvailability {
        ModeAvailability::unavailable(self.reason)
    }

    fn attach(&self, _window: &WebviewWindow) -> Result<(), String> {
        Err(self.reason.to_string())
    }

    fn detach(&self, _window: &WebviewWindow) -> Result<(), String> {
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
            UnavailableDesktopLayer::NOT_YET,
        ))
    }
}
