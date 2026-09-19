//! Native OS geolocation for the Settings "Use current location" action
//! (item 6-3).
//!
//! The WebView's `navigator.geolocation` cannot work here: wry installs no
//! WebView2 `PermissionRequested` handler (the request hangs until it times
//! out) and WebKitGTK denies it automatically. `@tauri-apps/plugin-geolocation`
//! is mobile-only. So the position comes straight from the OS:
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
//! Every failure is a typed [`LocationError`] so the frontend can show a
//! specific, actionable message (see
//! `ui/src/features/network/lib/geolocation.ts`).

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

use std::time::Duration;

pub use error::LocationError;
pub use position::Position;

/// How long the OS gets to produce a fix once access is granted.
pub(crate) const FIX_TIMEOUT: Duration = Duration::from_secs(15);

/// Upper bound for the access request itself. Longer than [`FIX_TIMEOUT`]
/// because the OS may be showing the user a consent prompt.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const ACCESS_TIMEOUT: Duration = Duration::from_secs(60);

/// Resolves the device's current position via the native OS location
/// service. Fails with a typed [`LocationError`] (permission denied,
/// location services off, timeout, unsupported, or other failure).
#[tauri::command]
pub async fn current_location(app: tauri::AppHandle) -> Result<Position, LocationError> {
    DeviceLocator::new(app).locate().await
}

/// Platform-selected locator: one type, one `locate` method, with the
/// backend chosen at compile time.
pub struct DeviceLocator {
    #[cfg_attr(not(windows), allow(dead_code))]
    app: tauri::AppHandle,
}

impl DeviceLocator {
    pub fn new(app: tauri::AppHandle) -> Self {
        Self { app }
    }

    pub async fn locate(&self) -> Result<Position, LocationError> {
        #[cfg(windows)]
        {
            winrt::WindowsLocator::new(self.app.clone()).locate().await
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
