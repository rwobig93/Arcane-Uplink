//! Errors the agent reports back to a client inside a
//! [`crate::envelope::Response::Error`].

use std::fmt;

use serde::{Deserialize, Serialize};

/// Machine-readable reason a request or subscription was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ErrorCode {
    /// The client's authorised tier does not satisfy the tier the command
    /// requires.
    PermissionDenied,
    /// The command is recognised but not implemented, or this build cannot
    /// perform it (for example a notify-only update install). An authorised
    /// `Act`-tier request for any pillar other than `actions` ends here.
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

/// Why the Linux agent's polkit gate refused a request, as it travels in the message of a
/// [`ErrorCode::PermissionDenied`] reply. The text is a short, stable reason that carries no
/// system error detail, so clients may show their own wording for each case. It is an ordinary
/// string on the wire, so protocol version 2 peers that do not know it still show a denial.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolkitDenial {
    /// polkit answered "no" for this action id.
    Refused { action: String },
    /// polkit could not be asked or did not answer.
    CheckFailed,
    /// The calling process has no usable process id or start time to give polkit.
    UnidentifiedCaller,
}

impl PolkitDenial {
    const REFUSED_PREFIX: &'static str = "polkit refused ";
    const CHECK_FAILED: &'static str = "polkit check failed";
    const UNIDENTIFIED_CALLER: &'static str = "could not identify the calling process";
    const ACTION_PREFIX: &'static str = "dev.arcaneuplink.";

    /// The reason text sent to the client.
    pub fn reason(&self) -> String {
        match self {
            PolkitDenial::Refused { action } => format!("{}{action}", Self::REFUSED_PREFIX),
            PolkitDenial::CheckFailed => Self::CHECK_FAILED.to_owned(),
            PolkitDenial::UnidentifiedCaller => Self::UNIDENTIFIED_CALLER.to_owned(),
        }
    }

    /// Recognises a reason produced by [`PolkitDenial::reason`]. An action id outside this
    /// product's namespace or with unexpected characters is not accepted.
    pub fn parse(reason: &str) -> Option<Self> {
        if reason == Self::CHECK_FAILED {
            return Some(PolkitDenial::CheckFailed);
        }
        if reason == Self::UNIDENTIFIED_CALLER {
            return Some(PolkitDenial::UnidentifiedCaller);
        }
        let action = reason.strip_prefix(Self::REFUSED_PREFIX)?;
        let valid = action.starts_with(Self::ACTION_PREFIX)
            && action.len() <= 64
            && action
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-');
        valid.then(|| PolkitDenial::Refused {
            action: action.to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polkit_denials_round_trip_through_their_reason() {
        for denial in [
            PolkitDenial::Refused {
                action: "dev.arcaneuplink.configure-egress".into(),
            },
            PolkitDenial::CheckFailed,
            PolkitDenial::UnidentifiedCaller,
        ] {
            assert_eq!(PolkitDenial::parse(&denial.reason()), Some(denial));
        }
    }

    #[test]
    fn foreign_or_malformed_reasons_are_not_polkit_denials() {
        for reason in [
            "polkit refused org.freedesktop.login1.reboot",
            "polkit refused dev.arcaneuplink.x /home/other/secret",
            "polkit refused dev.arcaneuplink.Config",
            "polkit refused ",
            "polkit check failed: org.freedesktop.DBus.Error.NoReply",
            "insufficient tier",
        ] {
            assert_eq!(PolkitDenial::parse(reason), None, "{reason}");
        }
    }
}
