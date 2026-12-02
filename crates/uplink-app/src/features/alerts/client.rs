//! Typed access to the `alerts` pillar over the host bridge, plus the read-only lookups of other
//! pillars the rule editor offers as choices.

use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use uplink_host::ipc::{HostHandle, PillarError, PillarReply};
use uplink_proto::alerts::{
    AlertRecord, AlertState, ChannelConfig, ChannelView, Command, ConfigureCommand, Event,
    QuietHours, ReadCommand, Response, Rule, RuleActivity, Secret, Topic, PILLAR,
};
use uplink_proto::network;
use uplink_proto::query::{EventQuery, TimeRange};
use uplink_proto::reachability;
use uplink_proto::resources;

use super::options::{
    app_traffic_to_options, series_descriptors_to_options, target_statuses_to_options, PickOption,
};
use crate::kit::last_updated::now_ms;

const HISTORY_LOOKBACK_MS: i64 = 90 * 24 * 60 * 60 * 1000;
const HISTORY_LIMIT: u32 = 200;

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

    /// What the user can do about the failure, when there is something.
    pub fn guidance(&self) -> Option<&'static str> {
        match self {
            Failure::Denied(_) => Some(
                "This change needs more permission than the app currently has. Close Arcane \
                 Uplink, relaunch it as an administrator (or authorise the prompt on Linux) and \
                 try again.",
            ),
            Failure::Unavailable(_) => Some("Check that the agent is running and connected."),
            Failure::Failed(_) => None,
        }
    }
}

impl From<PillarError> for Failure {
    fn from(error: PillarError) -> Self {
        match error {
            PillarError::NotConnected | PillarError::TierNotAllowed { .. } => Failure::Unavailable(
                "Not connected to the agent. Start the agent and try again.".into(),
            ),
            PillarError::UnknownPillar { .. } => {
                Failure::Unavailable("The agent does not provide alerts.".into())
            }
            PillarError::Rejected { code, message } if code == "PermissionDenied" => {
                Failure::Denied(if message.is_empty() {
                    "Permission denied.".into()
                } else {
                    message
                })
            }
            PillarError::BadRequest { message }
            | PillarError::Failed { message }
            | PillarError::Rejected { message, .. } => Failure::Failed(message),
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
                    .unwrap_or("alert stream failed");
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

fn history_query(now_ms: i64) -> EventQuery {
    EventQuery::new(
        TimeRange::new(now_ms - HISTORY_LOOKBACK_MS, now_ms),
        HISTORY_LIMIT,
    )
}

#[derive(Clone)]
pub struct AlertsClient {
    host: Arc<HostHandle>,
}

impl AlertsClient {
    pub fn new(host: Arc<HostHandle>) -> Self {
        Self { host }
    }

    async fn call(&self, command: Command) -> Result<Response, Failure> {
        self.request(PILLAR, &command).await
    }

    async fn request<C: Serialize, R: DeserializeOwned>(
        &self,
        pillar: &str,
        command: &C,
    ) -> Result<R, Failure> {
        let value = serde_json::to_value(command).map_err(|e| Failure::Failed(e.to_string()))?;
        decode(self.host.request(pillar, value).await)
    }

    pub async fn rules(self) -> Result<Vec<Rule>, Failure> {
        match self.call(Command::Read(ReadCommand::Rules)).await? {
            Response::Rules(rules) => Ok(rules),
            other => Err(unexpected(&other)),
        }
    }

    pub async fn rule_activity(self) -> Result<Vec<RuleActivity>, Failure> {
        match self.call(Command::Read(ReadCommand::RuleActivity)).await? {
            Response::RuleActivity(activity) => Ok(activity),
            other => Err(unexpected(&other)),
        }
    }

    pub async fn channels(self) -> Result<Vec<ChannelView>, Failure> {
        match self.call(Command::Read(ReadCommand::Channels)).await? {
            Response::Channels(channels) => Ok(channels),
            other => Err(unexpected(&other)),
        }
    }

    pub async fn quiet_hours(self) -> Result<QuietHours, Failure> {
        match self.call(Command::Read(ReadCommand::QuietHours)).await? {
            Response::QuietHours(quiet_hours) => Ok(quiet_hours),
            other => Err(unexpected(&other)),
        }
    }

    /// Alerts newest first; `state` narrows to firing or resolved ones.
    pub async fn alerts(self, state: Option<AlertState>) -> Result<Vec<AlertRecord>, Failure> {
        let now = i64::try_from(now_ms()).unwrap_or(i64::MAX);
        let command = Command::Read(ReadCommand::Alerts {
            query: history_query(now),
            state,
        });
        match self.call(command).await? {
            Response::Alerts(alerts) => Ok(alerts),
            other => Err(unexpected(&other)),
        }
    }

    pub async fn configure(self, command: ConfigureCommand) -> Result<(), Failure> {
        match self.call(Command::Configure(command)).await? {
            Response::Ack => Ok(()),
            other => Err(unexpected(&other)),
        }
    }

    pub async fn acknowledge(self, alert_id: i64) -> Result<(), Failure> {
        self.configure(ConfigureCommand::AcknowledgeAlert { alert_id })
            .await
    }

    pub async fn snooze(self, alert_id: i64, until_unix_ms: i64) -> Result<(), Failure> {
        self.configure(ConfigureCommand::SnoozeAlert {
            alert_id,
            until_unix_ms,
        })
        .await
    }

    pub async fn unsnooze(self, alert_id: i64) -> Result<(), Failure> {
        self.configure(ConfigureCommand::UnsnoozeAlert { alert_id })
            .await
    }

    pub async fn upsert_rule(self, rule: Rule) -> Result<(), Failure> {
        self.configure(ConfigureCommand::UpsertRule(rule)).await
    }

    pub async fn delete_rule(self, rule_id: String) -> Result<(), Failure> {
        self.configure(ConfigureCommand::DeleteRule { rule_id })
            .await
    }

    pub async fn upsert_channel(self, channel: ChannelConfig) -> Result<(), Failure> {
        self.configure(ConfigureCommand::UpsertChannel(channel))
            .await
    }

    pub async fn delete_channel(self, channel_id: String) -> Result<(), Failure> {
        self.configure(ConfigureCommand::DeleteChannel { channel_id })
            .await
    }

    pub async fn set_channel_secret(
        self,
        channel_id: String,
        secret: Secret,
    ) -> Result<(), Failure> {
        self.configure(ConfigureCommand::SetChannelSecret { channel_id, secret })
            .await
    }

    pub async fn test_channel(self, channel_id: String) -> Result<(), Failure> {
        self.configure(ConfigureCommand::TestChannel { channel_id })
            .await
    }

    pub async fn set_quiet_hours(self, quiet_hours: QuietHours) -> Result<(), Failure> {
        self.configure(ConfigureCommand::SetQuietHours(quiet_hours))
            .await
    }

    /// Series the agent has sampled at least once.
    pub async fn series_options(self) -> Result<Vec<PickOption>, Failure> {
        let command = resources::Command::Read(resources::ReadCommand::ListSeries);
        match self.request(resources::PILLAR, &command).await? {
            resources::Response::Series(series) => Ok(series_descriptors_to_options(&series)),
            other => Err(Failure::Failed(format!("unexpected reply: {other:?}"))),
        }
    }

    /// Apps with recent network traffic.
    pub async fn app_options(self) -> Result<Vec<PickOption>, Failure> {
        let command = network::Command::Read(network::ReadCommand::Live);
        match self.request(network::PILLAR, &command).await? {
            network::Response::Live(live) => Ok(app_traffic_to_options(&live.apps)),
            other => Err(Failure::Failed(format!("unexpected reply: {other:?}"))),
        }
    }

    /// Configured reachability targets.
    pub async fn target_options(self) -> Result<Vec<PickOption>, Failure> {
        let command = reachability::Command::Read(reachability::ReadCommand::Targets);
        match self.request(reachability::PILLAR, &command).await? {
            reachability::Response::Targets(targets) => Ok(target_statuses_to_options(&targets)),
            other => Err(Failure::Failed(format!("unexpected reply: {other:?}"))),
        }
    }

    /// Opens the lifecycle topic; the id identifies its [`StreamMessage`]s.
    pub fn subscribe_lifecycle(&self, owner: &str) -> Result<u64, Failure> {
        let value =
            serde_json::to_value(Topic::Lifecycle).map_err(|e| Failure::Failed(e.to_string()))?;
        Ok(self.host.subscribe(owner, PILLAR, value)?)
    }

    pub fn unsubscribe(&self, id: u64) {
        self.host.unsubscribe(id);
    }
}

impl std::fmt::Debug for AlertsClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AlertsClient")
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
            data: serde_json::to_value(Response::Ack).unwrap(),
        };
        assert_eq!(decode::<Response>(Ok(ok)), Ok(Response::Ack));
        assert!(matches!(
            decode::<Response>(Ok(PillarReply::Degraded { reason: "x".into() })),
            Err(Failure::Unavailable(_))
        ));
        assert!(matches!(
            decode::<Response>(Err(PillarError::NotConnected)),
            Err(Failure::Unavailable(_))
        ));
    }

