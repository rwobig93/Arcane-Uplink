//! Pure mapping from GeoClue2 / D-Bus errors to [`LocationError`]. Kept
//! free of `zbus` types so it compiles and is tested on every OS.

use super::{LocationError, FIX_TIMEOUT};

/// GeoClue2 `GClueAccuracyLevel::CITY` - enough for map arcs from home and
/// the least intrusive level that still gives a usable point.
pub(super) const ACCURACY_CITY: u32 = 4;

/// Identifier GeoClue (and the desktop's location agent) shows and checks
/// against its per-app configuration. Matches the Tauri bundle's
/// `.desktop` file stem (the main binary name).
pub(super) const DESKTOP_ID: &str = "uplink-ui";

/// Maps a D-Bus error name and message from any GeoClue call.
pub(super) fn from_dbus_error(name: &str, message: &str) -> LocationError {
    match name {
        "org.freedesktop.DBus.Error.ServiceUnknown"
        | "org.freedesktop.DBus.Error.NameHasNoOwner"
        | "org.freedesktop.DBus.Error.UnknownObject"
        | "org.freedesktop.DBus.Error.UnknownInterface"
        | "org.freedesktop.DBus.Error.UnknownMethod"
        | "org.freedesktop.DBus.Error.Spawn.ServiceNotFound" => LocationError::Unsupported {
            detail: "GeoClue2 is not installed or not running on this system.".into(),
        },
        // GeoClue reports a desktop-wide "location services off" switch
        // (e.g. GNOME's agent) as AccessDenied "Geolocation disabled for
        // UID ..."; any other AccessDenied is a per-app refusal.
        "org.freedesktop.DBus.Error.AccessDenied" => {
            if message.to_ascii_lowercase().contains("disabled") {
                LocationError::services_off()
            } else {
                LocationError::permission_denied()
            }
        }
        "org.freedesktop.DBus.Error.NoReply" | "org.freedesktop.DBus.Error.Timeout" => {
            LocationError::timeout(FIX_TIMEOUT)
        }
        other => LocationError::failed(format!("GeoClue error {other}: {}", message.trim())),
    }
}

/// Failure to reach the system bus at all.
pub(super) fn no_system_bus(detail: &str) -> LocationError {
    LocationError::Unsupported {
        detail: format!("Could not connect to the D-Bus system bus for GeoClue2 ({detail})."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geolocation::error::Platform;

    #[test]
    fn missing_service_is_unsupported() {
        for name in [
            "org.freedesktop.DBus.Error.ServiceUnknown",
            "org.freedesktop.DBus.Error.NameHasNoOwner",
            "org.freedesktop.DBus.Error.Spawn.ServiceNotFound",
        ] {
            assert!(
                matches!(from_dbus_error(name, ""), LocationError::Unsupported { .. }),
                "{name}"
            );
        }
        assert!(matches!(
            no_system_bus("x"),
            LocationError::Unsupported { .. }
        ));
    }

    #[test]
    fn access_denied_splits_services_off_from_app_denial() {
        assert_eq!(
            from_dbus_error(
                "org.freedesktop.DBus.Error.AccessDenied",
                "Geolocation disabled for UID 1000"
            ),
            LocationError::ServicesOff {
                platform: Platform::current()
            }
        );
        assert_eq!(
            from_dbus_error(
                "org.freedesktop.DBus.Error.AccessDenied",
                "'uplink-ui' disallowed, no agent for UID 1000"
            ),
            LocationError::PermissionDenied {
                platform: Platform::current()
            }
        );
    }

    #[test]
    fn no_reply_is_timeout() {
        assert_eq!(
            from_dbus_error("org.freedesktop.DBus.Error.NoReply", ""),
            LocationError::Timeout {
                seconds: FIX_TIMEOUT.as_secs()
            }
        );
    }

    #[test]
    fn other_errors_keep_their_detail() {
        assert_eq!(
            from_dbus_error("org.freedesktop.GeoClue2.Error.Foo", " bar "),
            LocationError::Failed {
                detail: "GeoClue error org.freedesktop.GeoClue2.Error.Foo: bar".into()
            }
        );
    }
}
