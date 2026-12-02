//! Windows backend: WinRT `Windows.Devices.Geolocation.Geolocator`.

use std::sync::Arc;

use tokio::sync::oneshot;
use windows::core::Error as WinError;
use windows::Devices::Geolocation::{
    GeolocationAccessStatus, Geolocator, Geoposition, PositionAccuracy,
};
use windows::Foundation::TimeSpan;

use super::windows_status::{self as status, Outcome};
use super::{LocationError, Position, UiThread, ACCESS_TIMEOUT, FIX_TIMEOUT};

/// Accept a cached fix up to this old - a home location does not move.
const MAX_FIX_AGE_SECS: i64 = 60;

/// Grace on top of the OS-side timeout before giving up locally.
const LOCAL_TIMEOUT_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

pub struct WindowsLocator {
    ui_thread: Option<Arc<dyn UiThread>>,
}

impl WindowsLocator {
    pub fn new(ui_thread: Option<Arc<dyn UiThread>>) -> Self {
        Self { ui_thread }
    }

    pub async fn locate(&self) -> Result<Position, LocationError> {
        let access = self.request_access().await?;
        self.check(status::from_access_status(access.0))?;

        let locator = Geolocator::new().map_err(|e| self.hresult_error(&e))?;
        locator
            .SetDesiredAccuracy(PositionAccuracy::Default)
            .map_err(|e| self.hresult_error(&e))?;
        let position_status = locator
            .LocationStatus()
            .map_err(|e| self.hresult_error(&e))?;
        self.check(status::from_position_status(position_status.0))?;

        let fix = self.fix(&locator).await?;
        let coordinate = fix.Coordinate().map_err(|e| self.hresult_error(&e))?;
        let point = coordinate
            .Point()
            .and_then(|p| p.Position())
            .map_err(|e| self.hresult_error(&e))?;
        // Accuracy is informational; a missing value must not fail the fix.
        let accuracy = coordinate.Accuracy().unwrap_or(f64::NAN);
        Position::from_raw(point.Latitude, point.Longitude, accuracy)
    }

    /// `RequestAccessAsync` should be started on the UI thread; the returned
    /// operation is agile, so it is awaited here without blocking the UI.
    async fn request_access(&self) -> Result<GeolocationAccessStatus, LocationError> {
        let op = match &self.ui_thread {
            Some(ui_thread) => {
                let (tx, rx) = oneshot::channel();
                ui_thread
                    .run(Box::new(move || {
                        let _ = tx.send(Geolocator::RequestAccessAsync());
                    }))
                    .map_err(|e| {
                        LocationError::failed(format!("could not reach the UI thread: {e}"))
                    })?;
                rx.await
                    .map_err(|_| {
                        LocationError::failed("the UI thread dropped the location request")
                    })?
                    .map_err(|e| self.hresult_error(&e))?
            }
            None => Geolocator::RequestAccessAsync().map_err(|e| self.hresult_error(&e))?,
        };

        match tokio::time::timeout(ACCESS_TIMEOUT, op.clone()).await {
            Ok(result) => result.map_err(|e| self.hresult_error(&e)),
            Err(_) => {
                let _ = op.Cancel();
                Err(LocationError::timeout(ACCESS_TIMEOUT))
            }
        }
    }

    async fn fix(&self, locator: &Geolocator) -> Result<Geoposition, LocationError> {
        let op = locator
            .GetGeopositionAsyncWithAgeAndTimeout(
                ticks(MAX_FIX_AGE_SECS),
                ticks(FIX_TIMEOUT.as_secs() as i64),
            )
            .map_err(|e| self.hresult_error(&e))?;
        match tokio::time::timeout(FIX_TIMEOUT + LOCAL_TIMEOUT_GRACE, op.clone()).await {
            Ok(result) => result.map_err(|e| self.hresult_error(&e)),
            Err(_) => {
                let _ = op.Cancel();
                Err(LocationError::timeout(FIX_TIMEOUT))
            }
        }
    }

    fn check(&self, outcome: Outcome) -> Result<(), LocationError> {
        match outcome {
            Outcome::Proceed => Ok(()),
            blocked => Err(status::resolve(blocked, machine_consent().as_deref())),
        }
    }

    fn hresult_error(&self, error: &WinError) -> LocationError {
        match status::from_hresult(error.code().0, &error.message()) {
            Outcome::Proceed => LocationError::failed(error),
            blocked => status::resolve(blocked, machine_consent().as_deref()),
        }
    }
}

/// WinRT `TimeSpan` is in 100 ns ticks.
fn ticks(seconds: i64) -> TimeSpan {
    TimeSpan {
        Duration: seconds * 10_000_000,
    }
}

/// Device-wide "Location services" consent (`Allow`/`Deny`), or `None` if
/// the key cannot be read.
fn machine_consent() -> Option<String> {
    windows_registry::LOCAL_MACHINE
        .open(status::MACHINE_CONSENT_KEY)
        .and_then(|key| key.get_string("Value"))
        .ok()
}
