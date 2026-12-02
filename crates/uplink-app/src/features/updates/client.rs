//! Typed access to the `updates` pillar over the host bridge.

use std::sync::Arc;

use serde_json::Value;
use uplink_host::ipc::{HostHandle, PillarError, PillarReply};
use uplink_proto::updates::{
    Command, ConfigureCommand, Event, ReadCommand, Response, Topic, UpdateSettings, UpdateStatus,
    PILLAR,
};

/// Why a pillar call produced no value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The agent is not serving the pillar right now.
    Unavailable(String),
    Failed(String),
    /// The agent or the OS refused the request for lack of privilege.
    Denied(String),
}

impl Failure {
    pub fn message(&self) -> String {
        match self {
            Failure::Unavailable(message) | Failure::Failed(message) => message.clone(),
            Failure::Denied(message) => format!(
                "{message} Approve the elevation prompt or run the app with administrator rights, then try again."
            ),
        }
    }
}

impl From<PillarError> for Failure {
    fn from(error: PillarError) -> Self {
        match error {
            PillarError::NotConnected => Failure::Unavailable("the agent is not connected".into()),
            PillarError::UnknownPillar { .. } => {
                Failure::Unavailable("the agent does not provide updates".into())
            }
            PillarError::TierNotAllowed { .. } => {
                Failure::Denied("This action needs the agent.".into())
            }
            PillarError::Rejected { code, message } => {
                if code.to_ascii_lowercase().contains("permission") {
                    Failure::Denied(message)
                } else {
                    Failure::Failed(message)
                }
            }
            PillarError::BadRequest { message } | PillarError::Failed { message } => {
                Failure::Failed(message)
            }
        }
    }
}

/// One message of the status subscription.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamMessage {
    Status(Box<UpdateStatus>),
    Degraded(String),
    Ignored,
}

impl StreamMessage {
    /// Parses a serialised `PillarMessage`.
    pub fn parse(data: &Value) -> Self {
        match data.get("kind").and_then(Value::as_str) {
            Some("event") => data
                .get("data")
                .and_then(|payload| serde_json::from_value::<Event>(payload.clone()).ok())
                .map_or(StreamMessage::Ignored, |Event::Status(status)| {
                    StreamMessage::Status(Box::new(status))
                }),
            Some("degraded") => StreamMessage::Degraded(
                data.get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("degraded")
                    .to_owned(),
            ),
            _ => StreamMessage::Ignored,
        }
    }
}

#[derive(Clone)]
pub struct UpdatesClient {
    host: Arc<HostHandle>,
}

impl UpdatesClient {
    pub fn new(host: Arc<HostHandle>) -> Self {
        Self { host }
    }

    async fn call(&self, command: Command) -> Result<Response, Failure> {
        let value = serde_json::to_value(&command).map_err(|e| Failure::Failed(e.to_string()))?;
        decode_reply(self.host.request(PILLAR, value).await)
    }

    pub async fn status(self) -> Result<Box<UpdateStatus>, Failure> {
        status_of(self.call(Command::Read(ReadCommand::Status)).await?)
    }

    pub async fn settings(self) -> Result<UpdateSettings, Failure> {
        settings_of(self.call(Command::Read(ReadCommand::Settings)).await?)
    }

    pub async fn check_now(self) -> Result<Box<UpdateStatus>, Failure> {
        status_of(
            self.call(Command::Configure(ConfigureCommand::CheckNow))
                .await?,
        )
    }

    pub async fn set_settings(self, settings: UpdateSettings) -> Result<UpdateSettings, Failure> {
        settings_of(
            self.call(Command::Configure(ConfigureCommand::SetSettings(settings)))
                .await?,
        )
    }

    pub async fn install(self, version: String) -> Result<Box<UpdateStatus>, Failure> {
        status_of(
            self.call(Command::Configure(ConfigureCommand::Install { version }))
                .await?,
        )
    }

    /// Opens the status topic; the id identifies its [`StreamMessage`]s.
    pub fn subscribe(&self, owner: &str) -> Result<u64, Failure> {
        let value =
            serde_json::to_value(Topic::Status).map_err(|e| Failure::Failed(e.to_string()))?;
        Ok(self.host.subscribe(owner, PILLAR, value)?)
    }

    pub fn unsubscribe(&self, id: u64) {
        self.host.unsubscribe(id);
    }
}

impl std::fmt::Debug for UpdatesClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("UpdatesClient")
    }
}

/// Decodes a pillar reply into the updates `Response`.
pub fn decode_reply(reply: Result<PillarReply, PillarError>) -> Result<Response, Failure> {
    match reply? {
        PillarReply::Ok { data, .. } => {
            serde_json::from_value(data).map_err(|e| Failure::Failed(e.to_string()))
        }
        PillarReply::Degraded { reason } => Err(Failure::Unavailable(reason)),
    }
}

fn status_of(response: Response) -> Result<Box<UpdateStatus>, Failure> {
    match response {
        Response::Status(status) => Ok(status),
        Response::Settings(_) => Err(Failure::Failed(
            "The agent did not report update status.".into(),
        )),
    }
}

fn settings_of(response: Response) -> Result<UpdateSettings, Failure> {
    match response {
        Response::Settings(settings) => Ok(settings),
        Response::Status(_) => Err(Failure::Failed(
            "The agent did not report the update settings.".into(),
        )),
    }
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
            data: serde_json::to_value(Response::Settings(UpdateSettings::default())).unwrap(),
        };
        assert_eq!(
            decode_reply(Ok(ok)),
            Ok(Response::Settings(UpdateSettings::default()))
        );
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
    fn permission_refusals_become_denied() {
        let denied = PillarError::Rejected {
            code: "PermissionDenied".into(),
            message: "no".into(),
        };
        assert!(matches!(Failure::from(denied), Failure::Denied(_)));
        let other = PillarError::Rejected {
            code: "busy".into(),
            message: "no".into(),
        };
        assert!(matches!(Failure::from(other), Failure::Failed(_)));
    }

    #[test]
    fn stream_messages_parse() {
        let status = UpdateStatus {
            current: "1.0.0".into(),
            ..UpdateStatus::default()
        };
        let event = serde_json::to_value(Event::Status(status.clone())).unwrap();
        assert_eq!(
            StreamMessage::parse(&json!({ "kind": "event", "source": "agent", "data": event })),
            StreamMessage::Status(Box::new(status))
        );
        assert_eq!(
            StreamMessage::parse(&json!({ "kind": "degraded", "reason": "r" })),
            StreamMessage::Degraded("r".into())
        );
        assert_eq!(StreamMessage::parse(&json!({})), StreamMessage::Ignored);
    }

    #[test]
    fn mismatched_responses_fail() {
        assert!(status_of(Response::Settings(UpdateSettings::default())).is_err());
        assert!(settings_of(Response::Status(Box::default())).is_err());
    }
}
