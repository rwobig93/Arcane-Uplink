//! Errors the agent reports back to a client inside a
//! [`crate::envelope::Response::Error`].

use std::fmt;

use serde::{Deserialize, Serialize};
#[cfg(feature = "ts-export")]
use ts_rs::TS;

/// Machine-readable reason a request or subscription was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "error/"))]
pub enum ErrorCode {
    /// The client's authorised tier does not satisfy the tier the command
    /// requires.
    PermissionDenied,
    /// The command is recognised but not implemented, or this build cannot
    /// perform it (for example a notify-only update install). Every
    /// `Act`-tier request ends here once authorised: no pillar has an `Act`
    /// namespace.
    Unimplemented,
    /// The envelope's declared tier differs from the tier the command body
    /// actually belongs to.
    TierMismatch,
    /// No pillar is registered under the requested name.
    UnknownPillar,
    /// The command/topic body could not be decoded for the target pillar.
    BadRequest,
    /// `Unsubscribe` referenced a subscription this connection does not own.
    UnknownSubscription,
    /// A per-connection limit (e.g. concurrent subscriptions) was reached.
    ResourceExhausted,
    /// The envelope carried a protocol version other than the negotiated one.
    VersionMismatch,
    /// The handler failed for a reason not covered above.
    Internal,
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

/// Error payload carried by [`crate::envelope::Response::Error`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "error/"))]
pub struct RemoteError {
    pub code: ErrorCode,
    pub message: String,
}

impl RemoteError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for RemoteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for RemoteError {}
