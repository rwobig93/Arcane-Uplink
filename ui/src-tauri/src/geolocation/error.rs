use std::fmt;

use serde::Serialize;

/// OS the error came from, so the frontend can point at the right settings
/// page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Windows,
    Linux,
    Other,
}

impl Platform {
    pub const fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "linux") {
            Self::Linux
        } else {
            Self::Other
        }
    }
}

/// Typed failure of `current_location`. Serialised as
/// `{ "kind": "permissionDenied", "platform": "windows" }` etc.; the
/// frontend turns each kind into user-facing text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum LocationError {
    /// The OS (or the user) refused this app access to location.
    PermissionDenied { platform: Platform },
    /// The device-wide location service is switched off.
    ServicesOff { platform: Platform },
    /// No fix arrived within the timeout.
    Timeout { seconds: u64 },
    /// No usable location service on this system (not installed, not
    /// available on this OS version, or no system bus).
    Unsupported { detail: String },
    /// Anything else, with the underlying error text for diagnosis.
    Failed { detail: String },
}

impl LocationError {
    pub fn permission_denied() -> Self {
        Self::PermissionDenied {
            platform: Platform::current(),
        }
    }

    pub fn services_off() -> Self {
        Self::ServicesOff {
            platform: Platform::current(),
        }
    }

    pub fn timeout(after: std::time::Duration) -> Self {
        Self::Timeout {
            seconds: after.as_secs(),
        }
    }

    pub fn failed(detail: impl fmt::Display) -> Self {
        Self::Failed {
            detail: detail.to_string(),
        }
    }
}

impl fmt::Display for LocationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PermissionDenied { .. } => f.write_str("location permission denied"),
            Self::ServicesOff { .. } => f.write_str("location services are turned off"),
            Self::Timeout { seconds } => write!(f, "no location fix within {seconds}s"),
            Self::Unsupported { detail } => write!(f, "location unsupported: {detail}"),
            Self::Failed { detail } => write!(f, "location failed: {detail}"),
        }
    }
}

impl std::error::Error for LocationError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serialises_with_camel_case_kind_tag() {
        let json = serde_json::to_value(LocationError::PermissionDenied {
            platform: Platform::Windows,
        })
        .unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "kind": "permissionDenied", "platform": "windows" })
        );

        let json = serde_json::to_value(LocationError::ServicesOff {
            platform: Platform::Linux,
        })
        .unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "kind": "servicesOff", "platform": "linux" })
        );

        let json = serde_json::to_value(LocationError::Timeout { seconds: 15 }).unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "kind": "timeout", "seconds": 15 })
        );

        let json = serde_json::to_value(LocationError::Unsupported { detail: "x".into() }).unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "kind": "unsupported", "detail": "x" })
        );

        let json = serde_json::to_value(LocationError::failed("boom")).unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "kind": "failed", "detail": "boom" })
        );
    }
}
