//! Why a pillar call produced no value, and the text the user sees for it.

use std::fmt::Debug;

use uplink_host::ipc::{IpcCommandError, PillarError};
use uplink_proto::error::PolkitDenial;
use uplink_proto::events::NEEDS_ELEVATION_TO_SILENCE_SYSTEM_FILES;

use crate::copy;

/// `ErrorCode::PermissionDenied` as the host forwards it in `PillarError::Rejected::code`.
const PERMISSION_DENIED_CODE: &str = "PermissionDenied";

/// Denial reasons written for the user; any other denial text shows the generic wording.
const USER_GRADE_DENIALS: &[&str] = &[NEEDS_ELEVATION_TO_SILENCE_SYSTEM_FILES];

const FAILED: &str =
    "Could not complete the request. Try again, and restart Arcane Uplink if it keeps failing.";

const UNCONFIRMED: &str = "The Arcane Uplink service did not answer, so the change may or may \
     not have been made. Check the current value before you try again.";

const UNEXPECTED_REPLY: &str =
    "Got an unexpected reply from the service. Restart Arcane Uplink; if it continues, update both.";

/// Why a pillar call produced no value.
///
/// [`Failure::message`] is the only text meant for the user. The technical detail is logged where
/// the failure is created and kept in [`Failure::Failed`] for tests and logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// No service connection, or the active route cannot serve the call without one.
    NotConnected,
    /// A change was sent but the service never answered; it may or may not have been made.
    Unconfirmed,
    /// The connected service does not offer this pillar.
    Unsupported { feature: &'static str },
    /// The service refused the call for lack of permission.
    Denied,
    /// Like [`Failure::Denied`], with a reason the service gave that is safe to show.
    DeniedBecause(String),
    /// Linux only: the system's authorization service refused or could not decide the call.
    DeniedByAuthorization(PolkitDenial),
    /// The service refused the call. `message` is the service's own text, written for the user
    /// (for example a validation message).
    Rejected { code: String, message: String },
    /// The call failed outside the service's control (encoding, transport, decoding).
    Failed(String),
    /// The service answered with a reply this call does not expect.
    UnexpectedReply,
}

impl Failure {
    /// Text for the user: what happened and what to do next.
    pub fn message(&self) -> String {
        match self {
            Failure::NotConnected => copy::NOT_CONNECTED.to_owned(),
            Failure::Unconfirmed => UNCONFIRMED.to_owned(),
            Failure::Unsupported { feature } => copy::feature_unsupported(feature),
            Failure::Denied => copy::permission_denied().to_owned(),
            Failure::DeniedBecause(reason) => {
                format!("{}. {}", sentence_case(reason), copy::permission_denied())
            }
            Failure::DeniedByAuthorization(denial) => match denial {
                PolkitDenial::Refused { action } => copy::authorization_refused(action),
                PolkitDenial::CheckFailed => copy::authorization_unavailable(),
                PolkitDenial::UnidentifiedCaller => copy::caller_unidentified(),
            },
            Failure::Rejected { message, .. } if !message.trim().is_empty() => message.clone(),
            Failure::Rejected { .. } | Failure::Failed(_) => FAILED.to_owned(),
            Failure::UnexpectedReply => UNEXPECTED_REPLY.to_owned(),
        }
    }

    /// The service is not there to ask: not connected, or too old to offer the pillar.
    pub fn is_unavailable(&self) -> bool {
        matches!(self, Failure::NotConnected | Failure::Unsupported { .. })
    }

    /// Running with more privileges could resolve this failure. Says nothing about whether the
    /// platform can offer that.
    pub fn requires_elevation(&self) -> bool {
        self.is_denied()
    }

    /// The service refused the call for lack of permission, with or without a reason.
    pub fn is_denied(&self) -> bool {
        matches!(
            self,
            Failure::Denied | Failure::DeniedBecause(_) | Failure::DeniedByAuthorization(_)
        )
    }

    /// Classifies a refusal by its error code. Only allow-listed denial reasons are kept, since
    /// other denial texts are not written for the user.
    pub fn rejected(code: impl Into<String>, message: impl Into<String>) -> Self {
        let code = code.into();
        if code == PERMISSION_DENIED_CODE {
            let message = message.into();
            if let Some(denial) = PolkitDenial::parse(&message) {
                Failure::DeniedByAuthorization(denial)
            } else if USER_GRADE_DENIALS.contains(&message.as_str()) {
                Failure::DeniedBecause(message)
            } else {
                Failure::Denied
            }
        } else {
            Failure::Rejected {
                code,
                message: message.into(),
            }
        }
    }

    /// The service does not know `pillar`.
    pub fn unsupported(pillar: &str) -> Self {
        Failure::Unsupported {
            feature: feature_name(pillar),
        }
    }

    /// A reply of the wrong kind. Logs which variant arrived, never its contents.
    pub fn unexpected(pillar: &str, reply: &impl Debug) -> Self {
        tracing::warn!(pillar, reply = %variant_name(reply), "unexpected pillar reply");
        Failure::UnexpectedReply
    }
}

