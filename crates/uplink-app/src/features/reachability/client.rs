//! Typed access to the `reachability` pillar over the host bridge.
//!
//! Reachability is agent-only except `Capabilities`: without the agent every other command and
//! topic is degraded, which callers surface as an unavailable [`Failure`] rather than hiding.

use std::sync::Arc;

use uplink_host::ipc::HostHandle;
use uplink_proto::query::{EventQuery, HistoryQuery, SeriesPoint, TimeRange, MAX_EVENTS_LIMIT};
use uplink_proto::reachability::{
    Command, ConfigureCommand, Event, HopStat, IncidentReportDoc, ProbeRun,
    ReachabilityCapabilities, ReachabilityEvent, ReachabilityEventRecord, ReadCommand,
    ReportFormat, Response, Target, TargetStatus, Topic, PILLAR,
};

use super::model::incident_events::EventKey;
use super::model::incident_report::{report_command, ReportFile};
pub use crate::client::Failure;
use crate::client::PillarClient;
use crate::kit::export::ExportOutcome;

/// Runs read per history window; enough for a 30 day window at the default 5 minute trace.
pub const RUNS_LIMIT: u32 = 500;
/// Incident records read per window.
pub const EVENTS_LIMIT: u32 = 200;

/// One message of a reachability subscription.
pub type StreamMessage = crate::client::StreamMessage<Event>;

/// Never hands back anything but a report: saving a file off an unexpected reply would look
/// like a successful export of an empty report.
pub fn report_from_response(
    response: Result<Response, Failure>,
) -> Result<IncidentReportDoc, Failure> {
    match response? {
        Response::IncidentReport(doc) => Ok(doc),
        other => Err(Failure::unexpected(PILLAR, &other)),
    }
}

#[derive(Clone)]
pub struct ReachabilityClient {
    pillar: PillarClient,
}

impl std::fmt::Debug for ReachabilityClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ReachabilityClient")
    }
}

impl ReachabilityClient {
    pub fn new(host: Arc<HostHandle>) -> Self {
        Self {
            pillar: PillarClient::new(host),
        }
    }

    async fn read(&self, command: ReadCommand) -> Result<Response, Failure> {
        self.pillar.request(Command::Read(command)).await
    }

    async fn configure(&self, command: ConfigureCommand) -> Result<(), Failure> {
        match self.pillar.request(Command::Configure(command)).await? {
            Response::Ack => Ok(()),
            other => Err(Failure::unexpected(PILLAR, &other)),
        }
    }

    pub async fn targets(self) -> Result<Vec<TargetStatus>, Failure> {
        match self.read(ReadCommand::Targets).await? {
            Response::Targets(targets) => Ok(targets),
            other => Err(Failure::unexpected(PILLAR, &other)),
        }
    }

    pub async fn capabilities(self) -> Result<ReachabilityCapabilities, Failure> {
        match self.read(ReadCommand::Capabilities).await? {
            Response::Capabilities(capabilities) => Ok(capabilities),
            other => Err(Failure::unexpected(PILLAR, &other)),
        }
    }

    pub async fn runs(self, target_id: String, range: TimeRange) -> Result<Vec<ProbeRun>, Failure> {
        let command = ReadCommand::Runs {
            target_id,
            query: EventQuery::new(range, RUNS_LIMIT),
        };
        match self.read(command).await? {
            Response::Runs(runs) => Ok(runs),
            other => Err(Failure::unexpected(PILLAR, &other)),
        }
    }

    pub async fn latency_history(
        self,
        target_id: String,
        range: TimeRange,
        max_points: u32,
    ) -> Result<Vec<SeriesPoint>, Failure> {
        let command = ReadCommand::LatencyHistory {
            target_id,
            query: HistoryQuery::new(range, max_points),
        };
        match self.read(command).await? {
            Response::LatencyHistory(points) => Ok(points),
            other => Err(Failure::unexpected(PILLAR, &other)),
        }
    }

    /// Per-hop loss and latency over the analyser's window of recent traced runs.
    pub async fn rolling_hops(self, target_id: String) -> Result<Vec<HopStat>, Failure> {
        match self.read(ReadCommand::RollingHops { target_id }).await? {
            Response::RollingHops(hops) => Ok(hops),
            other => Err(Failure::unexpected(PILLAR, &other)),
        }
    }

    /// Incident records for one target or, with `None`, every target.
    pub async fn events(
        self,
        target_id: Option<String>,
        range: TimeRange,
    ) -> Result<Vec<ReachabilityEventRecord>, Failure> {
        let command = ReadCommand::Events {
            target_id,
            query: EventQuery::new(range, EVENTS_LIMIT),
        };
        match self.read(command).await? {
            Response::Events(records) => Ok(records),
            other => Err(Failure::unexpected(PILLAR, &other)),
        }
    }

    /// Every `PathChanged` record of one target in `range`, as deep as one read goes. The agent
    /// has no per-kind filter, so other kinds are dropped here.
    pub async fn path_changes(
        self,
        target_id: String,
        range: TimeRange,
    ) -> Result<Vec<ReachabilityEventRecord>, Failure> {
        let command = ReadCommand::Events {
            target_id: Some(target_id),
            query: EventQuery::new(range, MAX_EVENTS_LIMIT),
        };
        match self.read(command).await? {
            Response::Events(records) => Ok(records
                .into_iter()
                .filter(|r| matches!(r.event, ReachabilityEvent::PathChanged { .. }))
                .collect()),
            other => Err(Failure::unexpected(PILLAR, &other)),
        }
    }

    pub async fn incident_report(
        self,
        key: EventKey,
        format: ReportFormat,
    ) -> Result<IncidentReportDoc, Failure> {
        report_from_response(self.pillar.request(report_command(&key, format)).await)
    }

