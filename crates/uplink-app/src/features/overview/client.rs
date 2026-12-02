//! Reads and subscriptions the overview needs from the resources, network, reachability,
//! alerts and installs pillars.

use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use uplink_host::ipc::{HostHandle, PillarError, PillarReply};
use uplink_proto::alerts::{self, AlertRecord};
use uplink_proto::installs::{self, InstallEvent};
use uplink_proto::network::{self, LiveView};
use uplink_proto::query::{EventQuery, TimeRange};
use uplink_proto::reachability::{self, TargetStatus};
use uplink_proto::resources::{self, ResourceSnapshot};

use super::recent::{RECENT_INSTALLS_LIMIT, RECENT_INSTALLS_LOOKBACK_MS};
use crate::kit::last_updated::now_ms;

pub const LIVE_INTERVAL_MS: u32 = 1000;
const ALERT_LOOKBACK_MS: i64 = 90 * 24 * 60 * 60 * 1000;
const ALERT_LIMIT: u32 = 20;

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
            Self::Unavailable(message) | Self::Failed(message) => message,
        }
    }
}

impl From<PillarError> for Failure {
    fn from(error: PillarError) -> Self {
        match error {
            PillarError::NotConnected | PillarError::TierNotAllowed { .. } => {
                Self::Unavailable("the agent is not connected".into())
            }
            PillarError::UnknownPillar { pillar } => {
                Self::Unavailable(format!("the agent does not provide {pillar}"))
            }
            PillarError::BadRequest { message }
            | PillarError::Failed { message }
            | PillarError::Rejected { message, .. } => Self::Failed(message),
        }
    }
}

fn decode<R: DeserializeOwned>(reply: Result<PillarReply, PillarError>) -> Result<R, Failure> {
    match reply? {
        PillarReply::Ok { data, .. } => {
            serde_json::from_value(data).map_err(|e| Failure::Failed(e.to_string()))
        }
        PillarReply::Degraded { reason } => Err(Failure::Unavailable(reason)),
    }
}

/// One message of a pillar subscription.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamMessage<E> {
    Event(E),
    Degraded(String),
    Error(Failure),
    Ignored,
}

impl<E: DeserializeOwned> StreamMessage<E> {
    /// Parses a serialised `PillarMessage`.
    pub fn parse(data: &Value) -> Self {
        match data.get("kind").and_then(Value::as_str) {
            Some("event") => data
                .get("data")
                .and_then(|payload| serde_json::from_value(payload.clone()).ok())
                .map_or(Self::Ignored, Self::Event),
            Some("degraded") => Self::Degraded(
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
                    .unwrap_or("stream failed")
                    .to_owned();
                Self::Error(match kind {
                    Some("notConnected" | "unknownPillar" | "tierNotAllowed") => {
                        Failure::Unavailable(message)
                    }
                    _ => Failure::Failed(message),
                })
            }
            _ => Self::Ignored,
        }
    }
}

#[derive(Clone)]
pub struct OverviewClient {
    host: Arc<HostHandle>,
}

impl OverviewClient {
    pub fn new(host: Arc<HostHandle>) -> Self {
        Self { host }
    }

    async fn request<C: Serialize, R: DeserializeOwned>(
        &self,
        pillar: &str,
        command: &C,
    ) -> Result<R, Failure> {
        let value = serde_json::to_value(command).map_err(|e| Failure::Failed(e.to_string()))?;
        decode(self.host.request(pillar, value).await)
    }

    pub async fn resource_snapshot(self) -> Result<ResourceSnapshot, Failure> {
        let command = resources::Command::Read(resources::ReadCommand::Snapshot);
        match self.request(resources::PILLAR, &command).await? {
            resources::Response::Snapshot(snapshot) => Ok(*snapshot),
            other => Err(unexpected(&other)),
        }
    }

    pub async fn network_live(self) -> Result<LiveView, Failure> {
        let command = network::Command::Read(network::ReadCommand::Live);
        match self.request(network::PILLAR, &command).await? {
            network::Response::Live(live) => Ok(live),
            other => Err(unexpected(&other)),
        }
    }

