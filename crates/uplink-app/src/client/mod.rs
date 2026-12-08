//! Shared plumbing for typed pillar calls over the host bridge.
//!
//! Each feature keeps a thin client in `features/<route>/client.rs` that names its commands and
//! picks the `Response` variant it expects; sending, reply decoding, failure classification,
//! stream parsing and subscription logging live here, so every feature reports failures the same
//! way and shows the same text for them.
//!
//! This sits beside `shell/` rather than in it: it wraps `HostHandle` requests and subscriptions,
//! while `shell::pillar` only carries the resulting events to features.

mod failure;
mod stream;

use std::sync::Arc;

use serde::de::DeserializeOwned;
use uplink_host::ipc::{HostHandle, PillarError, PillarReply};
use uplink_proto::pillar::{PillarCommand, PillarTopic};

pub use self::failure::Failure;
pub use self::stream::StreamMessage;

/// Sends typed pillar commands and opens typed subscriptions through the host.
#[derive(Clone)]
pub struct PillarClient {
    host: Arc<HostHandle>,
}

impl std::fmt::Debug for PillarClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PillarClient")
    }
}

impl PillarClient {
    pub fn new(host: Arc<HostHandle>) -> Self {
        Self { host }
    }

    /// The host, for the few calls that are not pillar commands.
    pub fn host(&self) -> &HostHandle {
        &self.host
    }

    /// Sends a `Read` or `Configure` command to its pillar and decodes the pillar's `Response`.
    pub async fn request<C: PillarCommand>(&self, command: C) -> Result<C::Response, Failure> {
        let value = serde_json::to_value(&command).map_err(|error| {
            tracing::warn!(pillar = C::PILLAR, %error, "could not encode a pillar command");
            Failure::Failed(error.to_string())
        })?;
        decode_reply(C::PILLAR, self.host.request(C::PILLAR, value).await)
    }

    /// Opens a subscription to `topic`; its events reach the feature registered under `owner`
    /// through the shell's pillar routing. A failure is logged here before it is returned.
    pub fn subscribe<T: PillarTopic>(&self, owner: &str, topic: &T) -> Result<u64, Failure> {
        let opened = serde_json::to_value(topic)
            .map_err(|error| Failure::Failed(error.to_string()))
            .and_then(|topic| {
                self.host
                    .subscribe(owner, T::PILLAR, topic)
                    .map_err(Failure::from)
            });
        if let Err(failure) = &opened {
            tracing::warn!(
                pillar = T::PILLAR,
                owner,
                ?failure,
                "pillar subscription failed"
            );
        }
        opened
    }

    /// [`Self::subscribe`] for state that keeps only the id and retries on the next connection.
    /// `None` means opening failed; the failure is already logged.
    pub fn subscription_id<T: PillarTopic>(&self, owner: &str, topic: &T) -> Option<u64> {
        let opened = self.subscribe(owner, topic);
        opened.ok()
    }

    pub fn unsubscribe(&self, id: u64) {
        self.host.unsubscribe(id);
    }
}

/// Decodes a pillar reply into the pillar's `Response` type `R`, logging the technical detail of
/// any failure. A degraded reply means the route cannot serve the call without the service, so
/// it is [`Failure::NotConnected`].
pub fn decode_reply<R: DeserializeOwned>(
    pillar: &str,
    reply: Result<PillarReply, PillarError>,
) -> Result<R, Failure> {
    match reply {
        Ok(PillarReply::Ok { data, .. }) => serde_json::from_value(data).map_err(|error| {
            tracing::warn!(pillar, %error, "could not decode a pillar reply");
            Failure::Failed(error.to_string())
        }),
        Ok(PillarReply::Degraded { reason }) => {
            tracing::debug!(pillar, %reason, "pillar call degraded");
            Err(Failure::NotConnected)
        }
        Err(PillarError::NotConnected) => {
            tracing::debug!(pillar, "pillar call without a service connection");
            Err(Failure::NotConnected)
        }
        Err(error) => {
            tracing::warn!(pillar, ?error, "pillar call failed");
            Err(error.into())
        }
    }
}

#[cfg(test)]
mod tests {
    use uplink_host::ipc::RouteMode;
    use uplink_proto::{agent, alerts, events, network, resources, updates};

    use super::*;

    fn ok<T: serde::Serialize>(response: &T) -> Result<PillarReply, PillarError> {
        Ok(PillarReply::Ok {
            source: RouteMode::Agent,
            data: serde_json::to_value(response).unwrap(),
        })
    }

    fn denied() -> Result<PillarReply, PillarError> {
        Err(PillarError::Rejected {
            code: "PermissionDenied".into(),
            message: "needs elevation".into(),
        })
    }

    #[test]
    fn an_ok_reply_decodes_into_the_response() {
        assert_eq!(
            decode_reply::<events::Response>(events::PILLAR, ok(&events::Response::UnreadCount(4))),
            Ok(events::Response::UnreadCount(4))
        );
    }

    #[test]
    fn a_degraded_reply_is_not_connected() {
        let degraded = Ok(PillarReply::Degraded {
            reason: "this pillar needs the agent".into(),
        });
        assert_eq!(
            decode_reply::<events::Response>(events::PILLAR, degraded),
            Err(Failure::NotConnected)
        );
    }

    #[test]
    fn a_reply_of_another_shape_fails_without_showing_serde_text() {
        let failure = decode_reply::<events::Response>(events::PILLAR, ok(&"nonsense"))
            .expect_err("a string is not a response");
        assert!(matches!(failure, Failure::Failed(_)));
        assert!(!failure.message().contains("nonsense"));
    }

    #[test]
    fn a_permission_refusal_is_denied_for_every_pillar() {
        assert_eq!(
            decode_reply::<events::Response>(events::PILLAR, denied()),
            Err(Failure::Denied)
        );
        assert_eq!(
            decode_reply::<alerts::Response>(alerts::PILLAR, denied()),
            Err(Failure::Denied)
        );
        assert_eq!(
            decode_reply::<updates::Response>(updates::PILLAR, denied()),
            Err(Failure::Denied)
        );
        assert_eq!(
            decode_reply::<agent::Response>(agent::PILLAR, denied()),
            Err(Failure::Denied)
        );
        assert_eq!(
            decode_reply::<resources::Response>(resources::PILLAR, denied()),
            Err(Failure::Denied)
        );
        assert_eq!(
            decode_reply::<network::Response>(network::PILLAR, denied()),
            Err(Failure::Denied)
        );
    }

    #[test]
    fn an_unknown_pillar_names_the_feature() {
        let reply = Err(PillarError::UnknownPillar {
            pillar: updates::PILLAR.into(),
        });
        let failure = decode_reply::<updates::Response>(updates::PILLAR, reply).unwrap_err();
        assert_eq!(failure, Failure::Unsupported { feature: "updates" });
        assert!(failure.message().contains("does not provide updates"));
    }
}
