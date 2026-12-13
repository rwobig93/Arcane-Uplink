//! Typed access to the `resources` pillar over the host bridge.

use std::sync::Arc;

use uplink_host::ipc::HostHandle;
use uplink_proto::query::{HistoryQuery, TimeRange};
use uplink_proto::resources::{
    Command, CpuSensorStatus, Event, ProcessHistory, ProcessHistoryQuery, ReadCommand, Response,
    SeriesHistory, SeriesKey, Topic, PILLAR,
};

pub use crate::client::Failure;
use crate::client::PillarClient;

/// Cadence of the live snapshot subscription.
pub const LIVE_INTERVAL_MS: u32 = 1000;

/// One message of the live snapshot subscription.
pub type StreamMessage = crate::client::StreamMessage<Event>;

#[derive(Clone)]
pub struct ResourcesClient {
    pillar: PillarClient,
}

impl ResourcesClient {
    pub fn new(host: Arc<HostHandle>) -> Self {
        Self {
            pillar: PillarClient::new(host),
        }
    }

    pub async fn call(&self, command: Command) -> Result<Response, Failure> {
        self.pillar.request(command).await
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
            other => Err(Failure::unexpected(PILLAR, &other)),
        }
    }

    /// Top apps of one metric over `query.range`, bucketed for a chart.
    pub async fn process_history(
        self,
        query: ProcessHistoryQuery,
    ) -> Result<ProcessHistory, Failure> {
        match self
            .call(Command::Read(ReadCommand::ProcessHistory(query)))
            .await?
        {
            Response::ProcessHistory(history) => Ok(history),
            other => Err(Failure::unexpected(PILLAR, &other)),
        }
    }

    /// Makes the agent probe the CPU package sensor now and report its status.
    pub async fn probe_cpu_sensor(self) -> Result<CpuSensorStatus, Failure> {
        match self
            .call(Command::Read(ReadCommand::ProbeCpuSensor))
            .await?
        {
            Response::CpuSensor(status) => Ok(status),
            other => Err(Failure::unexpected(PILLAR, &other)),
        }
    }

    /// Opens the live snapshot topic; the id identifies its [`StreamMessage`]s. The process
    /// table is left out: only the process tab reads it, through its own request.
    pub fn subscribe_snapshots(&self, owner: &str) -> Result<u64, Failure> {
        self.pillar.subscribe(
            owner,
            &Topic::Snapshot {
                interval_ms: LIVE_INTERVAL_MS,
                include_processes: false,
            },
        )
    }

    pub fn unsubscribe(&self, id: u64) {
        self.pillar.unsubscribe(id);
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
    use uplink_host::ipc::{PillarError, PillarReply, RouteMode};

    use super::*;
    use crate::client::decode_reply;
    use crate::features::resources::live::metrics::tests::snapshot;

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
    fn stream_messages_parse() {
        let event = serde_json::to_value(Event::Snapshot(Box::new(snapshot()))).unwrap();
        assert_eq!(
            StreamMessage::parse(&json!({ "kind": "event", "source": "agent", "data": event })),
            StreamMessage::Event(Event::Snapshot(Box::new(snapshot())))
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