impl From<PillarError> for Failure {
    fn from(error: PillarError) -> Self {
        match error {
            // The tier guard only refuses while the route is the in-process fallback, which
            // means there is no service connection.
            PillarError::NotConnected | PillarError::TierNotAllowed { .. } => Failure::NotConnected,
            PillarError::OutcomeUnknown => Failure::Unconfirmed,
            PillarError::UnknownPillar { pillar } => Failure::unsupported(&pillar),
            PillarError::Rejected { code, message } => Failure::rejected(code, message),
            PillarError::BadRequest { message } | PillarError::Failed { message } => {
                Failure::Failed(message)
            }
        }
    }
}

impl From<IpcCommandError> for Failure {
    fn from(error: IpcCommandError) -> Self {
        match error {
            IpcCommandError::NotConnected => Failure::NotConnected,
            IpcCommandError::OutcomeUnknown => Failure::Unconfirmed,
            IpcCommandError::Rejected { code, message } => Failure::rejected(code, message),
            IpcCommandError::Failed { message } => Failure::Failed(message),
        }
    }
}

/// What a pillar provides, as the user would name it.
fn feature_name(pillar: &str) -> &'static str {
    match pillar {
        "agent" => "these settings",
        "alerts" => "alerts",
        "events" => "event history",
        "host_changes" => "device and system file tracking",
        "installs" => "install tracking",
        "network" => "network monitoring",
        "reachability" => "reachability checks",
        "resources" => "resource monitoring",
        "updates" => "updates",
        _ => "this feature",
    }
}

