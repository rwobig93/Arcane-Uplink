//! Typed access to the `events` pillar.

use std::sync::Arc;

use uplink_host::ipc::HostHandle;
use uplink_proto::events::{
    Command, ConfigureCommand, Event, EventListQuery, EventRecord, EventSettings, ReadCommand,
    Response, Topic, WatchGuard, PILLAR,
};

pub use crate::client::Failure;
use crate::client::PillarClient;

/// One message of an events subscription.
pub type StreamMessage = crate::client::StreamMessage<Event>;

#[derive(Debug, Clone)]
pub struct EventsClient {
    pillar: PillarClient,
}

impl EventsClient {
    pub fn new(host: Arc<HostHandle>) -> Self {
        Self {
            pillar: PillarClient::new(host),
        }
    }

    pub async fn list(self, query: EventListQuery) -> Result<Vec<EventRecord>, Failure> {
        match self.read(ReadCommand::List(query)).await? {
            Response::Events(records) => Ok(records),
            other => Err(Failure::unexpected(PILLAR, &other)),
        }
    }

    pub async fn unread_count(self) -> Result<u32, Failure> {
        match self.read(ReadCommand::UnreadCount).await? {
            Response::UnreadCount(count) => Ok(count),
            other => Err(Failure::unexpected(PILLAR, &other)),
        }
    }

    pub async fn mark_read(self, ids: Vec<i64>) -> Result<(), Failure> {
        self.acknowledged(ConfigureCommand::MarkRead { ids }).await
    }

    pub async fn mark_unread(self, ids: Vec<i64>) -> Result<(), Failure> {
        self.acknowledged(ConfigureCommand::MarkUnread { ids })
            .await
    }

    pub async fn mark_all_read(self, up_to_id: i64) -> Result<(), Failure> {
        self.acknowledged(ConfigureCommand::MarkAllRead { up_to_id })
            .await
    }

    pub async fn settings(self) -> Result<EventSettings, Failure> {
        stored_settings(self.read(ReadCommand::Settings).await?)
    }

    /// Returns the settings as the agent stored them.
    pub async fn set_settings(self, settings: EventSettings) -> Result<EventSettings, Failure> {
        stored_settings(
            self.pillar
                .request(Command::Configure(ConfigureCommand::SetSettings(settings)))
                .await?,
        )
    }

    /// Changes the watched paths and the System file changed setting, which need
    /// administrator rights. Returns the settings as the agent stored them.
    pub async fn set_watch_paths(self, guard: WatchGuard) -> Result<EventSettings, Failure> {
        stored_settings(
            self.pillar
                .request(Command::Configure(ConfigureCommand::SetWatchPaths(guard)))
                .await?,
        )
    }

    /// Opens an events topic for `owner`; `None` means it failed (already logged).
    pub fn subscribe(&self, owner: &str, topic: &Topic) -> Option<u64> {
        self.pillar.subscription_id(owner, topic)
    }

    async fn read(&self, command: ReadCommand) -> Result<Response, Failure> {
        self.pillar.request(Command::Read(command)).await
    }

    async fn acknowledged(&self, command: ConfigureCommand) -> Result<(), Failure> {
        match self.pillar.request(Command::Configure(command)).await? {
            Response::Ack => Ok(()),
            other => Err(Failure::unexpected(PILLAR, &other)),
        }
    }
}

fn stored_settings(response: Response) -> Result<EventSettings, Failure> {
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
    fn a_settings_reply_is_the_stored_value_and_ack_is_not() {
        let stored = EventSettings::default();
        assert_eq!(
            stored_settings(Response::Settings(stored.clone())),
            Ok(stored)
        );
        assert_eq!(
            stored_settings(Response::Ack),
            Err(Failure::UnexpectedReply)
        );
    }

    #[test]
    fn stream_messages_carry_events() {
        let event = serde_json::to_value(Event::UnreadCount(2)).unwrap();
        assert_eq!(
            StreamMessage::parse(&json!({ "kind": "event", "source": "agent", "data": event })),
            StreamMessage::Event(Event::UnreadCount(2))
        );
        assert!(matches!(
            StreamMessage::parse(&json!({ "kind": "error", "error": { "kind": "notConnected" } })),
            StreamMessage::Error(Failure::NotConnected)
        ));
        assert_eq!(StreamMessage::parse(&json!({})), StreamMessage::Ignored);
    }
}