    #[test]
    fn permission_denied_is_told_apart_from_other_rejections() {
        let denied = Failure::from(PillarError::Rejected {
            code: "PermissionDenied".into(),
            message: "nope".into(),
        });
        assert_eq!(denied, Failure::Denied("nope".into()));
        assert!(denied.guidance().is_some());
        let other = Failure::from(PillarError::Rejected {
            code: "InvalidRequest".into(),
            message: "bad".into(),
        });
        assert_eq!(other, Failure::Failed("bad".into()));
    }

    #[test]
    fn lifecycle_events_parse() {
        let event = serde_json::to_value(Event::Toast(uplink_proto::alerts::ToastNotification {
            alert_id: 1,
            title: "t".into(),
            body: "b".into(),
            severity: uplink_proto::alerts::Severity::Info,
            resolved: false,
        }))
        .unwrap();
        assert!(matches!(
            StreamMessage::parse(&json!({ "kind": "event", "source": "agent", "data": event })),
            StreamMessage::Event(Event::Toast(_))
        ));
        assert_eq!(
            StreamMessage::parse(&json!({ "kind": "degraded", "reason": "r" })),
            StreamMessage::Degraded("r".into())
        );
        assert_eq!(StreamMessage::parse(&json!({})), StreamMessage::Ignored);
    }

    #[test]
    fn history_reads_cover_ninety_days_up_to_now() {
        let query = history_query(HISTORY_LOOKBACK_MS * 2);
        assert_eq!(query.range.start_unix_ms, HISTORY_LOOKBACK_MS);
        assert_eq!(query.range.end_unix_ms, HISTORY_LOOKBACK_MS * 2);
        assert_eq!(query.limit, 200);
    }
}