/// `text` with its first letter capitalised.
fn sentence_case(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The leading identifier of a Debug rendering, such as `Settings` for `Settings(..)`.
fn variant_name(value: &impl Debug) -> String {
    let rendered = format!("{value:?}");
    rendered
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .next()
        .unwrap_or_default()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use uplink_core::tier::PermissionTier;
    use uplink_host::ipc::RouteMode;
    use uplink_proto::error::ErrorCode;

    use super::*;

    fn every_failure() -> Vec<Failure> {
        vec![
            Failure::NotConnected,
            Failure::Unconfirmed,
            Failure::unsupported("events"),
            Failure::unsupported("something-new"),
            Failure::Denied,
            Failure::DeniedBecause(NEEDS_ELEVATION_TO_SILENCE_SYSTEM_FILES.into()),
            Failure::DeniedByAuthorization(PolkitDenial::Refused {
                action: "dev.arcaneuplink.configure-egress".into(),
            }),
            Failure::DeniedByAuthorization(PolkitDenial::CheckFailed),
            Failure::DeniedByAuthorization(PolkitDenial::UnidentifiedCaller),
            Failure::rejected("BadRequest", "Port must be 1024-65535."),
            Failure::rejected("Internal", ""),
            Failure::Failed("serde: missing field `x` at line 1".into()),
            Failure::UnexpectedReply,
        ]
    }

    #[test]
    fn the_permission_code_matches_the_wire_name() {
        assert_eq!(
            ErrorCode::PermissionDenied.to_string(),
            PERMISSION_DENIED_CODE
        );
    }

    #[test]
    fn pillar_errors_map_to_one_failure_each() {
        let cases = [
            (PillarError::NotConnected, Failure::NotConnected),
            (PillarError::OutcomeUnknown, Failure::Unconfirmed),
            (
                PillarError::TierNotAllowed {
                    tier: PermissionTier::Configure,
                    mode: RouteMode::Fallback,
                },
                Failure::NotConnected,
            ),
            (
                PillarError::UnknownPillar {
                    pillar: "updates".into(),
                },
                Failure::Unsupported { feature: "updates" },
            ),
            (
                PillarError::Rejected {
                    code: "PermissionDenied".into(),
                    message: "polkit denied configure".into(),
                },
                Failure::Denied,
            ),
            (
                PillarError::Rejected {
                    code: "BadRequest".into(),
                    message: "Port must be 1024-65535.".into(),
                },
                Failure::Rejected {
                    code: "BadRequest".into(),
                    message: "Port must be 1024-65535.".into(),
                },
            ),
            (
                PillarError::BadRequest {
                    message: "unknown variant".into(),
                },
                Failure::Failed("unknown variant".into()),
            ),
            (
                PillarError::Failed {
                    message: "timed out".into(),
                },
                Failure::Failed("timed out".into()),
            ),
        ];
        for (error, expected) in cases {
            assert_eq!(Failure::from(error), expected);
        }
    }

    #[test]
    fn ipc_command_errors_map_like_pillar_errors() {
        assert_eq!(
            Failure::from(IpcCommandError::NotConnected),
            Failure::NotConnected
        );
        assert_eq!(
            Failure::from(IpcCommandError::Rejected {
                code: "PermissionDenied".into(),
                message: "no".into(),
            }),
            Failure::Denied
        );
        assert_eq!(
            Failure::from(IpcCommandError::Failed {
                message: "io".into()
            }),
            Failure::Failed("io".into())
        );
    }

    #[test]
    fn only_a_denial_requires_elevation() {
        for failure in every_failure() {
            assert_eq!(
                failure.requires_elevation(),
                failure.is_denied(),
                "{failure:?}"
            );
        }
    }

    #[test]
    fn the_system_file_refusal_keeps_its_reason() {
        let failure =
            Failure::rejected("PermissionDenied", NEEDS_ELEVATION_TO_SILENCE_SYSTEM_FILES);
        assert_eq!(
            failure,
            Failure::DeniedBecause(NEEDS_ELEVATION_TO_SILENCE_SYSTEM_FILES.into())
        );
        assert!(failure.is_denied());
        assert!(failure.requires_elevation());
        let message = failure.message();
        assert!(
            message.starts_with("Turning off System file changed"),
            "{message}"
        );
        assert!(message.contains(copy::permission_denied()), "{message}");
    }

    #[test]
    fn an_unknown_denial_reason_stays_generic() {
        let failure = Failure::rejected("PermissionDenied", "polkit denied configure");
        assert_eq!(failure, Failure::Denied);
        assert_eq!(failure.message(), copy::permission_denied());
    }

    #[test]
    fn polkit_denials_get_their_own_wording() {
        let refused = Failure::rejected(
            "PermissionDenied",
            "polkit refused dev.arcaneuplink.configure-egress",
        );
        assert_eq!(
            refused,
            Failure::DeniedByAuthorization(PolkitDenial::Refused {
                action: "dev.arcaneuplink.configure-egress".into()
            })
        );
        assert!(refused.is_denied());
        let refused = refused.message();
        assert!(
            refused.contains("authorization service refused"),
            "{refused}"
        );
        assert!(
            refused.contains("dev.arcaneuplink.configure-egress"),
            "{refused}"
        );
        assert!(refused.contains("Permission errors on Linux"), "{refused}");
        assert!(!refused.contains("arcane-uplink group"), "{refused}");

        let failed = Failure::rejected("PermissionDenied", "polkit check failed").message();
        assert!(failed.contains("could not be reached"), "{failed}");
        assert!(!failed.contains("arcane-uplink group"), "{failed}");

        let unidentified =
            Failure::rejected("PermissionDenied", "could not identify the calling process")
                .message();
        assert!(
            unidentified.contains("could not identify"),
            "{unidentified}"
        );
    }

    #[test]
    fn a_polkit_reason_with_unexpected_text_stays_generic() {
        let failure = Failure::rejected(
            "PermissionDenied",
            "polkit check for dev.arcaneuplink.configure failed: /run/user/1001/bus",
        );
        assert_eq!(failure, Failure::Denied);
    }

    #[test]
    fn only_missing_service_states_are_unavailable() {
        let unavailable: Vec<_> = every_failure()
            .into_iter()
            .filter(Failure::is_unavailable)
            .collect();
        assert_eq!(
            unavailable,
            [
                Failure::NotConnected,
                Failure::unsupported("events"),
                Failure::unsupported("something-new"),
            ]
        );
    }

    #[test]
    fn a_rejection_shows_the_service_text_or_a_generic_line() {
        assert_eq!(
            Failure::rejected("BadRequest", "Port must be 1024-65535.").message(),
            "Port must be 1024-65535."
        );
        assert_eq!(Failure::rejected("Internal", " ").message(), FAILED);
    }

    #[test]
    fn messages_are_sentences_without_debug_output_or_internal_names() {
        for failure in every_failure() {
            let message = failure.message();
            let debug = format!("{failure:?}");
            assert!(!message.contains(&debug), "{message}");
            assert!(!message.contains(&variant_name(&failure)), "{message}");
            for internal in ["pillar", "agent", "serde", "`", "{", "_"] {
                assert!(!message.contains(internal), "{internal} in {message}");
            }
            assert!(message.starts_with(char::is_uppercase), "{message}");
            assert!(message.ends_with('.'), "{message}");
        }
    }

    #[test]
    fn every_pillar_has_a_readable_feature_name() {
        for pillar in [
            "agent",
            "alerts",
            "events",
            "host_changes",
            "installs",
            "network",
            "reachability",
            "resources",
            "updates",
        ] {
            let feature = feature_name(pillar);
            assert_ne!(feature, "this feature", "{pillar}");
            assert!(!feature.contains('_'), "{feature}");
        }
    }

    #[test]
    fn variant_names_drop_the_payload() {
        assert_eq!(variant_name(&Some(3)), "Some");
        assert_eq!(variant_name(&Failure::UnexpectedReply), "UnexpectedReply");
        assert_eq!(
            variant_name(&Failure::Rejected {
                code: "x".into(),
                message: "secret".into()
            }),
            "Rejected"
        );
    }
}
