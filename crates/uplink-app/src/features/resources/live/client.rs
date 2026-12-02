//! Typed access to the `resources` pillar over the host bridge.

use std::sync::Arc;

use serde_json::Value;
use uplink_host::ipc::{HostHandle, PillarError, PillarReply};
use uplink_proto::query::{HistoryQuery, TimeRange};
use uplink_proto::resources::{
    Command, Event, ReadCommand, ResourceSnapshot, Response, SeriesHistory, SeriesKey, Topic,
    PILLAR,
};

/// Cadence of the live snapshot subscription.
pub const LIVE_INTERVAL_MS: u32 = 1000;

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
                Failure::Unavailable("the agent does not provide resource data".into())
            }
            PillarError::BadRequest { message }
            | PillarError::Failed { message }
            | PillarError::Rejected { message, .. } => Failure::Failed(message),
        }
    }
}

/// Decodes a pillar reply into the resources `Response`.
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
    Snapshot(Box<ResourceSnapshot>),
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
                .and_then(|payload| serde_json::from_value::<Event>(payload.clone()).ok())
                .map_or(StreamMessage::Ignored, |event| match event {
                    Event::Snapshot(snapshot) => StreamMessage::Snapshot(snapshot),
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
                    .unwrap_or("resource stream failed");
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
pub struct ResourcesClient {
    host: Arc<HostHandle>,
}

impl ResourcesClient {
    pub fn new(host: Arc<HostHandle>) -> Self {
        Self { host }
    }

    pub async fn call(&self, command: Command) -> Result<Response, Failure> {
        let value = serde_json::to_value(&command).map_err(|e| Failure::Failed(e.to_string()))?;
        decode_reply(self.host.request(PILLAR, value).await)
    }

    /// Downsampled stored history of one series.
    pub async fn history(
        self,
        series: SeriesKey,
        range: TimeRange,
        max_points: u32,
    ) -> Result<SeriesHistory, Failure> {
        let command = Command::Read(ReadCommand::History {
            series,
            query: HistoryQuery::new(range, max_points),
        });
        match self.call(command).await? {
            Response::History(history) => Ok(history),
            other => Err(Failure::Failed(format!("unexpected reply: {other:?}"))),
        }
    }

    /// Opens the live snapshot topic; the id identifies its [`StreamMessage`]s. The process
    /// table is left out: only the process tab reads it, through its own request.
    pub fn subscribe_snapshots(&self, owner: &str) -> Result<u64, Failure> {
        let topic = Topic::Snapshot {
            interval_ms: LIVE_INTERVAL_MS,
            include_processes: false,
        };
        let value = serde_json::to_value(&topic).map_err(|e| Failure::Failed(e.to_string()))?;
        Ok(self.host.subscribe(owner, PILLAR, value)?)
    }

    pub fn unsubscribe(&self, id: u64) {
        self.host.unsubscribe(id);
    }
}

impl std::fmt::Debug for ResourcesClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ResourcesClient")
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use uplink_host::ipc::RouteMode;

    use super::*;
    use crate::features::resources::live::metrics::tests::snapshot;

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
        let event = serde_json::to_value(Event::Snapshot(Box::new(snapshot()))).unwrap();
        assert_eq!(
            StreamMessage::parse(&json!({ "kind": "event", "source": "agent", "data": event })),
            StreamMessage::Snapshot(Box::new(snapshot()))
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
