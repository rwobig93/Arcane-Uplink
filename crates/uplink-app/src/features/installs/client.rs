//! Typed access to the `installs` pillar over the host bridge.

use std::sync::Arc;

use serde_json::Value;
use uplink_host::ipc::{HostHandle, PillarError, PillarReply};
use uplink_proto::installs::{
    Command, Event, InstallEvent, InstallsCapabilities, PackageRecord, ReadCommand,
    ReliabilityEvent, Response, Topic, PILLAR,
};
use uplink_proto::query::{EventQuery, TimeRange};

/// Most rows requested for the timeline and reliability lists.
pub const EVENT_LIMIT: u32 = 2_000;

/// Why a pillar call produced no value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The agent is not serving the pillar (not connected, degraded or tier-blocked).
    Unavailable(String),
    Failed(String),
}

impl Failure {
    pub fn message(&self) -> &str {
        match self {
            Failure::Unavailable(message) | Failure::Failed(message) => message,
        }
    }
}

impl From<PillarError> for Failure {
    fn from(error: PillarError) -> Self {
        match error {
            PillarError::NotConnected | PillarError::TierNotAllowed { .. } => {
                Failure::Unavailable("the agent is not connected".into())
            }
            PillarError::UnknownPillar { .. } => {
                Failure::Unavailable("the agent does not provide install tracking".into())
            }
            PillarError::BadRequest { message }
            | PillarError::Failed { message }
            | PillarError::Rejected { message, .. } => Failure::Failed(message),
        }
    }
}

/// Decodes a pillar reply into the installs `Response`.
pub fn decode_reply(reply: Result<PillarReply, PillarError>) -> Result<Response, Failure> {
    match reply? {
        PillarReply::Ok { data, .. } => {
            serde_json::from_value(data).map_err(|e| Failure::Failed(e.to_string()))
        }
        PillarReply::Degraded { reason } => Err(Failure::Unavailable(reason)),
    }
}

/// One message of a pillar subscription.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamMessage {
    Event(Box<Event>),
    Degraded(String),
    Error(Failure),
    Ignored,
}

impl StreamMessage {
    /// Parses a serialised `PillarMessage`.
    pub fn parse(data: &Value) -> Self {
        match data.get("kind").and_then(Value::as_str) {
            Some("event") => data
                .get("data")
                .and_then(|payload| serde_json::from_value(payload.clone()).ok())
                .map_or(StreamMessage::Ignored, |event| {
                    StreamMessage::Event(Box::new(event))
                }),
            Some("degraded") => StreamMessage::Degraded(
                data.get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("degraded")
                    .to_owned(),
            ),
            Some("error") => {
                let error = data.get("error");
                let kind = error.and_then(|e| e.get("kind")).and_then(Value::as_str);
                let message = error
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("install stream failed");
                StreamMessage::Error(match kind {
                    Some("notConnected" | "unknownPillar" | "tierNotAllowed") => {
                        Failure::Unavailable(message.to_owned())
                    }
                    _ => Failure::Failed(message.to_owned()),
                })
            }
            _ => StreamMessage::Ignored,
        }
    }
}

#[derive(Clone)]
pub struct InstallsClient {
    host: Arc<HostHandle>,
}

impl InstallsClient {
    pub fn new(host: Arc<HostHandle>) -> Self {
        Self { host }
    }

    async fn read(&self, command: ReadCommand) -> Result<Response, Failure> {
        let value = serde_json::to_value(Command::Read(command))
            .map_err(|e| Failure::Failed(e.to_string()))?;
        decode_reply(self.host.request(PILLAR, value).await)
    }

    pub async fn capabilities(self) -> Result<InstallsCapabilities, Failure> {
        match self.read(ReadCommand::Capabilities).await? {
            Response::Capabilities(capabilities) => Ok(capabilities),
            other => Err(unexpected(&other)),
        }
    }

    /// The whole inventory across every source; the table virtualises it client-side.
    pub async fn inventory(self) -> Result<Vec<PackageRecord>, Failure> {
        match self.read(ReadCommand::Inventory { source: None }).await? {
            Response::Inventory(records) => Ok(records),
            other => Err(unexpected(&other)),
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
            other => Err(unexpected(&other)),
        }
    }

    pub async fn reliability(self, range: TimeRange) -> Result<Vec<ReliabilityEvent>, Failure> {
        let query = EventQuery::new(range, EVENT_LIMIT);
        match self.read(ReadCommand::Reliability { query }).await? {
            Response::Reliability(events) => Ok(events),
            other => Err(unexpected(&other)),
        }
    }

    /// Opens a topic; the id identifies its [`StreamMessage`]s.
    pub fn subscribe(&self, owner: &str, topic: &Topic) -> Result<u64, Failure> {
        let value = serde_json::to_value(topic).map_err(|e| Failure::Failed(e.to_string()))?;
        Ok(self.host.subscribe(owner, PILLAR, value)?)
    }

    pub fn unsubscribe(&self, id: u64) {
        self.host.unsubscribe(id);
    }
}

impl std::fmt::Debug for InstallsClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InstallsClient")
    }
}

fn unexpected(response: &Response) -> Failure {
    Failure::Failed(format!("unexpected reply: {response:?}"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use uplink_host::ipc::RouteMode;

    use super::*;

    #[test]
    fn replies_decode_into_responses() {
        let ok = PillarReply::Ok {
            source: RouteMode::Agent,
            data: serde_json::to_value(Response::Ack).unwrap(),
        };
        assert_eq!(decode_reply(Ok(ok)), Ok(Response::Ack));
        assert!(matches!(
            decode_reply(Ok(PillarReply::Degraded { reason: "x".into() })),
            Err(Failure::Unavailable(_))
        ));
        assert!(matches!(
            decode_reply(Err(PillarError::NotConnected)),
            Err(Failure::Unavailable(_))
        ));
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