    pub async fn targets(self) -> Result<Vec<TargetStatus>, Failure> {
        let command = reachability::Command::Read(reachability::ReadCommand::Targets);
        match self.request(reachability::PILLAR, &command).await? {
            reachability::Response::Targets(targets) => Ok(targets),
            other => Err(unexpected(&other)),
        }
    }

    /// Recent alerts, newest first.
    pub async fn alerts(self) -> Result<Vec<AlertRecord>, Failure> {
        let now = now_i64();
        let command = alerts::Command::Read(alerts::ReadCommand::Alerts {
            query: EventQuery::new(TimeRange::new(now - ALERT_LOOKBACK_MS, now), ALERT_LIMIT),
            state: None,
        });
        match self.request(alerts::PILLAR, &command).await? {
            alerts::Response::Alerts(records) => Ok(records),
            other => Err(unexpected(&other)),
        }
    }

    /// Recent install events, newest first.
    pub async fn install_events(self) -> Result<Vec<InstallEvent>, Failure> {
        let now = now_i64();
        let command = installs::Command::Read(installs::ReadCommand::Events {
            query: EventQuery::new(
                TimeRange::new(now - RECENT_INSTALLS_LOOKBACK_MS, now),
                RECENT_INSTALLS_LIMIT,
            ),
            source: None,
        });
        match self.request(installs::PILLAR, &command).await? {
            installs::Response::Events(events) => Ok(events),
            other => Err(unexpected(&other)),
        }
    }

    pub fn subscribe_resources(&self, owner: &str) -> Result<u64, Failure> {
        self.subscribe(
            owner,
            resources::PILLAR,
            &resources::Topic::Snapshot {
                interval_ms: LIVE_INTERVAL_MS,
                include_processes: false,
            },
        )
    }

    pub fn subscribe_network(&self, owner: &str) -> Result<u64, Failure> {
        self.subscribe(
            owner,
            network::PILLAR,
            &network::Topic::Live {
                interval_ms: LIVE_INTERVAL_MS,
            },
        )
    }

    pub fn subscribe_runs(&self, owner: &str) -> Result<u64, Failure> {
        self.subscribe(
            owner,
            reachability::PILLAR,
            &reachability::Topic::Runs { target_id: None },
        )
    }

    pub fn subscribe_alerts(&self, owner: &str) -> Result<u64, Failure> {
        self.subscribe(owner, alerts::PILLAR, &alerts::Topic::Lifecycle)
    }

    pub fn subscribe_installs(&self, owner: &str) -> Result<u64, Failure> {
        self.subscribe(owner, installs::PILLAR, &installs::Topic::Events)
    }

    pub fn unsubscribe(&self, id: u64) {
        self.host.unsubscribe(id);
    }

    fn subscribe<T: Serialize>(
        &self,
        owner: &str,
        pillar: &str,
        topic: &T,
    ) -> Result<u64, Failure> {
        let value = serde_json::to_value(topic).map_err(|e| Failure::Failed(e.to_string()))?;
        Ok(self.host.subscribe(owner, pillar, value)?)
    }
}

impl std::fmt::Debug for OverviewClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OverviewClient")
    }
}

fn now_i64() -> i64 {
    i64::try_from(now_ms()).unwrap_or(i64::MAX)
}

fn unexpected(response: &impl std::fmt::Debug) -> Failure {
    Failure::Failed(format!("unexpected reply: {response:?}"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use uplink_proto::alerts::Event;

    use super::*;

    #[test]
    fn degraded_and_error_messages_parse() {
        let degraded: StreamMessage<Event> =
            StreamMessage::parse(&json!({ "kind": "degraded", "reason": "no agent" }));
        assert_eq!(degraded, StreamMessage::Degraded("no agent".into()));

        let error: StreamMessage<Event> = StreamMessage::parse(
            &json!({ "kind": "error", "error": { "kind": "notConnected", "message": "gone" } }),
        );
        assert_eq!(
            error,
            StreamMessage::Error(Failure::Unavailable("gone".into()))
        );
    }

    #[test]
    fn unknown_kinds_are_ignored() {
        let ignored: StreamMessage<Event> = StreamMessage::parse(&json!({ "kind": "other" }));
        assert_eq!(ignored, StreamMessage::Ignored);
    }
}
