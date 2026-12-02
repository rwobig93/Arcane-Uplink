//! Native OS geolocation for the "Use current location" action.
//!
//! The position comes straight from the OS:
//!
//! - Windows: WinRT `Windows.Devices.Geolocation.Geolocator` ([`winrt`]).
//! - Linux: GeoClue2 over the D-Bus system bus ([`geoclue`]).
//! - Anything else: [`LocationError::Unsupported`].
//!
//! There is deliberately no IP-geolocation fallback - this app never sends
//! anything to an external service to find the user. (The OS location
//! service itself may consult its own provider, e.g. Wi-Fi lookups; the UI
//! copy says so.)
//!
//! Every failure is a typed [`LocationError`] so the UI can show a specific,
//! actionable message.

mod error;
mod position;

#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
mod windows_status;
#[cfg(windows)]
mod winrt;

#[cfg(target_os = "linux")]
mod geoclue;
#[cfg(any(target_os = "linux", test))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod geoclue_status;

use std::sync::Arc;
use std::time::Duration;

pub use error::{LocationError, Platform};
pub use position::Position;

/// How long the OS gets to produce a fix once access is granted.
pub(crate) const FIX_TIMEOUT: Duration = Duration::from_secs(15);

/// Upper bound for the access request itself. Longer than [`FIX_TIMEOUT`]
/// because the OS may be showing the user a consent prompt.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const ACCESS_TIMEOUT: Duration = Duration::from_secs(60);

/// Runs a closure on the thread that owns the application's UI. Windows
/// shows its location consent prompt only for a request started there.
pub trait UiThread: Send + Sync + 'static {
    /// Queues `task` for the UI thread; `Err` when it cannot be reached.
    fn run(&self, task: Box<dyn FnOnce() + Send>) -> Result<(), String>;
}

/// Resolves the device's current position via the native OS location
/// service. Fails with a typed [`LocationError`] (permission denied,
/// location services off, timeout, unsupported, or other failure).
pub async fn current_location() -> Result<Position, LocationError> {
    DeviceLocator::default().locate().await
}

/// Platform-selected locator: one type, one `locate` method, with the
/// backend chosen at compile time.
#[derive(Default)]
pub struct DeviceLocator {
    #[cfg_attr(not(windows), allow(dead_code))]
    ui_thread: Option<Arc<dyn UiThread>>,
}

impl DeviceLocator {
    /// Starts the Windows access request on the UI thread so the consent
    /// prompt can appear; without it the request starts on the calling task.
    pub fn with_ui_thread(ui_thread: Arc<dyn UiThread>) -> Self {
        Self {
            ui_thread: Some(ui_thread),
        }
    }

    pub async fn locate(&self) -> Result<Position, LocationError> {
        #[cfg(windows)]
        {
            winrt::WindowsLocator::new(self.ui_thread.clone())
                .locate()
                .await
        }
        #[cfg(target_os = "linux")]
        {
            geoclue::GeoClueLocator::new().locate().await
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            Err(LocationError::Unsupported {
                detail: "Native location is only implemented for Windows and Linux.".into(),
            })
        }
    }
}
