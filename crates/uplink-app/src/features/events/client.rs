//! Typed access to the `events` pillar over the host bridge.

use std::sync::Arc;

use serde_json::Value;
use uplink_host::ipc::{HostHandle, PillarError, PillarReply};
use uplink_proto::events::{
    Command, ConfigureCommand, Event, EventListQuery, EventRecord, EventSettings, ReadCommand,
    Response, Topic, PILLAR,
};

/// Why a pillar call produced no value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The agent is not serving the pillar (not connected, degraded or tier-blocked).
    Unavailable(String),
    /// The agent refused the change for lack of permission.
    Denied(String),
    Failed(String),
}

impl Failure {
    pub fn message(&self) -> &str {
        match self {
            Failure::Unavailable(message) | Failure::Denied(message) | Failure::Failed(message) => {
                message
            }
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
                Failure::Unavailable("the agent does not provide event history".into())
            }
            PillarError::Rejected { code, message } if code == "PermissionDenied" => {
                Failure::Denied(message)
            }
            PillarError::BadRequest { message }
            | PillarError::Failed { message }
            | PillarError::Rejected { message, .. } => Failure::Failed(message),
        }
    }
}

/// Decodes a pillar reply into the events `Response`.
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
    Event(Event),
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
                .map_or(StreamMessage::Ignored, StreamMessage::Event),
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
                    .unwrap_or("event stream failed");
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
pub struct EventsClient {
    host: Arc<HostHandle>,
}

impl EventsClient {
    pub fn new(host: Arc<HostHandle>) -> Self {
        Self { host }
    }

    async fn call(&self, command: Command) -> Result<Response, Failure> {
        let value = serde_json::to_value(&command).map_err(|e| Failure::Failed(e.to_string()))?;
        decode_reply(self.host.request(PILLAR, value).await)
    }

    pub async fn list(self, query: EventListQuery) -> Result<Vec<EventRecord>, Failure> {
        match self.call(Command::Read(ReadCommand::List(query))).await? {
            Response::Events(records) => Ok(records),
            other => Err(unexpected(&other)),
        }
    }

    pub async fn unread_count(self) -> Result<u32, Failure> {
        match self.call(Command::Read(ReadCommand::UnreadCount)).await? {
            Response::UnreadCount(count) => Ok(count),
            other => Err(unexpected(&other)),
        }
    }

    pub async fn mark_read(self, ids: Vec<i64>) -> Result<(), Failure> {
        self.configure(ConfigureCommand::MarkRead { ids }).await
    }

    pub async fn mark_all_read(self, up_to_id: i64) -> Result<(), Failure> {
        self.configure(ConfigureCommand::MarkAllRead { up_to_id })
            .await
    }

    pub async fn settings(self) -> Result<EventSettings, Failure> {
        match self.call(Command::Read(ReadCommand::Settings)).await? {
            Response::Settings(settings) => Ok(settings),
            other => Err(unexpected(&other)),
        }
    }

    /// Returns the settings as the agent stored them.
    pub async fn set_settings(self, settings: EventSettings) -> Result<EventSettings, Failure> {
        match self
            .call(Command::Configure(ConfigureCommand::SetSettings(settings)))
            .await?
        {
            Response::Settings(stored) => Ok(stored),
            other => Err(unexpected(&other)),
        }
    }

    async fn configure(&self, command: ConfigureCommand) -> Result<(), Failure> {
        match self.call(Command::Configure(command)).await? {
            Response::Ack => Ok(()),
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

impl std::fmt::Debug for EventsClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EventsClient")
    }
}

fn unexpected(response: &Response) -> Failure {
    Failure::Failed(format!("unexpected reply: {response:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use uplink_host::ipc::RouteMode;

    #[test]
    fn replies_decode_into_responses() {
        let ok = PillarReply::Ok {
            source: RouteMode::Agent,
            data: serde_json::to_value(Response::UnreadCount(4)).unwrap(),
        };
        assert_eq!(decode_reply(Ok(ok)), Ok(Response::UnreadCount(4)));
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
    fn a_settings_reply_decodes_and_ack_is_not_settings() {
        let stored = EventSettings::default();
        let ok = PillarReply::Ok {
            source: RouteMode::Agent,
            data: serde_json::to_value(Response::Settings(stored.clone())).unwrap(),
        };
        assert_eq!(decode_reply(Ok(ok)), Ok(Response::Settings(stored)));
        let ack = PillarReply::Ok {
            source: RouteMode::Agent,
            data: serde_json::to_value(Response::Ack).unwrap(),
        };
        assert!(matches!(decode_reply(Ok(ack)), Ok(Response::Ack)));
    }

    #[test]
    fn a_permission_refusal_is_denied_and_other_rejections_fail() {
        let denied = decode_reply(Err(PillarError::Rejected {
            code: "PermissionDenied".into(),
            message: "needs elevation".into(),
        }));
        assert_eq!(denied, Err(Failure::Denied("needs elevation".into())));
        let other = decode_reply(Err(PillarError::Rejected {
            code: "Internal".into(),
            message: "boom".into(),
        }));
        assert_eq!(other, Err(Failure::Failed("boom".into())));
    }

    #[test]
    fn stream_messages_parse() {
        let event = serde_json::to_value(Event::UnreadCount(2)).unwrap();
        assert_eq!(
            StreamMessage::parse(&json!({ "kind": "event", "source": "agent", "data": event })),
            StreamMessage::Event(Event::UnreadCount(2))
        );
        assert_eq!(
            StreamMessage::parse(&json!({ "kind": "degraded", "reason": "r" })),
            StreamMessage::Degraded("r".into())
        );
        assert!(matches!(
            StreamMessage::parse(&json!({ "kind": "error", "error": { "kind": "notConnected" } })),
            StreamMessage::Error(Failure::Unavailable(_))
        ));
        assert_eq!(StreamMessage::parse(&json!({})), StreamMessage::Ignored);
    }
}
