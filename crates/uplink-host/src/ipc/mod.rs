//! IPC client and pillar routing.
//!
//! [`HostHandle`] is the single entry point the UI holds: it owns the agent
//! client ([`client::IpcClient`]) and the pillar router ([`pillars`]) and
//! pushes everything asynchronous through [`HostEvents`]:
//!
//! - [`HostEvent::Connection`] - `ConnectionStatus` on every change.
//! - [`HostEvent::Agent`] - `AgentStatus` pushed while connected.
//! - [`HostEvent::ChangeUnconfirmed`] - a change got no answer.
//! - [`HostEvent::PillarMode`] - on every agent connect/disconnect.
//! - [`HostEvent::Pillar`] - one serialised [`pillars::PillarMessage`] per
//!   subscription event, keyed by the subscription id.

pub mod client;
pub mod outage;
pub mod pillars;

use std::sync::Arc;

use serde_json::Value;
use tokio::sync::watch;
use uplink_core::tier::PermissionTier;
use uplink_proto::agent::{AgentStatus, LogLevel};
use uplink_proto::client::ConnectionStatus;

pub use self::client::{IpcClient, IpcCommandError};
pub use self::pillars::{PillarError, PillarMessage, PillarReply, RouteMode};
use self::pillars::{PillarRouter, SubscriptionSink};
use crate::events::{HostEvent, HostEvents};

/// Turns subscription messages into [`HostEvent::Pillar`] events.
struct EventSink {
    subscription: u64,
    events: Arc<dyn HostEvents>,
    /// Each message supersedes the previous one, so a backlog may keep only the latest.
    snapshot: bool,
}

impl SubscriptionSink for EventSink {
    fn send(&self, message: PillarMessage) -> bool {
        match serde_json::to_value(&message) {
            Ok(data) if self.snapshot => {
                self.events.emit_snapshot(self.subscription, data);
                true
            }
            Ok(data) => {
                self.events.emit(HostEvent::Pillar {
                    subscription: self.subscription,
                    data,
                });
                true
            }
            Err(_) => false,
        }
    }
}

/// Periodic or current-value topics, as opposed to ordered event streams.
fn is_snapshot_topic(topic: &Value) -> bool {
    let name = match topic {
        Value::String(name) => name.as_str(),
        Value::Object(map) => map.keys().next().map_or("", String::as_str),
        _ => "",
    };
    matches!(name, "Snapshot" | "Live" | "UnreadCount" | "Status")
}

/// Everything the UI needs from the host core: agent calls, pillar requests
/// and subscriptions.
pub struct HostHandle {
    ipc: Arc<IpcClient>,
    router: Arc<PillarRouter>,
    events: Arc<dyn HostEvents>,
}

impl HostHandle {
    /// Starts the agent client, the pillar router and their event
    /// forwarders. Must be called inside a tokio runtime.
    pub fn start(events: Arc<dyn HostEvents>) -> Self {
        let ipc = IpcClient::start(Arc::clone(&events));
        let router = pillars::start(&ipc, Arc::clone(&events));
        Self {
            ipc,
            router,
            events,
        }
    }

    pub fn ipc(&self) -> &IpcClient {
        &self.ipc
    }

    pub fn connection_status(&self) -> ConnectionStatus {
        self.ipc.status()
    }

    pub fn watch_connection(&self) -> watch::Receiver<ConnectionStatus> {
        self.ipc.watch_status()
    }

    pub async fn agent_status(&self) -> Result<AgentStatus, IpcCommandError> {
        self.ipc.agent_status().await
    }

    pub async fn set_agent_log_level(&self, level: LogLevel) -> Result<(), IpcCommandError> {
        let result = self.ipc.set_log_level(level).await;
        if result == Err(IpcCommandError::OutcomeUnknown) {
            self.events.emit(HostEvent::ChangeUnconfirmed);
        }
        result
    }

    /// Sends one command (`command` is the pillar's generated `Command` JSON).
    pub async fn request(&self, pillar: &str, command: Value) -> Result<PillarReply, PillarError> {
        let reply = self.router.request(pillar, command).await;
        if reply == Err(PillarError::OutcomeUnknown) {
            self.events.emit(HostEvent::ChangeUnconfirmed);
        }
        reply
    }

    /// Tier of `command` for `pillar` (validates its shape); lets a caller
    /// apply its own policy before [`Self::request`].
    pub fn command_tier(
        &self,
        pillar: &str,
        command: &Value,
    ) -> Result<PermissionTier, PillarError> {
        self.router.command_tier(pillar, command)
    }

    /// Tier of `topic` for `pillar` (validates its shape).
    pub fn topic_tier(&self, pillar: &str, topic: &Value) -> Result<PermissionTier, PillarError> {
        self.router.topic_tier(pillar, topic)
    }

    /// Streams `topic` (the pillar's generated `Topic` JSON) as
    /// [`HostEvent::Pillar`] events and returns the subscription id. `owner`
    /// groups subscriptions for [`Self::close_owner`].
    pub fn subscribe(&self, owner: &str, pillar: &str, topic: Value) -> Result<u64, PillarError> {
        let events = Arc::clone(&self.events);
        let snapshot = is_snapshot_topic(&topic);
        self.router
            .subscribe_with(owner, pillar, topic, |subscription| EventSink {
                subscription,
                events,
                snapshot,
            })
    }

    /// `false` when `id` was not active.
    pub fn unsubscribe(&self, id: u64) -> bool {
        self.router.unsubscribe(id)
    }

    /// The owner that opened subscription `id`, `None` once it ended.
    pub fn subscription_owner(&self, id: u64) -> Option<String> {
        self.router.subscription_owner(id)
    }

    /// Ends every subscription opened by `owner`; returns how many ended.
    pub fn close_owner(&self, owner: &str) -> usize {
        self.router.close_owner(owner)
    }

    /// Current route (also pushed as [`HostEvent::PillarMode`]).
    pub fn mode(&self) -> RouteMode {
        self.router.mode()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn only_periodic_and_current_value_topics_coalesce() {
        assert!(is_snapshot_topic(
            &json!({ "Snapshot": { "interval_ms": 1000 } })
        ));
        assert!(is_snapshot_topic(
            &json!({ "Live": { "interval_ms": 1000 } })
        ));
        assert!(is_snapshot_topic(&json!("UnreadCount")));
        assert!(is_snapshot_topic(&json!("Status")));
        assert!(!is_snapshot_topic(&json!("Stream")));
        assert!(!is_snapshot_topic(&json!("Activity")));
        assert!(!is_snapshot_topic(&json!("Events")));
        assert!(!is_snapshot_topic(
            &json!({ "Runs": { "target_id": null } })
        ));
    }
}
