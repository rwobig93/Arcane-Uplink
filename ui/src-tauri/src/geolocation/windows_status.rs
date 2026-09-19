//! Pure mapping from WinRT geolocation status codes and HRESULTs to
//! [`LocationError`]. Kept free of `windows` crate types so it compiles and
//! is tested on every OS.

use super::{LocationError, FIX_TIMEOUT};

/// `GeolocationAccessStatus` values.
pub(super) const ACCESS_UNSPECIFIED: i32 = 0;
pub(super) const ACCESS_ALLOWED: i32 = 1;
pub(super) const ACCESS_DENIED: i32 = 2;

/// `PositionStatus` values that block a fix.
pub(super) const POSITION_DISABLED: i32 = 3;
pub(super) const POSITION_NOT_AVAILABLE: i32 = 5;

/// HRESULTs seen from `Geolocator`.
pub(super) const E_ACCESSDENIED: i32 = 0x8007_0005_u32 as i32;
pub(super) const HR_SERVICE_DISABLED: i32 = 0x8007_0422_u32 as i32;
pub(super) const HR_TIMEOUT: i32 = 0x8007_05B4_u32 as i32;
pub(super) const HR_CANCELLED: i32 = 0x8007_04C7_u32 as i32;
pub(super) const E_ABORT: i32 = 0x8000_4004_u32 as i32;
pub(super) const REGDB_E_CLASSNOTREG: i32 = 0x8004_0154_u32 as i32;
pub(super) const E_NOTIMPL: i32 = 0x8000_4001_u32 as i32;

/// Registry key whose `Value` is `Deny` when the device-wide "Location
/// services" switch (Settings > Privacy & security > Location) is off.
pub(super) const MACHINE_CONSENT_KEY: &str =
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\location";

/// Intermediate verdict: some cases (denied / not available) need the
/// device-wide consent value to tell "services off" from "this app denied".
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Outcome {
    Proceed,
    Denied,
    NotAvailable,
    Error(LocationError),
}

pub(super) fn from_access_status(status: i32) -> Outcome {
    match status {
        ACCESS_ALLOWED => Outcome::Proceed,
        ACCESS_DENIED => Outcome::Denied,
        // Unspecified: no decision recorded yet; let the fix request decide
        // (a real denial then surfaces as E_ACCESSDENIED).
        ACCESS_UNSPECIFIED => Outcome::Proceed,
        other => Outcome::Error(LocationError::failed(format!(
            "unexpected Windows location access status {other}"
        ))),
    }
}

pub(super) fn from_position_status(status: i32) -> Outcome {
    match status {
        POSITION_DISABLED => Outcome::Denied,
        POSITION_NOT_AVAILABLE => Outcome::NotAvailable,
        // Ready, Initializing, NoData, NotInitialized: try for a fix.
        _ => Outcome::Proceed,
    }
}

pub(super) fn from_hresult(code: i32, message: &str) -> Outcome {
    match code {
        E_ACCESSDENIED => Outcome::Denied,
        HR_SERVICE_DISABLED => Outcome::Error(LocationError::services_off()),
        HR_TIMEOUT | HR_CANCELLED | E_ABORT => Outcome::Error(LocationError::timeout(FIX_TIMEOUT)),
        REGDB_E_CLASSNOTREG | E_NOTIMPL => Outcome::Error(LocationError::Unsupported {
            detail: "The Windows location API is not available on this system.".into(),
        }),
        other => Outcome::Error(LocationError::failed(format!(
            "Windows location error 0x{:08X}: {}",
            other as u32,
            message.trim()
        ))),
    }
}

/// Resolves a blocking [`Outcome`] into the final error, using the
/// device-wide consent value (`None` when unreadable).
pub(super) fn resolve(outcome: Outcome, machine_consent: Option<&str>) -> LocationError {
    let services_off = machine_consent.is_some_and(|v| v.eq_ignore_ascii_case("deny"));
    match outcome {
        Outcome::Error(error) => error,
        _ if services_off => LocationError::services_off(),
        Outcome::Denied => LocationError::permission_denied(),
        Outcome::NotAvailable => LocationError::Unsupported {
            detail: "Windows reports that location is not available on this device.".into(),
        },
        Outcome::Proceed => LocationError::failed("internal: resolve called on Proceed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geolocation::error::Platform;

    fn denied() -> LocationError {
        LocationError::PermissionDenied {
            platform: Platform::current(),
        }
    }
    fn off() -> LocationError {
        LocationError::ServicesOff {
            platform: Platform::current(),
        }
    }

    #[test]
    fn access_status_mapping() {
        assert_eq!(from_access_status(ACCESS_ALLOWED), Outcome::Proceed);
        assert_eq!(from_access_status(ACCESS_UNSPECIFIED), Outcome::Proceed);
        assert_eq!(from_access_status(ACCESS_DENIED), Outcome::Denied);
        assert!(matches!(
            from_access_status(9),
            Outcome::Error(LocationError::Failed { .. })
        ));
    }

    #[test]
    fn position_status_mapping() {
        assert_eq!(from_position_status(POSITION_DISABLED), Outcome::Denied);
        assert_eq!(
            from_position_status(POSITION_NOT_AVAILABLE),
            Outcome::NotAvailable
        );
        for ready_ish in [0, 1, 2, 4] {
            assert_eq!(from_position_status(ready_ish), Outcome::Proceed);
        }
    }

    #[test]
    fn hresult_mapping() {
        assert_eq!(from_hresult(E_ACCESSDENIED, ""), Outcome::Denied);
        assert_eq!(from_hresult(HR_SERVICE_DISABLED, ""), Outcome::Error(off()));
        for code in [HR_TIMEOUT, HR_CANCELLED, E_ABORT] {
            assert_eq!(
                from_hresult(code, ""),
                Outcome::Error(LocationError::Timeout {
                    seconds: FIX_TIMEOUT.as_secs()
                })
            );
        }
        for code in [REGDB_E_CLASSNOTREG, E_NOTIMPL] {
            assert!(matches!(
                from_hresult(code, ""),
                Outcome::Error(LocationError::Unsupported { .. })
            ));
        }
        assert_eq!(
            from_hresult(0x8000_4005_u32 as i32, " Unspecified error \r\n"),
            Outcome::Error(LocationError::Failed {
                detail: "Windows location error 0x80004005: Unspecified error".into()
            })
        );
    }

    #[test]
    fn denial_is_services_off_only_when_device_switch_is_off() {
        assert_eq!(resolve(Outcome::Denied, Some("Deny")), off());
        assert_eq!(resolve(Outcome::Denied, Some("Allow")), denied());
        assert_eq!(resolve(Outcome::Denied, None), denied());
        assert_eq!(resolve(Outcome::NotAvailable, Some("deny")), off());
        assert!(matches!(
            resolve(Outcome::NotAvailable, None),
            LocationError::Unsupported { .. }
        ));
        // Concrete errors pass through regardless of the consent value.
        assert_eq!(
            resolve(
                Outcome::Error(LocationError::Timeout { seconds: 1 }),
                Some("Deny")
            ),
            LocationError::Timeout { seconds: 1 }
        );
    }
}
