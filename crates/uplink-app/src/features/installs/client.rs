//! Typed access to the `installs` pillar over the host bridge.

use std::sync::Arc;

use uplink_host::ipc::HostHandle;
use uplink_proto::installs::{
    Command, Event, InstallEvent, InstallsCapabilities, PackageRecord, ReadCommand,
    ReliabilityEvent, Response, Topic, PILLAR,
};
use uplink_proto::query::{EventQuery, TimeRange};

pub use crate::client::Failure;
use crate::client::PillarClient;

/// Most rows requested for the timeline and reliability lists.
pub const EVENT_LIMIT: u32 = 2_000;

/// One message of the installs event subscription.
pub type StreamMessage = crate::client::StreamMessage<Event>;

#[derive(Clone)]
pub struct InstallsClient {
    pillar: PillarClient,
}

impl InstallsClient {
    pub fn new(host: Arc<HostHandle>) -> Self {
        Self {
            pillar: PillarClient::new(host),
        }
    }

    async fn read(&self, command: ReadCommand) -> Result<Response, Failure> {
        self.pillar.request(Command::Read(command)).await
    }

    pub async fn capabilities(self) -> Result<InstallsCapabilities, Failure> {
        match self.read(ReadCommand::Capabilities).await? {
            Response::Capabilities(capabilities) => Ok(capabilities),
            other => Err(Failure::unexpected(PILLAR, &other)),
        }
    }

    /// The whole inventory across every source; the table virtualises it client-side.
    pub async fn inventory(self) -> Result<Vec<PackageRecord>, Failure> {
        match self.read(ReadCommand::Inventory { source: None }).await? {
            Response::Inventory(records) => Ok(records),
            other => Err(Failure::unexpected(PILLAR, &other)),
        }
    }

    pub async fn events(self, range: TimeRange) -> Result<Vec<InstallEvent>, Failure> {
        let query = EventQuery::new(range, EVENT_LIMIT);
        match self
            .read(ReadCommand::Events {
                query,
                source: None,
            })
            .await?
        {
            Response::Events(events) => Ok(events),
            other => Err(Failure::unexpected(PILLAR, &other)),
        }
    }

    pub async fn reliability(self, range: TimeRange) -> Result<Vec<ReliabilityEvent>, Failure> {
        let query = EventQuery::new(range, EVENT_LIMIT);
        match self.read(ReadCommand::Reliability { query }).await? {
            Response::Reliability(events) => Ok(events),
            other => Err(Failure::unexpected(PILLAR, &other)),
        }
    }

    /// Opens a topic; the id identifies its [`StreamMessage`]s. `None` means opening failed
    /// (already logged).
    pub fn subscribe(&self, owner: &str, topic: &Topic) -> Option<u64> {
        self.pillar.subscription_id(owner, topic)
    }

    pub fn unsubscribe(&self, id: u64) {
        self.pillar.unsubscribe(id);
    }
}

impl std::fmt::Debug for InstallsClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InstallsClient")
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use uplink_host::ipc::{PillarError, PillarReply, RouteMode};

    use super::*;
    use crate::client::decode_reply;

    #[test]
    fn replies_decode_into_responses() {
        let ok = PillarReply::Ok {
            source: RouteMode::Agent,
            data: serde_json::to_value(Response::Ack).unwrap(),
        };
        assert_eq!(decode_reply::<Response>(PILLAR, Ok(ok)), Ok(Response::Ack));
        assert_eq!(
            decode_reply::<Response>(PILLAR, Err(PillarError::NotConnected)),
            Err(Failure::NotConnected)
        );
    }

    #[test]
    fn a_permission_refusal_is_denied() {
        let denied = Err(PillarError::Rejected {
            code: "PermissionDenied".into(),
            message: "no".into(),
        });
        assert_eq!(
            decode_reply::<Response>(PILLAR, denied),
            Err(Failure::Denied)
        );
    }

    #[test]
    fn stream_messages_parse() {
        let event =
            serde_json::to_value(Event::CapabilitiesChanged(InstallsCapabilities::default()))
                .unwrap();
        assert!(matches!(
            StreamMessage::parse(&json!({ "kind": "event", "source": "agent", "data": event })),
            StreamMessage::Event(_)
        ));
        assert_eq!(
            StreamMessage::parse(&json!({ "kind": "degraded", "reason": "r" })),
            StreamMessage::Degraded("r".into())
        );
        assert_eq!(StreamMessage::parse(&json!({})), StreamMessage::Ignored);
    }
}
