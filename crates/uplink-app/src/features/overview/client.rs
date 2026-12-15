//! Reads and subscriptions the overview needs from the resources, network, reachability,
//! alerts, events and installs pillars.

use std::sync::Arc;

use uplink_host::ipc::HostHandle;
use uplink_proto::alerts::{self, AlertRecord};
use uplink_proto::events::{self, EventListQuery, EventRecord};
use uplink_proto::installs::{self, InstallEvent};
use uplink_proto::network::{self, LiveView};
use uplink_proto::query::{EventQuery, TimeRange};
use uplink_proto::reachability::{self, TargetStatus};
use uplink_proto::resources::{self, ResourceSnapshot};

use super::recent::{
    RECENT_EVENTS_LIMIT, RECENT_EVENTS_LOOKBACK_MS, RECENT_EVENTS_MIN_CRITICALITY,
    RECENT_INSTALLS_LIMIT, RECENT_INSTALLS_LOOKBACK_MS,
};
use crate::client::PillarClient;
pub use crate::client::{Failure, StreamMessage};
use uplink_core::time::now_unix_ms;

pub const LIVE_INTERVAL_MS: u32 = 1000;
const ALERT_LOOKBACK_MS: i64 = 90 * 24 * 60 * 60 * 1000;
const ALERT_LIMIT: u32 = 20;

#[derive(Clone)]
pub struct OverviewClient {
    pillar: PillarClient,
}

impl OverviewClient {
    pub fn new(host: Arc<HostHandle>) -> Self {
        Self {
            pillar: PillarClient::new(host),
        }
    }

    pub async fn resource_snapshot(self) -> Result<ResourceSnapshot, Failure> {
        let command = resources::Command::Read(resources::ReadCommand::Snapshot);
        match self.pillar.request(command).await? {
            resources::Response::Snapshot(snapshot) => Ok(*snapshot),
            other => Err(Failure::unexpected(resources::PILLAR, &other)),
        }
    }

    pub async fn network_live(self) -> Result<LiveView, Failure> {
        let command = network::Command::Read(network::ReadCommand::Live);
        match self.pillar.request(command).await? {
            network::Response::Live(live) => Ok(live),
            other => Err(Failure::unexpected(network::PILLAR, &other)),
        }
    }

    pub async fn targets(self) -> Result<Vec<TargetStatus>, Failure> {
        let command = reachability::Command::Read(reachability::ReadCommand::Targets);
        match self.pillar.request(command).await? {
            reachability::Response::Targets(targets) => Ok(targets),
            other => Err(Failure::unexpected(reachability::PILLAR, &other)),
        }
    }

    /// Recent alerts, newest first.
    pub async fn alerts(self) -> Result<Vec<AlertRecord>, Failure> {
        let now = now_i64();
        let command = alerts::Command::Read(alerts::ReadCommand::Alerts {
            query: EventQuery::new(TimeRange::new(now - ALERT_LOOKBACK_MS, now), ALERT_LIMIT),
            state: None,
        });
        match self.pillar.request(command).await? {
            alerts::Response::Alerts(records) => Ok(records),
            other => Err(Failure::unexpected(alerts::PILLAR, &other)),
        }
    }

    /// Recent events above the Log level, newest first.
    pub async fn events(self) -> Result<Vec<EventRecord>, Failure> {
        let now = now_i64();
        let mut query = EventListQuery::new(
            TimeRange::new(now - RECENT_EVENTS_LOOKBACK_MS, now),
            RECENT_EVENTS_LIMIT,
        );
        query.min_criticality = Some(RECENT_EVENTS_MIN_CRITICALITY);
        let command = events::Command::Read(events::ReadCommand::List(query));
        match self.pillar.request(command).await? {
            events::Response::Events(records) => Ok(records),
            other => Err(Failure::unexpected(events::PILLAR, &other)),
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
        match self.pillar.request(command).await? {
            installs::Response::Events(events) => Ok(events),
            other => Err(Failure::unexpected(installs::PILLAR, &other)),
        }
    }

    /// The `subscribe_*` methods return `None` when opening failed (already logged); the
    /// overview retries on the next connection.
    pub fn subscribe_resources(&self, owner: &str) -> Option<u64> {
        self.pillar.subscription_id(
            owner,
            &resources::Topic::Snapshot {
                interval_ms: LIVE_INTERVAL_MS,
                include_processes: false,
            },
        )
    }

    pub fn subscribe_network(&self, owner: &str) -> Option<u64> {
        self.pillar.subscription_id(
            owner,
            &network::Topic::Live {
                interval_ms: LIVE_INTERVAL_MS,
            },
        )
    }

    pub fn subscribe_runs(&self, owner: &str) -> Option<u64> {
        self.pillar
            .subscription_id(owner, &reachability::Topic::Runs { target_id: None })
    }

    pub fn subscribe_alerts(&self, owner: &str) -> Option<u64> {
        self.pillar
            .subscription_id(owner, &alerts::Topic::Lifecycle)
    }

    pub fn subscribe_events(&self, owner: &str) -> Option<u64> {
        self.pillar.subscription_id(owner, &events::Topic::Stream)
    }

    pub fn subscribe_installs(&self, owner: &str) -> Option<u64> {
        self.pillar.subscription_id(owner, &installs::Topic::Events)
    }

    pub fn unsubscribe(&self, id: u64) {
        self.pillar.unsubscribe(id);
    }
}

impl std::fmt::Debug for OverviewClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OverviewClient")
    }
}

fn now_i64() -> i64 {
    now_unix_ms()
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use uplink_host::ipc::PillarError;
    use uplink_proto::alerts::Event;

    use super::*;
    use crate::client::decode_reply;

    #[test]
    fn degraded_and_error_messages_parse() {
        let degraded: StreamMessage<Event> =
            StreamMessage::parse(&json!({ "kind": "degraded", "reason": "no agent" }));
        assert_eq!(degraded, StreamMessage::Degraded("no agent".into()));

        let error: StreamMessage<Event> = StreamMessage::parse(
            &json!({ "kind": "error", "error": { "kind": "notConnected", "message": "gone" } }),
        );
        assert_eq!(error, StreamMessage::Error(Failure::NotConnected));
    }

    #[test]
    fn unknown_kinds_are_ignored() {
        let ignored: StreamMessage<Event> = StreamMessage::parse(&json!({ "kind": "other" }));
        assert_eq!(ignored, StreamMessage::Ignored);
    }

    #[test]
    fn a_permission_refusal_is_denied() {
        let denied = Err(PillarError::Rejected {
            code: "PermissionDenied".into(),
            message: "no".into(),
        });
        assert_eq!(
            decode_reply::<alerts::Response>(alerts::PILLAR, denied),
            Err(Failure::Denied)
        );
    }
}
