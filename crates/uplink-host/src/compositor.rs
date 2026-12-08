//! Whether a desktop compositor blends window transparency, and on X11 a watch for one starting
//! or stopping while the app runs.
//!
//! - Every Wayland compositor composites, including a session the app joined through XWayland.
//! - On X11, EWMH requires a compositing manager to own the selection `_NET_WM_CM_S<n>` for
//!   screen `n`; without an owner, per-pixel alpha is ignored and transparent pixels show black.
//! - The watch polls that selection's owner. Compositors differ in how they give it up (some
//!   destroy the owner window, some only clear the owner), and only the XFixes extension reports
//!   every case as an event; polling sees them all with the core protocol.
//!
//! Each probe and the watch open their own connection; the toolkit's connection is not reachable
//! from here.

use std::time::Duration;

/// How often the watch asks the X server for the selection owner.
pub const WATCH_INTERVAL: Duration = Duration::from_secs(1);

/// Whether transparent window pixels reach the desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Compositing {
    Composited,
    NotComposited,
    /// Not a Linux session, or the X server could not be asked.
    Unknown,
}

impl Compositing {
    /// Asks the session once. Other platforms and failed X11 queries give [`Compositing::Unknown`].
    pub fn detect() -> Self {
        #[cfg(target_os = "linux")]
        {
            if crate::widgets::desktop_linux::wayland_session() {
                return Self::Composited;
            }
            x11::detect()
        }
        #[cfg(not(target_os = "linux"))]
        {
            Self::Unknown
        }
    }

    /// Classifies a probe: a Wayland session always composites; on X11 the manager selection
    /// atom (0 when it was never interned) must exist and have an owner window.
    pub fn classify(wayland: bool, atom: u32, owner: u32) -> Self {
        if wayland {
            Self::Composited
        } else if atom == 0 || owner == 0 {
            Self::NotComposited
        } else {
            Self::Composited
        }
    }

    /// State for a selection owner read by the watch (0 when nobody owns it).
    pub fn watch_event(owner: u32) -> Self {
        if owner == 0 {
            Self::NotComposited
        } else {
            Self::Composited
        }
    }
}

/// Name of the compositing manager selection for an X screen.
pub fn manager_selection(screen: usize) -> String {
    format!("_NET_WM_CM_S{screen}")
}

/// Follows the X11 compositing manager selection on a background thread.
#[derive(Debug, Default)]
pub struct CompositorWatch {
    last: Option<Compositing>,
}

impl CompositorWatch {
    /// Starts a thread that reports the current state, then every change, to `report` until it
    /// returns `false`. A connection error ends the thread without a report, so the receiver
    /// keeps its last known state. Returns `false` when there is nothing to watch (not Linux, or
    /// a Wayland session) or the thread could not start.
    ///
    /// The thread is not joined; it is a plain thread rather than a runtime task so that it
    /// never holds up the runtime shutdown at exit.
    pub fn start(report: impl FnMut(Compositing) -> bool + Send + 'static) -> bool {
        #[cfg(target_os = "linux")]
        {
            if crate::widgets::desktop_linux::wayland_session() {
                return false;
            }
            std::thread::Builder::new()
                .name("uplink-compositor-watch".into())
                .spawn(move || {
                    if let Err(error) = x11::watch(report) {
                        tracing::debug!(%error, "compositor watch ended");
                    }
                })
                .is_ok()
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = report;
            false
        }
    }

    /// The state to report for a poll of `owner`: the first poll always, later ones only when
    /// the state changed.
    pub fn observe(&mut self, owner: u32) -> Option<Compositing> {
        let state = Compositing::watch_event(owner);
        (self.last.replace(state) != Some(state)).then_some(state)
    }
}

#[cfg(target_os = "linux")]
mod x11 {
    use x11rb::protocol::xproto::ConnectionExt as _;

    use super::{manager_selection, Compositing, CompositorWatch, WATCH_INTERVAL};

    fn text(error: impl std::fmt::Display) -> String {
        error.to_string()
    }

    pub(super) fn detect() -> Compositing {
        let probe = || -> Result<Compositing, String> {
            let (conn, screen) = x11rb::connect(None).map_err(text)?;
            let name = manager_selection(screen);
            let atom = conn
                .intern_atom(true, name.as_bytes())
                .map_err(text)?
                .reply()
                .map_err(text)?
                .atom;
            if atom == 0 {
                return Ok(Compositing::classify(false, 0, 0));
            }
            let owner = conn
                .get_selection_owner(atom)
                .map_err(text)?
                .reply()
                .map_err(text)?
                .owner;
            Ok(Compositing::classify(false, atom, owner))
        };
        probe().unwrap_or_else(|error| {
            tracing::debug!(%error, "compositor probe failed");
            Compositing::Unknown
        })
    }

    pub(super) fn watch(mut report: impl FnMut(Compositing) -> bool) -> Result<(), String> {
        let (conn, screen) = x11rb::connect(None).map_err(text)?;
        // Interned even if no compositor ever ran, so a later one is still seen.
        let atom = conn
            .intern_atom(false, manager_selection(screen).as_bytes())
            .map_err(text)?
            .reply()
            .map_err(text)?
            .atom;
        let mut watch = CompositorWatch::default();
        loop {
            let owner = conn
                .get_selection_owner(atom)
                .map_err(text)?
                .reply()
                .map_err(text)?
                .owner;
            if let Some(state) = watch.observe(owner) {
                if !report(state) {
                    return Ok(());
                }
            }
            std::thread::sleep(WATCH_INTERVAL);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wayland_always_composites() {
        assert_eq!(Compositing::classify(true, 0, 0), Compositing::Composited);
        assert_eq!(Compositing::classify(true, 42, 0), Compositing::Composited);
    }

    #[test]
    fn x11_composites_only_while_the_selection_has_an_owner() {
        assert_eq!(
            Compositing::classify(false, 42, 0x0120_0001),
            Compositing::Composited
        );
        assert_eq!(
            Compositing::classify(false, 42, 0),
            Compositing::NotComposited
        );
    }

    #[test]
    fn a_selection_never_interned_means_no_compositor() {
        assert_eq!(
            Compositing::classify(false, 0, 0),
            Compositing::NotComposited
        );
    }

    #[test]
    fn owners_map_to_compositing_state() {
        assert_eq!(Compositing::watch_event(0), Compositing::NotComposited);
        assert_eq!(
            Compositing::watch_event(0x0040_0007),
            Compositing::Composited
        );
    }

    #[test]
    fn the_watch_reports_the_first_state_and_then_only_changes() {
        let mut watch = CompositorWatch::default();
        assert_eq!(watch.observe(0), Some(Compositing::NotComposited));
        assert_eq!(watch.observe(0), None);
        assert_eq!(watch.observe(7), Some(Compositing::Composited));
        assert_eq!(watch.observe(9), None, "a new owner is still a compositor");
        assert_eq!(watch.observe(0), Some(Compositing::NotComposited));
        assert_eq!(watch.observe(7), Some(Compositing::Composited));
    }

    #[test]
    fn the_selection_name_carries_the_screen_number() {
        assert_eq!(manager_selection(0), "_NET_WM_CM_S0");
        assert_eq!(manager_selection(1), "_NET_WM_CM_S1");
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn other_platforms_neither_detect_nor_watch() {
        assert_eq!(Compositing::detect(), Compositing::Unknown);
        assert!(!CompositorWatch::start(|_| true));
    }
}
