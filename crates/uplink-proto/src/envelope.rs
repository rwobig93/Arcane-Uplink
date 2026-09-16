//! Versioned message envelope exchanged after a successful handshake.

use serde::{Deserialize, Serialize};
#[cfg(feature = "ts-export")]
use ts_rs::TS;
use uplink_core::tier::PermissionTier;

use crate::codec::{FrameCodec, FrameError};
use crate::error::RemoteError;
use crate::handshake::PROTOCOL_VERSION;
use crate::pillar::{PillarCommand, PillarTopic};

/// Correlates a [`Response`] with the [`Request`]/[`Subscribe`]/
/// [`Unsubscribe`] that caused it. Clients allocate ids starting at 1;
/// unsolicited server pushes ([`EventPush`]) use id `0`.
pub type CorrelationId = u64;

/// Identifies one server-push stream on a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "envelope/"))]
#[serde(transparent)]
pub struct SubscriptionId(pub u64);

/// Top-level IPC message. Every frame after the handshake is exactly one
/// `Envelope`.
///
/// # Serialisation format: MessagePack (`rmp-serde`), not `postcard`
///
/// - **Schema evolution:** envelopes are encoded with
///   [`rmp_serde::to_vec_named`], so structs are maps keyed by field name.
///   Unknown fields are ignored and new `#[serde(default)]` fields can be
///   added without a protocol version bump. `postcard` is positional and
///   non-self-describing: any field addition/reorder is a breaking change.
///   The envelope still carries [`Envelope::version`] (negotiated during the
///   handshake) for changes that are genuinely incompatible.
/// - **`no_std`:** not a factor - agent and UI are both `std` processes,
///   so `postcard`'s main advantage does not apply.
/// - **Message shapes:** pillar payloads are enums with mixed unit, tuple
///   and struct variants, nested tier namespaces and types from
///   `uplink-core` (`CollectorHealth`, `PermissionTier`). MessagePack is
///   self-describing, so it supports every serde data model feature
///   (including `deserialize_any`-based attributes such as untagged or
///   internally tagged enums) that later pillar schemas may need, whereas
///   `postcard` rejects those at runtime.
/// - **Maturity/tooling:** MessagePack has decoders in every language, which
///   makes captured frames inspectable during debugging and security review.
///
/// The small size overhead of field names is irrelevant for local IPC.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "envelope/"))]
pub struct Envelope {
    /// Negotiated protocol version. A peer receiving any other value closes
    /// the connection.
    pub version: u16,
    pub id: CorrelationId,
    pub message: Message,
}

impl Envelope {
    /// Envelope stamped with the current [`PROTOCOL_VERSION`].
    pub fn new(id: CorrelationId, message: Message) -> Self {
        Self::with_version(PROTOCOL_VERSION, id, message)
    }

    pub fn with_version(version: u16, id: CorrelationId, message: Message) -> Self {
        Self {
            version,
            id,
            message,
        }
    }
}

/// Message kind. `Request`, `Subscribe` and `Unsubscribe` flow client to
/// agent; `Response` and `Event` flow agent to client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "envelope/"))]
pub enum Message {
    Request(Request),
    Response(Response),
    Subscribe(Subscribe),
    Unsubscribe(Unsubscribe),
    Event(EventPush),
}

/// A command for one pillar. `tier` is the permission tier namespace the
/// command claims to belong to; the agent independently derives the tier
/// from the decoded body and rejects the request if they differ.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "envelope/"))]
pub struct Request {
    #[cfg_attr(feature = "ts-export", ts(as = "crate::ts_shapes::TsPermissionTier"))]
    pub tier: PermissionTier,
    pub pillar: String,
    #[serde(with = "serde_bytes")]
    #[cfg_attr(feature = "ts-export", ts(type = "Uint8Array"))]
    pub body: Vec<u8>,
}

impl Request {
    pub fn from_command<C: PillarCommand>(command: &C) -> Result<Self, FrameError> {
        Ok(Self {
            tier: command.tier(),
            pillar: C::PILLAR.to_string(),
            body: FrameCodec::encode(command)?,
        })
    }
}

/// Opens a server-push stream for one pillar topic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "envelope/"))]
pub struct Subscribe {
    #[cfg_attr(feature = "ts-export", ts(as = "crate::ts_shapes::TsPermissionTier"))]
    pub tier: PermissionTier,
    pub pillar: String,
    #[serde(with = "serde_bytes")]
    #[cfg_attr(feature = "ts-export", ts(type = "Uint8Array"))]
    pub topic: Vec<u8>,
}

impl Subscribe {
    pub fn from_topic<T: PillarTopic>(topic: &T) -> Result<Self, FrameError> {
        Ok(Self {
            tier: topic.tier(),
            pillar: T::PILLAR.to_string(),
            topic: FrameCodec::encode(topic)?,
        })
    }
}

/// Closes a server-push stream owned by the sending connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "envelope/"))]
pub struct Unsubscribe {
    pub subscription: SubscriptionId,
}

/// Reply to a `Request`, `Subscribe` or `Unsubscribe`, matched by
/// [`Envelope::id`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "envelope/"))]
pub enum Response {
    /// Successful `Request`; `body` is the pillar's encoded response.
    Ok {
        #[serde(with = "serde_bytes")]
        #[cfg_attr(feature = "ts-export", ts(type = "Uint8Array"))]
        body: Vec<u8>,
    },
    /// Successful `Subscribe`. Events for the stream may follow immediately.
    Subscribed {
        subscription: SubscriptionId,
    },
    /// Successful `Unsubscribe`.
    Unsubscribed,
    Error(RemoteError),
}

/// One event pushed on an open subscription.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "envelope/"))]
pub struct EventPush {
    pub subscription: SubscriptionId,
    #[serde(with = "serde_bytes")]
    #[cfg_attr(feature = "ts-export", ts(type = "Uint8Array"))]
    pub body: Vec<u8>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCode;

    #[test]
    fn envelopes_round_trip_through_messagepack() {
        let messages = vec![
            Message::Request(Request {
                tier: PermissionTier::Configure,
                pillar: "agent".into(),
                body: vec![1, 2, 3],
            }),
            Message::Response(Response::Error(RemoteError::new(
                ErrorCode::PermissionDenied,
                "nope",
            ))),
            Message::Response(Response::Subscribed {
                subscription: SubscriptionId(7),
            }),
            Message::Subscribe(Subscribe {
                tier: PermissionTier::Read,
                pillar: "network".into(),
                topic: vec![],
            }),
            Message::Unsubscribe(Unsubscribe {
                subscription: SubscriptionId(7),
            }),
            Message::Event(EventPush {
                subscription: SubscriptionId(7),
                body: vec![9],
            }),
        ];
        for (id, message) in messages.into_iter().enumerate() {
            let envelope = Envelope::new(id as u64, message);
            let bytes = FrameCodec::encode(&envelope).unwrap();
            let decoded: Envelope = FrameCodec::decode(&bytes).unwrap();
            assert_eq!(decoded, envelope);
        }
    }

    #[test]
    fn unknown_fields_are_ignored_for_forward_compatibility() {
        #[derive(Serialize)]
        struct FutureUnsubscribe {
            subscription: SubscriptionId,
            reason: &'static str,
        }
        let bytes = FrameCodec::encode(&FutureUnsubscribe {
            subscription: SubscriptionId(3),
            reason: "added in a later minor release",
        })
        .unwrap();
        let decoded: Unsubscribe = FrameCodec::decode(&bytes).unwrap();
        assert_eq!(decoded.subscription, SubscriptionId(3));
    }
}
