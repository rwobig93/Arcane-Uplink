//! Typed access to the `reachability` pillar over the host bridge.
//!
//! Reachability is agent-only except `Capabilities`: without the agent every other command and
//! topic is degraded, which callers surface as [`Failure::Unavailable`] rather than hiding.

use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde_json::Value;
use uplink_host::ipc::{HostHandle, PillarError, PillarReply};
use uplink_proto::query::{EventQuery, HistoryQuery, SeriesPoint, TimeRange};
use uplink_proto::reachability::{
    Command, ConfigureCommand, Event, HopStat, IncidentReportDoc, ProbeRun,
    ReachabilityCapabilities, ReachabilityEventRecord, ReadCommand, ReportFormat, Response, Target,
    TargetStatus, Topic, PILLAR,
};

use super::model::incident_events::EventKey;
use super::model::incident_report::{report_command, ReportFile};
use crate::kit::export::ExportOutcome;

/// Runs read per history window; enough for a 30 day window at the default 5 minute trace.
pub const RUNS_LIMIT: u32 = 500;
/// Incident records read per window.
pub const EVENTS_LIMIT: u32 = 200;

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

    /// Message plus guidance, for a single line of UI text.
    pub fn full_text(&self) -> String {
        match self.guidance() {
            Some(guidance) => format!("{} {guidance}", self.message()),
            None => self.message().to_owned(),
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
                Failure::Unavailable("The agent does not provide reachability.".into())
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

fn unexpected(response: &Response) -> Failure {
    Failure::Failed(format!("unexpected reply: {response:?}"))
}

/// Never hands back anything but a report: saving a file off an unexpected reply would look
/// like a successful export of an empty report.
pub fn report_from_response(
    response: Result<Response, Failure>,
) -> Result<IncidentReportDoc, Failure> {
    match response? {
        Response::IncidentReport(doc) => Ok(doc),
        _ => Err(Failure::Failed(
            "The agent did not return an incident report.".into(),
        )),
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
                    .unwrap_or("reachability stream failed");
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

#[derive(Clone)]
pub struct ReachabilityClient {
    host: Arc<HostHandle>,
}

impl std::fmt::Debug for ReachabilityClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ReachabilityClient")
    }
}

impl ReachabilityClient {
    pub fn new(host: Arc<HostHandle>) -> Self {
        Self { host }
    }

    async fn call(&self, command: Command) -> Result<Response, Failure> {
        let value = serde_json::to_value(&command).map_err(|e| Failure::Failed(e.to_string()))?;
        decode(self.host.request(PILLAR, value).await)
    }

    async fn read(&self, command: ReadCommand) -> Result<Response, Failure> {
        self.call(Command::Read(command)).await
    }

    async fn configure(&self, command: ConfigureCommand) -> Result<(), Failure> {
        match self.call(Command::Configure(command)).await? {
            Response::Ack => Ok(()),
            other => Err(unexpected(&other)),
        }
    }

    pub async fn targets(self) -> Result<Vec<TargetStatus>, Failure> {
        match self.read(ReadCommand::Targets).await? {
            Response::Targets(targets) => Ok(targets),
            other => Err(unexpected(&other)),
        }
    }

    pub async fn capabilities(self) -> Result<ReachabilityCapabilities, Failure> {
        match self.read(ReadCommand::Capabilities).await? {
            Response::Capabilities(capabilities) => Ok(capabilities),
            other => Err(unexpected(&other)),
        }
    }

    pub async fn runs(self, target_id: String, range: TimeRange) -> Result<Vec<ProbeRun>, Failure> {
        let command = ReadCommand::Runs {
            target_id,
            query: EventQuery::new(range, RUNS_LIMIT),
        };
        match self.read(command).await? {
            Response::Runs(runs) => Ok(runs),
            other => Err(unexpected(&other)),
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
            other => Err(unexpected(&other)),
        }
    }

    /// Per-hop loss and latency over the analyser's window of recent traced runs.
    pub async fn rolling_hops(self, target_id: String) -> Result<Vec<HopStat>, Failure> {
        match self.read(ReadCommand::RollingHops { target_id }).await? {
            Response::RollingHops(hops) => Ok(hops),
            other => Err(unexpected(&other)),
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
            other => Err(unexpected(&other)),
        }
    }

    pub async fn incident_report(
        self,
        key: EventKey,
        format: ReportFormat,
    ) -> Result<IncidentReportDoc, Failure> {
        report_from_response(self.call(report_command(&key, format)).await)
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

    /// Opens a topic; the id identifies its [`StreamMessage`]s. Must run inside the runtime.
    pub fn subscribe(&self, owner: &str, topic: &Topic) -> Result<u64, Failure> {
        let value = serde_json::to_value(topic).map_err(|e| Failure::Failed(e.to_string()))?;
        Ok(self.host.subscribe(owner, PILLAR, value)?)
    }

    pub fn unsubscribe(&self, id: u64) {
        self.host.unsubscribe(id);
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
    use uplink_host::ipc::RouteMode;

    use super::*;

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

    #[test]
    fn replies_decode_into_responses() {
        assert_eq!(decode::<Response>(ok(&Response::Ack)), Ok(Response::Ack));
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
    fn permission_denied_is_told_apart_from_other_refusals() {
        let denied = Failure::from(PillarError::Rejected {
            code: "PermissionDenied".into(),
            message: "nope".into(),
        });
        assert_eq!(denied, Failure::Denied("nope".into()));
        assert!(denied.full_text().contains("administrator"));
    }

    #[test]
    fn returns_the_agent_rendered_report_as_is_with_binary_bytes_intact() {
        let expected = doc();
        let decoded = decode::<Response>(ok(&Response::IncidentReport(expected.clone())));
        assert_eq!(report_from_response(decoded), Ok(expected));
    }

    #[test]
    fn raises_the_degraded_reason_when_the_agent_is_absent() {
        let decoded = decode::<Response>(Ok(PillarReply::Degraded {
            reason: "agent not connected".into(),
        }));
        assert_eq!(
            report_from_response(decoded),
            Err(Failure::Unavailable("agent not connected".into()))
        );
    }

    #[test]
    fn refuses_an_unexpected_reply_instead_of_saving_an_empty_report() {
        assert_eq!(
            report_from_response(Ok(Response::Ack)),
            Err(Failure::Failed(
                "The agent did not return an incident report.".into()
            ))
        );
    }

    #[test]
    fn unwraps_a_refusal_into_its_message() {
        let decoded = decode::<Response>(Err(PillarError::Rejected {
            code: "BadRequest".into(),
            message: "no such incident".into(),
        }));
        assert_eq!(
            report_from_response(decoded),
            Err(Failure::Failed("no such incident".into()))
        );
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
        assert!(matches!(
            StreamMessage::parse(&json!({ "kind": "error", "error": { "kind": "notConnected" } })),
            StreamMessage::Error(Failure::Unavailable(_))
        ));
        assert_eq!(StreamMessage::parse(&json!({})), StreamMessage::Ignored);
    }
}
