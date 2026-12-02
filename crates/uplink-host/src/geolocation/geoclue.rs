//! Linux backend: GeoClue2 over the D-Bus system bus.
//!
//! Flow: `Manager.GetClient()` -> set `DesktopId` and
//! `RequestedAccuracyLevel` -> `Client.Start()` -> wait until the client's
//! `Location` property points at a location object -> read it ->
//! `Client.Stop()`. The client is owned by our bus connection, so GeoClue
//! frees it when the connection drops at the end of [`GeoClueLocator::locate`].

use std::time::Duration;

use zbus::proxy::CacheProperties;
use zbus::zvariant::OwnedObjectPath;
use zbus::{Connection, DBusError};

use super::geoclue_status as status;
use super::{LocationError, Position, FIX_TIMEOUT};

/// How often to re-read the client's `Location` property while waiting.
const POLL_INTERVAL: Duration = Duration::from_millis(250);

#[zbus::proxy(
    interface = "org.freedesktop.GeoClue2.Manager",
    default_service = "org.freedesktop.GeoClue2",
    default_path = "/org/freedesktop/GeoClue2/Manager"
)]
trait Manager {
    fn get_client(&self) -> zbus::Result<OwnedObjectPath>;
}

#[zbus::proxy(
    interface = "org.freedesktop.GeoClue2.Client",
    default_service = "org.freedesktop.GeoClue2"
)]
trait Client {
    fn start(&self) -> zbus::Result<()>;
    fn stop(&self) -> zbus::Result<()>;

    #[zbus(property)]
    fn location(&self) -> zbus::Result<OwnedObjectPath>;
    #[zbus(property)]
    fn set_desktop_id(&self, id: &str) -> zbus::Result<()>;
    #[zbus(property)]
    fn set_requested_accuracy_level(&self, level: u32) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "org.freedesktop.GeoClue2.Location",
    default_service = "org.freedesktop.GeoClue2"
)]
trait Location {
    #[zbus(property)]
    fn latitude(&self) -> zbus::Result<f64>;
    #[zbus(property)]
    fn longitude(&self) -> zbus::Result<f64>;
    #[zbus(property)]
    fn accuracy(&self) -> zbus::Result<f64>;
}

pub struct GeoClueLocator;

impl GeoClueLocator {
    pub fn new() -> Self {
        Self
    }

    pub async fn locate(&self) -> Result<Position, LocationError> {
        let connection = Connection::system()
            .await
            .map_err(|e| status::no_system_bus(&e.to_string()))?;
        let manager = ManagerProxy::new(&connection).await.map_err(map_zbus)?;
        let client_path = manager.get_client().await.map_err(map_zbus)?;
        let client = ClientProxy::builder(&connection)
            .path(client_path)
            .map_err(map_zbus)?
            .cache_properties(CacheProperties::No)
            .build()
            .await
            .map_err(map_zbus)?;

        client
            .set_desktop_id(status::DESKTOP_ID)
            .await
            .map_err(map_zbus)?;
        client
            .set_requested_accuracy_level(status::ACCURACY_CITY)
            .await
            .map_err(map_zbus)?;
        client.start().await.map_err(map_zbus)?;

        let result = match tokio::time::timeout(FIX_TIMEOUT, wait_for_location(&client)).await {
            Ok(Ok(path)) => read_location(&connection, path).await,
            Ok(Err(e)) => Err(e),
            Err(_) => Err(LocationError::timeout(FIX_TIMEOUT)),
        };
        // Best effort: the client is released with the connection anyway.
        let _ = client.stop().await;
        result
    }
}

impl Default for GeoClueLocator {
    fn default() -> Self {
        Self::new()
    }
}

/// Polls `Location` until GeoClue publishes a fix (it stays `/` until then).
async fn wait_for_location(client: &ClientProxy<'_>) -> Result<OwnedObjectPath, LocationError> {
    loop {
        let path = client.location().await.map_err(map_zbus)?;
        if path.as_str() != "/" {
            return Ok(path);
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

async fn read_location(
    connection: &Connection,
    path: OwnedObjectPath,
) -> Result<Position, LocationError> {
    let location = LocationProxy::builder(connection)
        .path(path)
        .map_err(map_zbus)?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(map_zbus)?;
    let lat = location.latitude().await.map_err(map_zbus)?;
    let lon = location.longitude().await.map_err(map_zbus)?;
    // Accuracy is informational; a missing value must not fail the fix.
    let accuracy = location.accuracy().await.unwrap_or(f64::NAN);
    Position::from_raw(lat, lon, accuracy)
}

fn map_zbus(error: zbus::Error) -> LocationError {
    match &error {
        zbus::Error::MethodError(name, message, _) => {
            status::from_dbus_error(name.as_str(), message.as_deref().unwrap_or(""))
        }
        zbus::Error::FDO(fdo) => {
            status::from_dbus_error(fdo.name().as_str(), fdo.description().unwrap_or(""))
        }
        other => LocationError::failed(format!("GeoClue D-Bus error: {other}")),
    }
}
