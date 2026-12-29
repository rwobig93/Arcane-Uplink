//! Decoding of the host's serialised `PillarMessage` into a typed subscription message.

use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;

use super::Failure;

/// One message of a pillar subscription carrying the pillar's `Event` type `E`.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamMessage<E> {
    Event(E),
    /// The active route cannot serve the topic right now. The reason is the host's own wording,
    /// meant for logs rather than the screen.
    Degraded(String),
    Error(Failure),
    /// Not a message of this pillar's shape, such as an event of a newer service version.
    Ignored,
}

/// Deserialisable mirror of `uplink_host::ipc::PillarMessage`, which is serialise-only.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum WireMessage<E> {
    Event {
        data: E,
    },
    Degraded {
        reason: String,
    },
    Error {
        #[serde(default)]
        error: Value,
    },
}

/// Deserialisable mirror of `uplink_host::ipc::PillarError`.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum WireError {
    NotConnected,
    OutcomeUnknown,
    UnknownPillar { pillar: String },
    BadRequest { message: String },
    TierNotAllowed,
    Rejected { code: String, message: String },
    Failed { message: String },
}

impl From<WireError> for Failure {
    /// Same classification as `From<PillarError>`.
    fn from(error: WireError) -> Self {
        match error {
            WireError::NotConnected | WireError::TierNotAllowed => Failure::NotConnected,
            WireError::OutcomeUnknown => Failure::Unconfirmed,
            WireError::UnknownPillar { pillar } => Failure::unsupported(&pillar),
            WireError::Rejected { code, message } => Failure::rejected(code, message),
            WireError::BadRequest { message } | WireError::Failed { message } => {
                Failure::Failed(message)
            }
        }
    }
}

impl<E: DeserializeOwned> StreamMessage<E> {
    /// Parses one serialised `PillarMessage`.
    pub fn parse(data: &Value) -> Self {
        match WireMessage::<E>::deserialize(data) {
            Ok(WireMessage::Event { data }) => StreamMessage::Event(data),
            Ok(WireMessage::Degraded { reason }) => StreamMessage::Degraded(reason),
            Ok(WireMessage::Error { error }) => StreamMessage::Error(stream_failure(&error)),
            Err(error) => {
                tracing::debug!(%error, "ignored a pillar stream message");
                StreamMessage::Ignored
            }
        }
    }
}

fn stream_failure(error: &Value) -> Failure {
    match WireError::deserialize(error) {
        Ok(error) => error.into(),
        Err(_) => Failure::Failed(format!("unrecognized stream error: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use uplink_core::tier::PermissionTier;
    use uplink_host::ipc::{PillarError, PillarMessage, RouteMode};
    use uplink_proto::events::Event;

    use super::*;

    fn wire(message: PillarMessage) -> Value {
        serde_json::to_value(message).unwrap()
    }

    fn every_pillar_error() -> Vec<PillarError> {
        vec![
            PillarError::NotConnected,
            PillarError::UnknownPillar {
                pillar: "events".into(),
            },
            PillarError::BadRequest {
                message: "bad".into(),
            },
            PillarError::TierNotAllowed {
                tier: PermissionTier::Configure,
                mode: RouteMode::Fallback,
            },
            PillarError::Rejected {
                code: "PermissionDenied".into(),
                message: "no".into(),
            },
            PillarError::Rejected {
                code: "BadRequest".into(),
                message: "Interval must be 1-24 hours.".into(),
            },
            PillarError::Failed {
                message: "boom".into(),
            },
        ]
    }

    #[test]
    fn an_event_message_decodes_into_the_pillar_event() {
        let message = wire(PillarMessage::Event {
            source: RouteMode::Agent,
            data: serde_json::to_value(Event::UnreadCount(2)).unwrap(),
        });
        assert_eq!(
            StreamMessage::parse(&message),
            StreamMessage::Event(Event::UnreadCount(2))
        );
    }

    #[test]
    fn a_degraded_message_keeps_its_reason() {
        let message = wire(PillarMessage::Degraded { reason: "r".into() });
        assert_eq!(
            StreamMessage::<Event>::parse(&message),
            StreamMessage::Degraded("r".into())
        );
    }

    #[test]
    fn stream_errors_classify_like_replies() {
        for error in every_pillar_error() {
            let message = wire(PillarMessage::Error {
                error: error.clone(),
            });
            assert_eq!(
                StreamMessage::<Event>::parse(&message),
                StreamMessage::Error(Failure::from(error))
            );
        }
    }

    #[test]
    fn an_unknown_error_shape_still_reports_a_failure() {
        let message = json!({ "kind": "error", "error": { "kind": "somethingNew" } });
        assert!(matches!(
            StreamMessage::<Event>::parse(&message),
            StreamMessage::Error(Failure::Failed(_))
        ));
    }

    #[test]
    fn foreign_or_malformed_messages_are_ignored() {
        let other_pillar = json!({ "kind": "event", "source": "agent", "data": { "Nope": 1 } });
        for data in [json!({}), json!({ "kind": "later" }), other_pillar] {
            assert_eq!(StreamMessage::<Event>::parse(&data), StreamMessage::Ignored);
        }
    }
}
