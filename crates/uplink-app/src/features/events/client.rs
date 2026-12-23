//! Typed access to the `events` pillar.

use std::sync::Arc;

use uplink_host::ipc::HostHandle;
use uplink_proto::events::{
    Command, ConfigureCommand, Event, EventKind, EventListQuery, EventRecord, EventSettings,
    ExcludedMode, ReadCommand, Response, Topic, WatchGuard, PILLAR,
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

    /// Sets what an exclusion does to the events it matches, from the settings as the service
    /// stores them now. Takes the privileged route while a System file changed exclusion exists.
    pub async fn set_excluded_mode(self, mode: ExcludedMode) -> Result<EventSettings, Failure> {
        let current = self.clone().settings().await?;
        match ModeChange::plan(current, mode) {
            ModeChange::Settings(settings) => self.set_settings(settings).await,
            ModeChange::Privileged(guard) => self.set_watch_paths(guard).await,
        }
    }

    /// Whether changing the excluded mode of `settings` needs administrator approval.
    pub fn mode_change_needs_approval(settings: &EventSettings) -> bool {
        ModeChange::needs_approval(settings)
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

/// The request that changes the excluded mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModeChange {
    /// `SetSettings` with the stored settings and the new mode.
    Settings(EventSettings),
    /// `SetWatchPaths` carrying the mode alone; the service refuses a mode change in
    /// `SetSettings` while System file changed has exclusions.
    Privileged(WatchGuard),
}

impl ModeChange {
    pub fn plan(mut current: EventSettings, mode: ExcludedMode) -> Self {
        if Self::needs_approval(&current) {
            return Self::Privileged(WatchGuard {
                excluded_mode: Some(mode),
                ..WatchGuard::default()
            });
        }
        current.excluded_mode = mode;
        Self::Settings(current)
    }

    /// Whether a mode change has to be approved by an administrator.
    pub fn needs_approval(settings: &EventSettings) -> bool {
        !settings
            .exclusions_for(&EventKind::SystemFileChanged)
            .is_empty()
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

    fn with_system_file_exclusion() -> EventSettings {
        EventSettings::default().with_exclusion(
            &EventKind::SystemFileChanged,
            uplink_proto::events::EntityExclusion::new("C:\\Windows\\a.dll", "a.dll", None),
        )
    }

    #[test]
    fn without_system_file_exclusions_the_mode_goes_through_set_settings_alone() {
        let current = EventSettings::default();
        let ModeChange::Settings(sent) = ModeChange::plan(current.clone(), ExcludedMode::Ignore)
        else {
            panic!("expected SetSettings");
        };
        assert_eq!(sent.excluded_mode, ExcludedMode::Ignore);
        let mut expected = current;
        expected.excluded_mode = ExcludedMode::Ignore;
        assert_eq!(sent, expected);
    }

    #[test]
    fn with_system_file_exclusions_only_the_mode_goes_through_set_watch_paths() {
        let current = with_system_file_exclusion();
        assert!(ModeChange::needs_approval(&current));
        assert_eq!(
            ModeChange::plan(current, ExcludedMode::Ignore),
            ModeChange::Privileged(WatchGuard {
                excluded_mode: Some(ExcludedMode::Ignore),
                ..WatchGuard::default()
            })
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
