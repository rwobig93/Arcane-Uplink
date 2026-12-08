//! Typed access to the `network` pillar over the host bridge.

use std::sync::Arc;

use serde_json::Value;
use uplink_host::ipc::{HostHandle, RouteMode};
use uplink_proto::agent::{self, GeoIpView};
use uplink_proto::events::{
    Command as EventsCommand, EventKind, EventListQuery, EventRecord, ReadCommand as EventsRead,
    Response as EventsResponse, PILLAR as EVENTS_PILLAR,
};
use uplink_proto::network::{
    AppRef, Command, Event, FlowTable, FlowTableQuery, MapActivity, MapActivityQuery, MapSnapshot,
    MapSnapshotQuery, ReadCommand, Response, Topic, TrafficHistory, PILLAR,
};
use uplink_proto::query::{EventQuery, HistoryQuery, TimeRange, UnixMs};

pub use crate::client::Failure;
use crate::client::PillarClient;

/// The live view cadence the screen subscribes with.
pub const LIVE_INTERVAL_MS: u32 = 1000;

/// One message of a network subscription.
pub type StreamMessage = crate::client::StreamMessage<Event>;

/// The route that produced a serialised `PillarMessage`.
pub fn stream_source(data: &Value) -> RouteMode {
    match data.get("source").and_then(Value::as_str) {
        Some("fallback") => RouteMode::Fallback,
        _ => RouteMode::Agent,
    }
}

/// First-seen events from the event log.
#[derive(Debug, Clone, PartialEq)]
pub struct FirstSeenHistory {
    pub records: Vec<EventRecord>,
    /// `false` when both event kinds are switched off in the event settings.
    pub recorded: bool,
    /// The range the events were requested for.
    pub range: TimeRange,
}

/// Events of the first-seen kinds inside `range`, newest first.
fn first_seen_query(range: TimeRange, limit: u32) -> EventListQuery {
    let mut query = EventListQuery::new(range, limit);
    query.kinds = vec![
        EventKind::NetworkFirstSeen,
        EventKind::NetworkServiceFirstSeen,
    ];
    query
}

#[derive(Clone)]
pub struct NetworkClient {
    pillar: PillarClient,
}

impl NetworkClient {
    pub fn new(host: Arc<HostHandle>) -> Self {
        Self {
            pillar: PillarClient::new(host),
        }
    }

