//! "On desktop" widget layer for Linux (item 6-16, Wayland behaviour 8-8).
//!
//! - **X11:** keeps the widget below every application window with
//!   `_NET_WM_STATE_BELOW` (GTK's `set_keep_below`), and also sets
//!   skip-taskbar and skip-pager so it behaves like a desktop decoration
//!   rather than a normal window. All GTK calls run on the main thread via
//!   [`WebviewWindow::run_on_main_thread`], per GTK's single-threaded rule.
//! - **Wayland:** the core protocol gives clients no way to control stacking
//!   order at all, so "below every application window" cannot be done here.
//!   Rather than reporting the mode unavailable (a widget shown as a normal
//!   window is still perfectly usable), it reports available with an
//!   informational note shown next to the mode picker, and `attach` is a
//!   no-op that succeeds: the widget simply stays a normal application
//!   window, exactly as `Window` mode. The user must not be misled into
//!   thinking below-all is active, so nothing here pretends to apply it
//!   (skip-taskbar/skip-pager are X11-only hints and are deliberately not
//!   set on Wayland, since that would make the window behave differently
//!   from a normal window without actually achieving below-all). The wlr
//!   layer-shell protocol's "bottom" layer can do real below-all stacking on
//!   KDE and wlroots compositors (Sway, Hyprland) via `gtk-layer-shell`, but
//!   GNOME/Mutter does not support layer-shell at all - this is left as a
//!   documented possible follow-up, not implemented here.
//!
//! The session type (X11 vs Wayland, including XWayland) is detected once,
//! on the main thread, when [`layer`] is built during app setup: preferring
//! the GDK display backend, falling back to `WAYLAND_DISPLAY` /
//! `XDG_SESSION_TYPE` when no display is available yet. An XWayland app gets
//! an X11 `GdkDisplay`, so it is treated as X11 (keep-below still works).

use std::sync::Arc;

use gtk::prelude::*;
use tauri::WebviewWindow;

use super::desktop::{DesktopLayer, ModeAvailability};

/// Shown next to the mode picker on Wayland: not an error, since the mode is
/// still available and usable - it just cannot do everything it does on X11.
const WAYLAND_NOTE: &str = "Wayland does not let apps place a window below every application, \
so on this session \"on desktop\" behaves like a normal window instead of staying below everything";

/// How the current graphical session talks to the compositor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionType {
    X11,
    Wayland,
}

impl SessionType {
    /// Detects the session using the GDK display backend, falling back to
    /// the session environment variables when no display is available (for
    /// example, very early in a headless test process). Must run on the main
    /// thread: it may touch GDK.
    fn detect() -> Self {
        if let Some(display) = gtk::gdk::Display::default() {
            let backend = display.type_().name();
            if backend.contains("Wayland") {
                return SessionType::Wayland;
            }
            if backend.contains("X11") {
                return SessionType::X11;
            }
        }
        Self::from_env(
            std::env::var("WAYLAND_DISPLAY").ok().as_deref(),
            std::env::var("XDG_SESSION_TYPE").ok().as_deref(),
        )
    }

    /// Pure fallback used when no GDK display is available yet, and unit
    /// tested directly. A non-empty `WAYLAND_DISPLAY` means the session is
    /// native Wayland (an XWayland app would have already matched an X11
    /// `GdkDisplay` above, never reaching this fallback with Wayland-shaped
    /// input from that app); otherwise `XDG_SESSION_TYPE` decides, defaulting
    /// to X11 when neither variable is set.
    fn from_env(wayland_display: Option<&str>, session_type: Option<&str>) -> Self {
        if wayland_display.is_some_and(|value| !value.is_empty()) {
            return SessionType::Wayland;
        }
        match session_type.map(str::to_ascii_lowercase).as_deref() {
            Some("wayland") => SessionType::Wayland,
            _ => SessionType::X11,
        }
    }
}

/// Keep-below implementation of [`DesktopLayer`] on X11; on Wayland it
/// reports available with [`WAYLAND_NOTE`] and `attach` is a no-op (see the
/// module docs). The session type is detected once, on the main thread, when
/// this is constructed (see [`layer`]).
pub struct X11DesktopLayer {
    session: SessionType,
}

