//! Typed access to the `updates` pillar.

use std::sync::Arc;

use uplink_host::ipc::HostHandle;
use uplink_proto::updates::{
    Command, ConfigureCommand, Event, ReadCommand, Response, Topic, UpdateSettings, UpdateStatus,
    PILLAR,
};

pub use crate::client::Failure;
use crate::client::PillarClient;

/// One message of the status subscription.
pub type StreamMessage = crate::client::StreamMessage<Event>;

#[derive(Debug, Clone)]
pub struct UpdatesClient {
    pillar: PillarClient,
}

impl UpdatesClient {
    pub fn new(host: Arc<HostHandle>) -> Self {
        Self {
            pillar: PillarClient::new(host),
        }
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

    /// Opens the status topic; `None` means it failed (already logged).
    pub fn subscribe(&self, owner: &str) -> Option<u64> {
        self.pillar.subscription_id(owner, &Topic::Status)
    }

    pub fn unsubscribe(&self, id: u64) {
        self.pillar.unsubscribe(id);
    }

    async fn call(&self, command: Command) -> Result<Response, Failure> {
        self.pillar.request(command).await
    }
}

fn status_of(response: Response) -> Result<Box<UpdateStatus>, Failure> {
    match response {
        Response::Status(status) => Ok(status),
        other => Err(Failure::unexpected(PILLAR, &other)),
    }
}

fn settings_of(response: Response) -> Result<UpdateSettings, Failure> {
    match response {
        Response::Settings(settings) => Ok(settings),
        other => Err(Failure::unexpected(PILLAR, &other)),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn status_events_parse() {
        let status = UpdateStatus {
            current: "1.0.0".into(),
            ..UpdateStatus::default()
        };
        let event = serde_json::to_value(Event::Status(status.clone())).unwrap();
        assert_eq!(
            StreamMessage::parse(&json!({ "kind": "event", "source": "agent", "data": event })),
            StreamMessage::Event(Event::Status(status))
        );
        assert_eq!(
            StreamMessage::parse(&json!({ "kind": "degraded", "reason": "r" })),
            StreamMessage::Degraded("r".into())
        );
        assert_eq!(StreamMessage::parse(&json!({})), StreamMessage::Ignored);
    }

    #[test]
    fn mismatched_responses_are_unexpected() {
        assert_eq!(
            status_of(Response::Settings(UpdateSettings::default())),
            Err(Failure::UnexpectedReply)
        );
        assert_eq!(
            settings_of(Response::Status(Box::default())),
            Err(Failure::UnexpectedReply)
        );
    }
}