    /// Every app with traffic in the query's range, sorted by name.
    pub async fn apps(self, query: EventQuery) -> Result<Vec<AppRef>, Failure> {
        let command = Command::Read(ReadCommand::Apps { query });
        match self.pillar.request(command).await? {
            Response::Apps(apps) => Ok(apps),
            other => Err(Failure::unexpected(PILLAR, &other)),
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
        match self.pillar.request(command).await? {
            Response::TrafficHistory(history) => Ok(history),
            other => Err(Failure::unexpected(PILLAR, &other)),
        }
    }

    /// The endpoints active in the `window_ms` before `at`, busiest first, at most `limit`.
    pub async fn map_snapshot(
        self,
        at: UnixMs,
        window_ms: u32,
        limit: u32,
    ) -> Result<MapSnapshot, Failure> {
        let query = MapSnapshotQuery::new(at, window_ms, limit);
        let command = Command::Read(ReadCommand::MapSnapshot { query });
        map_snapshot_reply(self.pillar.request(command).await?)
    }

    /// Traffic and endpoint count per bucket over `range`, at most `max_points` buckets.
    pub async fn map_activity(
        self,
        range: TimeRange,
        max_points: u32,
    ) -> Result<MapActivity, Failure> {
        let query = MapActivityQuery::new(range, max_points);
        let command = Command::Read(ReadCommand::MapActivity { query });
        map_activity_reply(self.pillar.request(command).await?)
    }

    /// The endpoints active over `range`, busiest first, at most `limit`, for one app when
    /// `app_identity_id` is set.
    pub async fn flow_table(
        self,
        range: TimeRange,
        app_identity_id: Option<String>,
        limit: u32,
    ) -> Result<FlowTable, Failure> {
        let query = FlowTableQuery::new(range, app_identity_id, limit);
        let command = Command::Read(ReadCommand::FlowTable { query });
        flow_table_reply(self.pillar.request(command).await?)
    }

    /// The newest first-seen events inside `range` and whether that event kind is recorded at all.
    pub async fn first_seen_history(
        self,
        range: TimeRange,
        limit: u32,
    ) -> Result<FirstSeenHistory, Failure> {
        let query = first_seen_query(range, limit);
        let records = match self
            .pillar
            .request(EventsCommand::Read(EventsRead::List(query)))
            .await?
        {
            EventsResponse::Events(records) => records,
            other => return Err(Failure::unexpected(EVENTS_PILLAR, &other)),
        };
        let recorded = match self
            .pillar
            .request(EventsCommand::Read(EventsRead::Settings))
            .await
        {
            Ok(EventsResponse::Settings(settings)) => {
                settings.effective(&EventKind::NetworkFirstSeen).enabled
                    || settings
                        .effective(&EventKind::NetworkServiceFirstSeen)
                        .enabled
            }
            _ => true,
        };
        Ok(FirstSeenHistory {
            records,
            recorded,
            range,
        })
    }

    /// The GeoIP download setting and the database state right now.
    pub async fn geoip(self) -> Result<GeoIpView, Failure> {
        let command = agent::Command::Read(agent::ReadCommand::Geoip);
        geoip_view(self.pillar.request(command).await?)
    }

    pub async fn set_geoip_download(self, enabled: bool) -> Result<GeoIpView, Failure> {
        let command =
            agent::Command::Configure(agent::ConfigureCommand::SetGeoipDownload { enabled });
        geoip_view(self.pillar.request(command).await?)
    }

    /// Starts a database download. The reply says `Updating`; the outcome follows on the
    /// activity topic as a capabilities change.
    pub async fn refresh_geoip(self) -> Result<GeoIpView, Failure> {
        let command = agent::Command::Configure(agent::ConfigureCommand::RefreshGeoip);
        geoip_view(self.pillar.request(command).await?)
    }

    pub fn unsubscribe(&self, id: u64) {
        self.pillar.unsubscribe(id);
    }

    /// Opens a topic; the id identifies its [`StreamMessage`]s. `None` means opening failed
    /// (already logged).
    pub fn subscribe(&self, owner: &str, topic: &Topic) -> Option<u64> {
        self.pillar.subscription_id(owner, topic)
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn map_snapshot_reply(response: Response) -> Result<MapSnapshot, Failure> {
    match response {
        Response::MapSnapshot(snapshot) => Ok(snapshot),
        other => Err(Failure::unexpected(PILLAR, &other)),
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn map_activity_reply(response: Response) -> Result<MapActivity, Failure> {
    match response {
        Response::MapActivity(activity) => Ok(activity),
        other => Err(Failure::unexpected(PILLAR, &other)),
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn flow_table_reply(response: Response) -> Result<FlowTable, Failure> {
    match response {
        Response::FlowTable(table) => Ok(table),
        other => Err(Failure::unexpected(PILLAR, &other)),
    }
}

fn geoip_view(response: agent::Response) -> Result<GeoIpView, Failure> {
    match response {
        agent::Response::Geoip(view) => Ok(view),
        other => Err(Failure::unexpected(agent::PILLAR, &other)),
    }
}

/// The connected service does not implement the call (an older build), as opposed to failing it.
pub fn is_unimplemented(failure: &Failure) -> bool {
    match failure {
        Failure::Rejected { code, .. } => code == "Unimplemented",
        Failure::Unsupported { .. } => true,
        _ => false,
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
    use uplink_host::ipc::{PillarError, PillarReply};
    use uplink_proto::network::{CollectionMode, NetworkCapabilities};

    use super::*;
    use crate::client::decode_reply;

    #[test]
    fn replies_decode_into_responses() {
        let ok = PillarReply::Ok {
            source: RouteMode::Agent,
            data: serde_json::to_value(Response::Ack).unwrap(),
        };
        assert_eq!(decode_reply::<Response>(PILLAR, Ok(ok)), Ok(Response::Ack));
        assert_eq!(
            decode_reply::<Response>(PILLAR, Ok(PillarReply::Degraded { reason: "x".into() })),
            Err(Failure::NotConnected)
        );
    }

    #[test]
    fn geoip_replies_decode_and_old_services_are_recognised() {
        let view = GeoIpView::default();
        assert_eq!(geoip_view(agent::Response::Geoip(view.clone())), Ok(view));
        assert_eq!(
            geoip_view(agent::Response::Ack),
            Err(Failure::UnexpectedReply)
        );
        assert!(is_unimplemented(&Failure::rejected("Unimplemented", "x")));
        assert!(!is_unimplemented(&Failure::rejected("BadRequest", "x")));
        assert!(!is_unimplemented(&Failure::NotConnected));
    }

    #[test]
    fn map_replies_accept_their_own_variant_and_refuse_any_other() {
        let snapshot = MapSnapshot {
            at_unix_ms: 1,
            window_ms: 60_000,
            flows: Vec::new(),
            total_endpoints: 0,
            truncated: false,
            oldest_unix_ms: None,
        };
        let activity = MapActivity {
            bucket_ms: 60_000,
            points: Vec::new(),
            oldest_unix_ms: None,
        };
        assert_eq!(
            map_snapshot_reply(Response::MapSnapshot(snapshot.clone())),
            Ok(snapshot)
        );
        assert_eq!(
            map_activity_reply(Response::MapActivity(activity.clone())),
            Ok(activity.clone())
        );
        assert_eq!(
            map_snapshot_reply(Response::MapActivity(activity)),
            Err(Failure::UnexpectedReply)
        );
        assert_eq!(
            map_activity_reply(Response::Ack),
            Err(Failure::UnexpectedReply)
        );
    }

    #[test]
    fn the_first_seen_query_covers_the_range_and_only_that_kind() {
        let range = TimeRange::new(1_000, 9_000);
        let query = first_seen_query(range, 5_000);
        assert_eq!(query.range, range);
        assert_eq!(query.limit, 5_000);
        assert_eq!(
            query.kinds,
            vec![
                EventKind::NetworkFirstSeen,
                EventKind::NetworkServiceFirstSeen
            ]
        );
    }

    #[test]
    fn a_permission_refusal_is_denied() {
        let denied = Err(PillarError::Rejected {
            code: "PermissionDenied".into(),
            message: "no".into(),
        });
        assert_eq!(
            decode_reply::<Response>(PILLAR, denied),
            Err(Failure::Denied)
        );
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
            geoip: Default::default(),
        };
        let event = serde_json::to_value(Event::CapabilitiesChanged(caps.clone())).unwrap();
        let data = json!({ "kind": "event", "source": "fallback", "data": event });
        assert_eq!(stream_source(&data), RouteMode::Fallback);
        assert_eq!(
            stream_source(&json!({ "kind": "event", "source": "agent" })),
            RouteMode::Agent
        );
        assert_eq!(
            StreamMessage::parse(&data),
            StreamMessage::Event(Event::CapabilitiesChanged(caps))
        );
        assert_eq!(
            StreamMessage::parse(&json!({ "kind": "degraded", "reason": "r" })),
            StreamMessage::Degraded("r".into())
        );
        assert_eq!(
            StreamMessage::parse(&json!({ "kind": "error", "error": { "kind": "notConnected" } })),
            StreamMessage::Error(Failure::NotConnected)
        );
        assert_eq!(StreamMessage::parse(&json!({})), StreamMessage::Ignored);
    }
}