    pub async fn upsert_target(self, target: Target) -> Result<(), Failure> {
        self.configure(ConfigureCommand::UpsertTarget(target)).await
    }

    pub async fn remove_target(self, target_id: String) -> Result<(), Failure> {
        self.configure(ConfigureCommand::RemoveTarget { target_id })
            .await
    }

    pub async fn run_now(self, target_id: String) -> Result<(), Failure> {
        self.configure(ConfigureCommand::RunNow { target_id }).await
    }

    /// Opens a topic; the id identifies its [`StreamMessage`]s. `None` means opening failed
    /// (already logged). Must run inside the runtime.
    pub fn subscribe(&self, owner: &str, topic: &Topic) -> Option<u64> {
        self.pillar.subscription_id(owner, topic)
    }

    pub fn unsubscribe(&self, id: u64) {
        self.pillar.unsubscribe(id);
    }
}
/// Fetches a report and saves it where the user chooses.
pub async fn fetch_and_save_report(
    client: ReachabilityClient,
    key: EventKey,
    format: ReportFormat,
) -> Result<ExportOutcome, Failure> {
    let doc = client.incident_report(key, format).await?;
    Ok(save_report(ReportFile::from(doc)).await)
}

/// Asks where to save, then writes the bytes as received.
pub async fn save_report(file: ReportFile) -> ExportOutcome {
    let dialog = rfd::AsyncFileDialog::new()
        .set_title("Save incident report")
        .set_file_name(&file.file_name)
        .add_filter(file.filter_label, &[file.extension]);
    let Some(handle) = dialog.save_file().await else {
        return ExportOutcome::Cancelled;
    };
    match handle.write(&file.bytes).await {
        Ok(()) => ExportOutcome::Saved(handle.path().to_path_buf()),
        Err(err) => ExportOutcome::Failed(err.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use uplink_host::ipc::{PillarError, PillarReply, RouteMode};

    use super::*;
    use crate::client::decode_reply;

    fn ok(response: &Response) -> Result<PillarReply, PillarError> {
        Ok(PillarReply::Ok {
            source: RouteMode::Agent,
            data: serde_json::to_value(response).unwrap(),
        })
    }

    fn doc() -> IncidentReportDoc {
        IncidentReportDoc {
            format: ReportFormat::Pdf,
            file_name: "incident-t-1-EndpointDown-1700000000000.pdf".into(),
            media_type: "application/pdf".into(),
            bytes: vec![0x25, 0x50, 0x44, 0x46, 0x80, 0xff],
        }
    }

    fn decode(reply: Result<PillarReply, PillarError>) -> Result<Response, Failure> {
        decode_reply(PILLAR, reply)
    }

    #[test]
    fn replies_decode_into_responses() {
        assert_eq!(decode(ok(&Response::Ack)), Ok(Response::Ack));
        assert_eq!(
            decode(Ok(PillarReply::Degraded { reason: "x".into() })),
            Err(Failure::NotConnected)
        );
        assert_eq!(
            decode(Err(PillarError::NotConnected)),
            Err(Failure::NotConnected)
        );
    }

    #[test]
    fn permission_denied_is_told_apart_from_other_refusals() {
        let denied = decode(Err(PillarError::Rejected {
            code: "PermissionDenied".into(),
            message: "nope".into(),
        }));
        assert_eq!(denied, Err(Failure::Denied));
        assert_eq!(Failure::Denied.message(), crate::copy::permission_denied());
        let remedy = if cfg!(windows) {
            "administrator"
        } else {
            "arcane-uplink group"
        };
        assert!(Failure::Denied.message().contains(remedy));
    }

    #[test]
    fn returns_the_agent_rendered_report_as_is_with_binary_bytes_intact() {
        let expected = doc();
        let decoded = decode(ok(&Response::IncidentReport(expected.clone())));
        assert_eq!(report_from_response(decoded), Ok(expected));
    }

    #[test]
    fn raises_not_connected_when_the_agent_is_absent() {
        let decoded = decode(Ok(PillarReply::Degraded {
            reason: "agent not connected".into(),
        }));
        assert_eq!(report_from_response(decoded), Err(Failure::NotConnected));
    }

    #[test]
    fn refuses_an_unexpected_reply_instead_of_saving_an_empty_report() {
        assert_eq!(
            report_from_response(Ok(Response::Ack)),
            Err(Failure::UnexpectedReply)
        );
    }

    #[test]
    fn unwraps_a_refusal_into_its_message() {
        let decoded = decode(Err(PillarError::Rejected {
            code: "BadRequest".into(),
            message: "no such incident".into(),
        }));
        let failure = report_from_response(decoded).unwrap_err();
        assert_eq!(failure.message(), "no such incident");
    }

    #[test]
    fn topics_serialise_to_the_pillar_shape() {
        assert_eq!(
            serde_json::to_value(Topic::Runs { target_id: None }).unwrap(),
            json!({ "Runs": { "target_id": null } })
        );
        assert_eq!(
            serde_json::to_value(Topic::Events).unwrap(),
            json!("Events")
        );
    }

    #[test]
    fn stream_messages_parse() {
        let incident = Event::Incident(Box::new(ReachabilityEventRecord {
            event: uplink_proto::reachability::ReachabilityEvent::HopsSilentDestinationReachable {
                target_id: "t1".into(),
                ts_unix_ms: 5,
            },
            summary: "s".into(),
        }));
        let data = json!({
            "kind": "event",
            "source": "agent",
            "data": serde_json::to_value(&incident).unwrap(),
        });
        assert_eq!(StreamMessage::parse(&data), StreamMessage::Event(incident));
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