impl DesktopLayer for X11DesktopLayer {
    fn availability(&self) -> ModeAvailability {
        match self.session {
            SessionType::X11 => ModeAvailability::available(),
            SessionType::Wayland => ModeAvailability::available_with_note(WAYLAND_NOTE),
        }
    }

    fn attach(&self, window: &WebviewWindow) -> Result<(), String> {
        if self.session == SessionType::Wayland {
            // No stacking control on Wayland: leave the window exactly as a
            // normal application window rather than applying hints that
            // would not actually put it below everything.
            return Ok(());
        }
        run_on_gtk_window(window, |gtk_window| {
            gtk_window.set_keep_below(true);
            gtk_window.set_skip_taskbar_hint(true);
            gtk_window.set_skip_pager_hint(true);
        })
    }

    fn detach(&self, window: &WebviewWindow) -> Result<(), String> {
        run_on_gtk_window(window, |gtk_window| {
            gtk_window.set_keep_below(false);
            gtk_window.set_skip_taskbar_hint(false);
            gtk_window.set_skip_pager_hint(false);
        })
    }
}

/// Runs `f` with the window's `gtk::ApplicationWindow` on the main thread.
/// Silently does nothing if the native window is already gone (matches the
/// `detach` "no-op when not attached" contract).
fn run_on_gtk_window(
    window: &WebviewWindow,
    f: impl FnOnce(&gtk::ApplicationWindow) + Send + 'static,
) -> Result<(), String> {
    // A separate owned clone for the closure: `window` itself stays borrowed
    // as the `run_on_main_thread` receiver for the duration of the call.
    let target = window.clone();
    window
        .run_on_main_thread(move || {
            if let Ok(gtk_window) = target.gtk_window() {
                f(&gtk_window);
            }
        })
        .map_err(|err| format!("could not reach the UI thread: {err}"))
}

/// The desktop layer for this session.
pub fn layer() -> Arc<dyn DesktopLayer> {
    Arc::new(X11DesktopLayer {
        session: SessionType::detect(),
    })
}

#[cfg(test)]
mod tests {
    use super::{DesktopLayer, SessionType, X11DesktopLayer, WAYLAND_NOTE};

    #[test]
    fn wayland_reports_available_with_a_note_not_unavailable() {
        let layer = X11DesktopLayer {
            session: SessionType::Wayland,
        };
        let availability = layer.availability();
        assert!(availability.available);
        assert!(availability.reason.is_none());
        assert_eq!(availability.note.as_deref(), Some(WAYLAND_NOTE));
    }

    #[test]
    fn x11_reports_available_with_no_note() {
        let layer = X11DesktopLayer {
            session: SessionType::X11,
        };
        let availability = layer.availability();
        assert!(availability.available);
        assert!(availability.reason.is_none());
        assert!(availability.note.is_none());
    }

    #[test]
    fn wayland_display_wins_over_session_type() {
        assert_eq!(
            SessionType::from_env(Some("wayland-0"), Some("x11")),
            SessionType::Wayland
        );
    }

    #[test]
    fn empty_wayland_display_falls_through_to_session_type() {
        assert_eq!(
            SessionType::from_env(Some(""), Some("wayland")),
            SessionType::Wayland
        );
        assert_eq!(
            SessionType::from_env(Some(""), Some("x11")),
            SessionType::X11
        );
    }

    #[test]
    fn session_type_is_case_insensitive() {
        assert_eq!(
            SessionType::from_env(None, Some("Wayland")),
            SessionType::Wayland
        );
    }

    #[test]
    fn defaults_to_x11_when_nothing_is_set() {
        assert_eq!(SessionType::from_env(None, None), SessionType::X11);
    }

    #[test]
    fn xwayland_session_type_alone_is_not_wayland() {
        // XDG_SESSION_TYPE can be "x11" under XWayland; without
        // WAYLAND_DISPLAY set this must resolve to X11, not Wayland.
        assert_eq!(SessionType::from_env(None, Some("x11")), SessionType::X11);
    }
}
