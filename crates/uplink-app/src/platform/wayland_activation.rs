//! Brings a window that is already open to the front on native Wayland.
//!
//! A Wayland client cannot raise its own window; the compositor does it for a client that shows
//! an activation token, which the desktop hands out with a click on a tray icon. winit takes such
//! a token only while it creates a window, so the request for an open one is sent here, on
//! winit's own connection.

use iced::window::Window;

/// Proof from the desktop that the user asked for a window. It belongs to the click it came with
/// and is worthless soon after.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivationToken(String);

impl ActivationToken {
    /// `None` for text that cannot be a token. The Wayland library panics on a NUL.
    pub fn new(token: String) -> Option<Self> {
        (!token.is_empty() && !token.contains('\0')).then_some(Self(token))
    }

    /// The token the desktop sent with the tray event being handled. Only has one inside the
    /// tray's own event handler.
    ///
    /// There is no point in waiting for a late one: the tray handles D-Bus messages on a single
    /// thread, so none can arrive while its handler runs. Plasma sends the token first.
    pub fn of_tray_event() -> Option<Self> {
        #[cfg(target_os = "linux")]
        return ksni::current_xdg_activation_token().and_then(Self::new);
        #[cfg(not(target_os = "linux"))]
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ActivationError {
    #[error("the window is not a native Wayland window")]
    NotWayland,
    #[cfg(target_os = "linux")]
    #[error("the compositor does not offer window activation: {0}")]
    Unsupported(String),
    #[cfg(target_os = "linux")]
    #[error("the Wayland connection failed: {0}")]
    Connection(String),
}

/// Asks the compositor to raise and focus `window`. `Ok` means the request was sent; the
/// compositor does not answer it.
///
/// Waits for one round trip to the compositor. Call it from `iced::window::run`, which runs on
/// the UI thread and keeps the window alive meanwhile.
#[cfg(target_os = "linux")]
pub fn activate(window: &dyn Window, token: &ActivationToken) -> Result<(), ActivationError> {
    linux::activate(window, token)
}

#[cfg(not(target_os = "linux"))]
pub fn activate(_window: &dyn Window, _token: &ActivationToken) -> Result<(), ActivationError> {
    Err(ActivationError::NotWayland)
}

#[cfg(target_os = "linux")]
mod linux {
    use iced::window::raw_window_handle::{RawDisplayHandle, RawWindowHandle};
    use iced::window::Window;
    use wayland_client::backend::{Backend, ObjectId};
    use wayland_client::globals::{registry_queue_init, GlobalListContents};
    use wayland_client::protocol::wl_registry::{self, WlRegistry};
    use wayland_client::protocol::wl_surface::WlSurface;
    use wayland_client::{delegate_noop, Connection, Dispatch, Proxy, QueueHandle};
    use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;

    use super::{ActivationError, ActivationToken};

    /// Receives the events of the objects made for one request, none of which matter.
    struct Client;

    impl Dispatch<WlRegistry, GlobalListContents> for Client {
        fn event(
            _: &mut Self,
            _: &WlRegistry,
            _: wl_registry::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    delegate_noop!(Client: ignore XdgActivationV1);

    pub(super) fn activate(
        window: &dyn Window,
        token: &ActivationToken,
    ) -> Result<(), ActivationError> {
        let (Ok(surface), Ok(display)) = (window.window_handle(), window.display_handle()) else {
            return Err(ActivationError::NotWayland);
        };
        let (RawWindowHandle::Wayland(surface), RawDisplayHandle::Wayland(display)) =
            (surface.as_raw(), display.as_raw())
        else {
            return Err(ActivationError::NotWayland);
        };

        // SAFETY: the pointer is the live `wl_display` of the event loop, which outlives the
        // borrowed `window`. The backend does not own it, and everything made from it is dropped
        // before this function returns. The backend has an event queue of its own: reading the
        // socket also stores winit's events, but only winit dispatches them.
        let backend = unsafe { Backend::from_foreign_display(display.display.as_ptr().cast()) };
        let connection = Connection::from_backend(backend);
        let (globals, queue) = registry_queue_init::<Client>(&connection)
            .map_err(|error| ActivationError::Connection(error.to_string()))?;
        let activation: XdgActivationV1 = globals
            .bind(&queue.handle(), 1..=1, ())
            .map_err(|error| ActivationError::Unsupported(error.to_string()))?;

        // SAFETY: the pointer is the live `wl_surface` of the borrowed `window`. It is only named
        // in a request here, and dropping the resulting proxy does not destroy the surface.
        let surface =
            unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.surface.as_ptr().cast()) }
                .and_then(|id| WlSurface::from_id(&connection, id))
                .map_err(|error| ActivationError::Connection(error.to_string()))?;

        activation.activate(token.0.clone(), &surface);
        activation.destroy();
        globals.destroy();
        connection
            .flush()
            .map_err(|error| ActivationError::Connection(error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_that_cannot_be_a_token_is_refused() {
        assert!(ActivationToken::new(String::new()).is_none());
        assert!(ActivationToken::new("a\0b".to_owned()).is_none());
        assert_eq!(
            ActivationToken::new("kwin-1".to_owned()),
            Some(ActivationToken("kwin-1".to_owned()))
        );
    }

    #[test]
    fn there_is_no_token_outside_a_tray_event() {
        assert_eq!(ActivationToken::of_tray_event(), None);
    }
}
