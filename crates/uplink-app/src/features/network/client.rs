//! Typed access to the `network` pillar over the host bridge.

use std::sync::Arc;

use serde_json::Value;
use uplink_host::ipc::{HostHandle, PillarError, PillarReply, RouteMode};
use uplink_proto::events::{
    Command as EventsCommand, EventKind, EventListQuery, EventRecord, ReadCommand as EventsRead,
    Response as EventsResponse, PILLAR as EVENTS_PILLAR,
};
use uplink_proto::network::{
    AppRef, Command, Event, ReadCommand, Response, Topic, TrafficHistory, PILLAR,
};
use uplink_proto::query::{EventQuery, HistoryQuery, TimeRange};

/// The live view cadence the screen subscribes with.
pub const LIVE_INTERVAL_MS: u32 = 1000;

/// Why a pillar call produced no value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The agent is not serving the call (not connected, degraded or tier-blocked).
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
                Failure::Unavailable("the agent does not provide network history".into())
            }
            PillarError::BadRequest { message }
            | PillarError::Failed { message }
            | PillarError::Rejected { message, .. } => Failure::Failed(message),
        }
    }
}

/// Decodes a pillar reply into the network `Response`.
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
    Event {
        source: RouteMode,
        event: Box<Event>,
    },
    Degraded(String),
    Error(Failure),
    Ignored,
}

impl StreamMessage {
    /// Parses a serialised `PillarMessage`.
    pub fn parse(data: &Value) -> Self {
        match data.get("kind").and_then(Value::as_str) {
            Some("event") => {
                let source = match data.get("source").and_then(Value::as_str) {
                    Some("fallback") => RouteMode::Fallback,
                    _ => RouteMode::Agent,
                };
                data.get("data")
                    .and_then(|payload| serde_json::from_value(payload.clone()).ok())
                    .map_or(StreamMessage::Ignored, |event: Event| {
                        StreamMessage::Event {
                            source,
                            event: Box::new(event),
                        }
                    })
            }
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
                    .or(kind)
                    .unwrap_or("network stream failed");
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

/// First-seen events from the event log.
#[derive(Debug, Clone, PartialEq)]
pub struct FirstSeenHistory {
    pub records: Vec<EventRecord>,
    /// `false` when the event kind is switched off in the event settings.
    pub recorded: bool,
}

#[derive(Clone)]
pub struct NetworkClient {
    host: Arc<HostHandle>,
}

impl NetworkClient {
    pub fn new(host: Arc<HostHandle>) -> Self {
        Self { host }
    }

    /// Every app with traffic in the query's range, sorted by name.
    pub async fn apps(self, query: EventQuery) -> Result<Vec<AppRef>, Failure> {
        let command = Command::Read(ReadCommand::Apps { query });
        let value = serde_json::to_value(&command).map_err(|e| Failure::Failed(e.to_string()))?;
        match decode_reply(self.host.request(PILLAR, value).await)? {
            Response::Apps(apps) => Ok(apps),
            other => Err(Failure::Failed(format!("unexpected reply: {other:?}"))),
        }
    }

    /// Rate history for one app, or the total when `app_identity_id` is `None`.
    pub async fn traffic_history(
        self,
        app_identity_id: Option<String>,
        range: TimeRange,
        max_points: u32,
    ) -> Result<TrafficHistory, Failure> {
        let command = Command::Read(ReadCommand::TrafficHistory {
            app_identity_id,
            query: HistoryQuery::new(range, max_points),
        });
        let value = serde_json::to_value(&command).map_err(|e| Failure::Failed(e.to_string()))?;
        match decode_reply(self.host.request(PILLAR, value).await)? {
            Response::TrafficHistory(history) => Ok(history),
            other => Err(Failure::Failed(format!("unexpected reply: {other:?}"))),
        }
    }

    /// The most recent first-seen events and whether that event kind is recorded at all.
    pub async fn first_seen_history(self, limit: u32) -> Result<FirstSeenHistory, Failure> {
        let mut query = EventListQuery::new(TimeRange::new(0, i64::MAX), limit);
        query.kinds = vec![EventKind::NetworkFirstSeen];
        let records = match self
            .events_call(EventsCommand::Read(EventsRead::List(query)))
            .await?
        {
            EventsResponse::Events(records) => records,
            other => return Err(Failure::Failed(format!("unexpected reply: {other:?}"))),
        };
        let recorded = match self
            .events_call(EventsCommand::Read(EventsRead::Settings))
            .await
        {
            Ok(EventsResponse::Settings(settings)) => {
                settings.effective(&EventKind::NetworkFirstSeen).enabled
            }
            _ => true,
        };
        Ok(FirstSeenHistory { records, recorded })
    }

    async fn events_call(&self, command: EventsCommand) -> Result<EventsResponse, Failure> {
        let value = serde_json::to_value(&command).map_err(|e| Failure::Failed(e.to_string()))?;
        match self.host.request(EVENTS_PILLAR, value).await? {
            PillarReply::Ok { data, .. } => {
                serde_json::from_value(data).map_err(|e| Failure::Failed(e.to_string()))
            }
            PillarReply::Degraded { reason } => Err(Failure::Unavailable(reason)),
        }
    }

    pub fn unsubscribe(&self, id: u64) {
        self.host.unsubscribe(id);
    }

    /// Opens a topic; the id identifies its [`StreamMessage`]s.
    pub fn subscribe(&self, owner: &str, topic: &Topic) -> Result<u64, Failure> {
        let value = serde_json::to_value(topic).map_err(|e| Failure::Failed(e.to_string()))?;
        Ok(self.host.subscribe(owner, PILLAR, value)?)
    }
}

impl std::fmt::Debug for NetworkClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NetworkClient")
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use uplink_proto::network::{CollectionMode, NetworkCapabilities};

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
    fn stream_messages_parse_with_their_source() {
        let caps = NetworkCapabilities {
            mode: CollectionMode::Full,
            byte_counts_available: true,
            all_processes_visible: true,
            dns_names_available: true,
            service_attribution_available: true,
            events_lost: 0,
            degraded_reason: None,
        };
        let event = serde_json::to_value(Event::CapabilitiesChanged(caps.clone())).unwrap();
        assert_eq!(
            StreamMessage::parse(&json!({ "kind": "event", "source": "fallback", "data": event })),
            StreamMessage::Event {
                source: RouteMode::Fallback,
                event: Box::new(Event::CapabilitiesChanged(caps)),
            }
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
