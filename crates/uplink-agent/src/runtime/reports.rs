//! [`IncidentReportBackend`]: serves the reachability pillar's
//! `ReadCommand::IncidentReport`.
//!
//! This is a *decorator* around the pillar's real backend rather than a change
//! to it: the report command is answered here, and every other command and
//! every subscription passes straight through. That keeps the reachability
//! engine untouched while still serving reports from the pillar's
//! own data.
//!
//! ## One read path, one model
//!
//! The report is assembled from Read-tier commands issued against the very
//! backend the IPC dispatcher serves - `Events` for the incident, `Target` for
//! its display name and `Runs` for the trace - so a report can never show
//! something the agent did not record, and no second data path exists to drift
//! from the first. Both output formats are then rendered from that single
//! [`IncidentReport`] model, so HTML and PDF cannot disagree.
//!
//! ## What may not reach a report (privilege review finding F1)
//!
//! A report is meant to be shared outside the machine, so [`incident_model`]
//! is deliberately narrow. It copies only the server-built incident summary,
//! the target's display name and the traced hop statistics. It never copies:
//!
//! * the target's `ServiceCheck` - `CheckKind::Http` carries a full URL,
//!   userinfo and query string included, which is exactly the "full URL with
//!   credentials" F1 forbids;
//! * any `ProbeFailure::message`;
//! * any response body.
//!
//! `no_check_url_failure_message_or_body_reaches_either_format` asserts this
//! against both rendered outputs and fails if any of them is ever added.

use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::mpsc;
use uplink_collectors::service::{BackendContext, PillarBackend, SharedBackend};
use uplink_core::reports::{IncidentReport, ReportHop};
use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::query::{EventQuery, TimeRange, UnixMs};
use uplink_proto::reachability::{
    Command, Event, HopStat, IncidentReportDoc, ReachabilityEvent, ReachabilityEventKind,
    ReachabilityEventRecord, ReadCommand, ReportFormat, Response, Topic,
};

/// Shorthand for the reachability pillar's backend handle.
type ReachabilityBackend = SharedBackend<Command, Topic>;

/// An outage can emit several events in the same millisecond (`EndpointDown`
/// and `HopFailure` share a timestamp), so the lookup asks for more than one.
const INCIDENTS_AT_ONE_MS: u32 = 64;
/// How far back to look for the traced run an incident belongs to.
const RUN_LOOKBACK_MS: i64 = 60 * 60 * 1_000;
/// Runs considered when picking that trace.
const RUN_CANDIDATES: u32 = 64;
/// Upper bound on each `-`-separated part of a suggested file name.
const FILE_NAME_PART: usize = 64;

/// Serves incident reports in front of the real reachability backend.
pub struct IncidentReportBackend {
    inner: ReachabilityBackend,
}

impl IncidentReportBackend {
    /// Wraps `inner`, returning a backend usable anywhere the original was.
    pub fn wrap(inner: ReachabilityBackend) -> ReachabilityBackend {
        Arc::new(Self { inner })
    }

    /// One Read-tier command against the wrapped backend, with the caller's
    /// own context so the pillar sees the real peer.
    async fn read(
        &self,
        command: ReadCommand,
        ctx: &BackendContext,
    ) -> Result<Response, RemoteError> {
        self.inner.handle(Command::Read(command), ctx).await
    }

    /// Renders one incident in `format`.
    async fn document(
        &self,
        target_id: &str,
        kind: ReachabilityEventKind,
        ts_unix_ms: UnixMs,
        format: ReportFormat,
        ctx: &BackendContext,
    ) -> Result<IncidentReportDoc, RemoteError> {
        let record = self.incident(target_id, kind, ts_unix_ms, ctx).await?;
        let target_name = self.target_name(target_id, ctx).await;
        let hops = self.hops_for(target_id, ts_unix_ms, ctx).await;
        let report = incident_model(&record, &target_name, &hops);

        // The one place the two formats diverge - and both sides start from
        // the same `report` value, which is what keeps them consistent.
        let bytes = match format {
            ReportFormat::Html => report.to_html().into_bytes(),
            ReportFormat::Pdf => report.to_pdf().map_err(|err| {
                RemoteError::new(ErrorCode::Internal, format!("rendering the report: {err}"))
            })?,
        };

        Ok(IncidentReportDoc {
            format,
            file_name: file_name(target_id, kind, ts_unix_ms, format),
            media_type: format.media_type().to_string(),
            bytes,
        })
    }

    /// The incident itself, matched on the (target, kind, timestamp) triple.
    async fn incident(
        &self,
        target_id: &str,
        kind: ReachabilityEventKind,
        ts_unix_ms: UnixMs,
        ctx: &BackendContext,
    ) -> Result<ReachabilityEventRecord, RemoteError> {
        // `TimeRange` is inclusive-start/exclusive-end, so `ts..ts + 1`
        // selects exactly the incident's millisecond.
        let query = EventQuery::new(
            TimeRange::new(ts_unix_ms, ts_unix_ms.saturating_add(1)),
            INCIDENTS_AT_ONE_MS,
        );
        let response = self
            .read(
                ReadCommand::Events {
                    target_id: Some(target_id.to_string()),
                    query,
                },
                ctx,
            )
            .await?;
        let Response::Events(records) = response else {
            return Err(unexpected("incident events"));
        };
        records
            .into_iter()
            .find(|record| record.event.kind() == kind && record.event.ts_unix_ms() == ts_unix_ms)
            .ok_or_else(|| {
                RemoteError::new(
                    ErrorCode::BadRequest,
                    "no incident matches that target, kind and timestamp",
                )
            })
    }

    /// The target's display name, falling back to its id when the target has
    /// since been removed.
    ///
    /// Only `name` is read. The rest of `Target` - in particular `check`,
    /// whose `CheckKind::Http` holds a full URL - must never reach a report.
    async fn target_name(&self, target_id: &str, ctx: &BackendContext) -> String {
        let fallback = || target_id.to_string();
        match self
            .read(
                ReadCommand::Target {
                    target_id: target_id.to_string(),
                },
                ctx,
            )
            .await
        {
            Ok(Response::Target(status)) => {
                let name = status.target.name;
                if name.is_empty() {
                    fallback()
                } else {
                    name
                }
            }
            _ => fallback(),
        }
    }

    /// Hops of the newest traced run at or before the incident.
    ///
    /// An incident with no trace is normal (a check target never traces), so
    /// this answers an empty list rather than failing - the report then simply
    /// carries no hop table.
    async fn hops_for(
        &self,
        target_id: &str,
        ts_unix_ms: UnixMs,
        ctx: &BackendContext,
    ) -> Vec<HopStat> {
        let query = EventQuery::new(
            TimeRange::new(
                ts_unix_ms.saturating_sub(RUN_LOOKBACK_MS),
                ts_unix_ms.saturating_add(1),
            ),
            RUN_CANDIDATES,
        );
        let response = self
            .read(
                ReadCommand::Runs {
                    target_id: target_id.to_string(),
                    query,
                },
                ctx,
            )
            .await;
        let Ok(Response::Runs(runs)) = response else {
            return Vec::new();
        };
        // Picked by timestamp rather than by trusting the reply's ordering.
        runs.into_iter()
            .filter(|run| run.finished_unix_ms <= ts_unix_ms && !run.hops.is_empty())
            .max_by_key(|run| run.finished_unix_ms)
            .map(|run| run.hops)
            .unwrap_or_default()
    }
}

#[async_trait]
impl PillarBackend for IncidentReportBackend {
    type Command = Command;
    type Topic = Topic;

    async fn handle(
        &self,
        command: Command,
        ctx: &BackendContext,
    ) -> Result<Response, RemoteError> {
        match command {
            Command::Read(ReadCommand::IncidentReport {
                target_id,
                kind,
                ts_unix_ms,
                format,
            }) => {
                let doc = self
                    .document(&target_id, kind, ts_unix_ms, format, ctx)
                    .await?;
                Ok(Response::IncidentReport(doc))
            }
            other => self.inner.handle(other, ctx).await,
        }
    }

    async fn subscribe(
        &self,
        topic: Topic,
        ctx: &BackendContext,
    ) -> Result<mpsc::Receiver<Event>, RemoteError> {
        self.inner.subscribe(topic, ctx).await
    }
}

fn unexpected(what: &str) -> RemoteError {
    RemoteError::new(
        ErrorCode::Internal,
        format!("the reachability pillar did not return {what}"),
    )
}

/// Builds the neutral report model from Read-tier pillar data.
///
/// See this module's header for what is deliberately excluded and why.
fn incident_model(
    record: &ReachabilityEventRecord,
    target_name: &str,
    hops: &[HopStat],
) -> IncidentReport {
    let blamed = blamed_ttl(&record.event);
    IncidentReport {
        target_id: record.event.target_id().to_string(),
        target_name: target_name.to_string(),
        kind: format!("{:?}", record.event.kind()),
        // The server-built summary verbatim, so a report, the incident log and
        // the alerts centre all read the same.
        summary: record.summary.clone(),
        occurred_unix_ms: record.event.ts_unix_ms(),
        hops: hops.iter().map(|hop| report_hop(hop, blamed)).collect(),
    }
}

/// The TTL an event blames, when it names one.
fn blamed_ttl(event: &ReachabilityEvent) -> Option<u8> {
    match event {
        ReachabilityEvent::EndpointDown { blamed_hop, .. } => {
            blamed_hop.as_ref().map(|hop| hop.ttl)
        }
        ReachabilityEvent::PacketLoss { from_hop, .. } => from_hop.as_ref().map(|hop| hop.ttl),
        ReachabilityEvent::HopFailure { hop, .. } => Some(hop.ttl),
        _ => None,
    }
}

fn report_hop(hop: &HopStat, blamed: Option<u8>) -> ReportHop {
    let enrichment = hop.enrichment.as_ref();
    ReportHop {
        ttl: hop.ttl,
        address: hop.address.map(|address| address.to_string()),
        asn: enrichment.and_then(|value| value.asn),
        as_name: enrichment.and_then(|value| value.as_name.clone()),
        sent: hop.sent,
        received: hop.received,
        loss_pct: Some(hop.loss_pct),
        rtt_avg_ms: hop.rtt_avg_ms,
        blamed: blamed == Some(hop.ttl),
    }
}

/// `incident-<target>-<kind>-<ts>.<ext>`.
///
/// The target id is caller-supplied, so every character outside
/// `[A-Za-z0-9_-]` is replaced and each part is length-capped: a suggested
/// download name must never be able to carry a path separator, a `..` segment
/// or a second extension.
fn file_name(
    target_id: &str,
    kind: ReachabilityEventKind,
    ts_unix_ms: UnixMs,
    format: ReportFormat,
) -> String {
    let target = sanitise(target_id);
    format!(
        "incident-{target}-{:?}-{ts_unix_ms}.{}",
        kind,
        format.extension()
    )
}

fn sanitise(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .take(FILE_NAME_PART)
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "target".to_string()
    } else {
        cleaned
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};

    use uplink_proto::reachability::{
        AddressFamily, CheckKind, HopEnrichment, HopRef, HttpMethod, PingSummary, ProbeFailure,
        ProbeFailureKind, ProbeMode, ProbeProtocol, ProbeRun, ServiceCheck, Target, TargetState,
        TargetStatus, TraceStrategy,
    };

    use super::*;

    const TS: UnixMs = 1_700_000_000_000;
    /// A check URL carrying both credentials and a secret query parameter -
    /// exactly the shape finding F1 says must not reach a Read-tier caller.
    const CHECK_URL: &str = "https://admin:hunter2@example.com/health?token=SUPERSECRET";
    /// A probe failure message standing in for an echoed response body.
    const FAILURE_MESSAGE: &str = "upstream said: database password rotation failed";

    fn enriched_hop() -> HopStat {
        HopStat {
            ttl: 1,
            address: Some(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1))),
            sent: 3,
            received: 3,
            loss_pct: 0.0,
            rtt_min_ms: Some(1.0),
            rtt_avg_ms: Some(1.5),
            rtt_max_ms: Some(2.0),
            jitter_ms: None,
            last_rtt_ms: Some(1.5),
            enrichment: Some(HopEnrichment {
                asn: Some(64500),
                as_name: Some("Example Transit".into()),
                ..HopEnrichment::default()
            }),
        }
    }

    fn silent_hop() -> HopStat {
        HopStat {
            ttl: 2,
            address: None,
            sent: 3,
            received: 0,
            loss_pct: 100.0,
            rtt_min_ms: None,
            rtt_avg_ms: None,
            rtt_max_ms: None,
            jitter_ms: None,
            last_rtt_ms: None,
            enrichment: None,
        }
    }

    fn incident_record() -> ReachabilityEventRecord {
        ReachabilityEventRecord {
            event: ReachabilityEvent::EndpointDown {
                target_id: "t1".into(),
                consecutive_failures: 3,
                blamed_hop: Some(HopRef {
                    ttl: 2,
                    address: None,
                    enrichment: None,
                }),
                ts_unix_ms: TS,
            },
            summary: "t1 unreachable after 3 failed runs; loss begins at hop 2 (no reply)".into(),
        }
    }

    /// A target whose service check holds a secret-bearing URL, and whose last
    /// run failed with a message. Both exist precisely so the leakage test can
    /// prove neither reaches a rendered report.
    fn target_status() -> TargetStatus {
        let mut target = Target::new("t1", "example.com");
        target.name = "Example API".into();
        target.family = AddressFamily::Any;
        target.strategy = TraceStrategy::Classic;
        target.check = Some(ServiceCheck::new(
            CheckKind::Http {
                url: CHECK_URL.into(),
                method: HttpMethod::Get,
            },
            ["[STATUS] == 200"],
        ));
        TargetStatus {
            target,
            state: TargetState::Down,
            consecutive_failures: 3,
            last_run: Some(probe_run()),
        }
    }

    fn probe_run() -> ProbeRun {
        ProbeRun {
            target_id: "t1".into(),
            started_unix_ms: TS - 1_000,
            finished_unix_ms: TS,
            resolved_address: Some(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 9))),
            protocol: ProbeProtocol::Icmp,
            mode: ProbeMode::Privileged,
            ping: PingSummary {
                sent: 3,
                received: 0,
                loss_pct: 100.0,
                ..PingSummary::default()
            },
            hops: vec![enriched_hop(), silent_hop()],
            destination_reached: false,
            failure: Some(ProbeFailure {
                kind: ProbeFailureKind::Io,
                message: FAILURE_MESSAGE.into(),
            }),
        }
    }

    /// Stands in for the real reachability backend, answering the three reads
    /// the report path issues.
    struct FakePillar {
        records: Vec<ReachabilityEventRecord>,
        runs: Vec<ProbeRun>,
    }

    impl Default for FakePillar {
        fn default() -> Self {
            Self {
                records: vec![incident_record()],
                runs: vec![probe_run()],
            }
        }
    }

    #[async_trait]
    impl PillarBackend for FakePillar {
        type Command = Command;
        type Topic = Topic;

        async fn handle(
            &self,
            command: Command,
            _ctx: &BackendContext,
        ) -> Result<Response, RemoteError> {
            match command {
                Command::Read(ReadCommand::Events { query, .. }) => Ok(Response::Events(
                    self.records
                        .iter()
                        .filter(|record| query.range.contains(record.event.ts_unix_ms()))
                        .cloned()
                        .collect(),
                )),
                Command::Read(ReadCommand::Target { .. }) => {
                    Ok(Response::Target(Box::new(target_status())))
                }
                Command::Read(ReadCommand::Runs { query, .. }) => Ok(Response::Runs(
                    self.runs
                        .iter()
                        .filter(|run| query.range.contains(run.finished_unix_ms))
                        .cloned()
                        .collect(),
                )),
                Command::Read(ReadCommand::Targets) => Ok(Response::Targets(vec![target_status()])),
                other => Err(RemoteError::new(
                    ErrorCode::Unimplemented,
                    format!("fake pillar got {other:?}"),
                )),
            }
        }

        async fn subscribe(
            &self,
            _topic: Topic,
            _ctx: &BackendContext,
        ) -> Result<mpsc::Receiver<Event>, RemoteError> {
            Err(RemoteError::new(ErrorCode::Unimplemented, "no topics"))
        }
    }

    fn backend_over(pillar: FakePillar) -> ReachabilityBackend {
        IncidentReportBackend::wrap(Arc::new(pillar))
    }

    fn backend() -> ReachabilityBackend {
        backend_over(FakePillar::default())
    }

    fn report_command(format: ReportFormat) -> Command {
        Command::Read(ReadCommand::IncidentReport {
            target_id: "t1".into(),
            kind: ReachabilityEventKind::EndpointDown,
            ts_unix_ms: TS,
            format,
        })
    }

    async fn render(backend: &ReachabilityBackend, format: ReportFormat) -> IncidentReportDoc {
        match backend
            .handle(report_command(format), &BackendContext::in_process())
            .await
        {
            Ok(Response::IncidentReport(doc)) => doc,
            other => panic!("expected a report, got {other:?}"),
        }
    }

    /// The command serves both formats, each describing itself correctly.
    #[tokio::test]
    async fn the_report_command_returns_both_formats() {
        let backend = backend();

        let html = render(&backend, ReportFormat::Html).await;
        assert_eq!(html.format, ReportFormat::Html);
        assert_eq!(html.media_type, "text/html");
        assert!(html.file_name.ends_with(".html"), "{}", html.file_name);
        let text = String::from_utf8(html.bytes.clone()).expect("html is utf-8");
        assert!(text.starts_with("<!DOCTYPE html>"), "{text}");

        let pdf = render(&backend, ReportFormat::Pdf).await;
        assert_eq!(pdf.format, ReportFormat::Pdf);
        assert_eq!(pdf.media_type, "application/pdf");
        assert!(pdf.file_name.ends_with(".pdf"), "{}", pdf.file_name);
        assert!(pdf.bytes.starts_with(b"%PDF"), "not a pdf");
    }

    /// Determinism end to end: the same incident rendered twice through the
    /// command produces byte-identical PDFs, so a report can be checksummed.
    #[tokio::test]
    async fn the_pdf_is_byte_identical_for_identical_input() {
        let first = render(&backend(), ReportFormat::Pdf).await;
        // A second, independently constructed backend - nothing is cached.
        let second = render(&backend(), ReportFormat::Pdf).await;
        assert_eq!(first.bytes, second.bytes);
        assert_eq!(first.file_name, second.file_name);
    }

    /// Both formats are rendered from one model, so every fact in one is in
    /// the other: the same summary, the same blamed hop and the same operator.
    #[tokio::test]
    async fn html_and_pdf_render_the_same_model() {
        let backend = backend();
        let html = String::from_utf8(render(&backend, ReportFormat::Html).await.bytes)
            .expect("html is utf-8");
        let pdf =
            String::from_utf8_lossy(&render(&backend, ReportFormat::Pdf).await.bytes).to_string();

        for fact in [
            "loss begins at hop 2",
            "AS64500 Example Transit",
            "Example API",
            "no reply",
        ] {
            assert!(html.contains(fact), "html is missing {fact}");
            assert!(pdf.contains(fact), "pdf is missing {fact}");
        }
        // The occurrence time comes from the incident, not from the clock.
        assert!(html.contains("2023-11-14T22:13:20Z"));
        assert!(pdf.contains("2023-11-14T22:13:20Z"));
    }

    /// Finding F1: a shareable report must not carry a secret, a full URL with
    /// credentials, or a raw body. The fixture target deliberately has all
    /// three available to the report path; none may appear in either output.
    #[tokio::test]
    async fn no_check_url_failure_message_or_body_reaches_either_format() {
        let backend = backend();
        let html = String::from_utf8(render(&backend, ReportFormat::Html).await.bytes)
            .expect("html is utf-8");
        let pdf =
            String::from_utf8_lossy(&render(&backend, ReportFormat::Pdf).await.bytes).to_string();

        for forbidden in [
            CHECK_URL,
            "hunter2",
            "SUPERSECRET",
            "token=",
            "example.com/health",
            FAILURE_MESSAGE,
            "database password",
        ] {
            assert!(
                !html.contains(forbidden),
                "the html report leaked {forbidden}"
            );
            assert!(
                !pdf.contains(forbidden),
                "the pdf report leaked {forbidden}"
            );
        }
    }

    /// An incident that was never recorded is refused rather than rendered as
    /// an empty report, which would look like a real, clean incident.
    #[tokio::test]
    async fn an_unrecorded_incident_is_refused() {
        let backend = backend();
        let missing = Command::Read(ReadCommand::IncidentReport {
            target_id: "t1".into(),
            kind: ReachabilityEventKind::PathChanged,
            ts_unix_ms: TS,
            format: ReportFormat::Html,
        });
        let err = backend
            .handle(missing, &BackendContext::in_process())
            .await
            .expect_err("an unknown incident must be refused");
        assert_eq!(err.code, ErrorCode::BadRequest);
    }

    /// An incident with no trace still renders - a check target never traces.
    #[tokio::test]
    async fn an_incident_without_a_trace_still_renders() {
        let backend = backend_over(FakePillar {
            runs: Vec::new(),
            ..FakePillar::default()
        });
        let doc = render(&backend, ReportFormat::Pdf).await;
        assert!(doc.bytes.starts_with(b"%PDF"));
        let html = String::from_utf8(render(&backend, ReportFormat::Html).await.bytes)
            .expect("html is utf-8");
        assert!(html.contains("<tbody></tbody>"), "no hop rows");
    }

    #[tokio::test]
    async fn a_trace_older_than_the_lookback_is_left_out_of_the_report() {
        let stale = ProbeRun {
            started_unix_ms: TS - RUN_LOOKBACK_MS - 2_000,
            finished_unix_ms: TS - RUN_LOOKBACK_MS - 1_000,
            ..probe_run()
        };
        let backend = backend_over(FakePillar {
            runs: vec![stale],
            ..FakePillar::default()
        });
        let html = String::from_utf8(render(&backend, ReportFormat::Html).await.bytes)
            .expect("html is utf-8");
        assert!(html.contains("<tbody></tbody>"), "no hop rows");
    }

    /// The decorator must be transparent: everything except the report
    /// command still reaches the real backend.
    #[tokio::test]
    async fn every_other_command_passes_through() {
        let response = backend()
            .handle(
                Command::Read(ReadCommand::Targets),
                &BackendContext::in_process(),
            )
            .await
            .expect("targets still work");
        assert!(matches!(response, Response::Targets(targets) if targets.len() == 1));
    }

    /// A caller-supplied target id must not be able to steer the suggested
    /// download name out of its directory or fake a second extension.
    #[test]
    fn a_hostile_target_id_cannot_escape_the_file_name() {
        let name = file_name(
            "../../etc/pa$$wd\\x.exe",
            ReachabilityEventKind::EndpointDown,
            TS,
            ReportFormat::Pdf,
        );
        assert_eq!(
            name,
            "incident-______etc_pa__wd_x_exe-EndpointDown-1700000000000.pdf"
        );
        assert!(!name.contains('/') && !name.contains('\\') && !name.contains(".."));
        // An empty id still yields a usable name rather than a stray dash.
        assert!(
            file_name("", ReachabilityEventKind::HopFailure, 1, ReportFormat::Html)
                .starts_with("incident-target-")
        );
    }

    /// The blamed hop travels from the event onto the hop it names, which is
    /// what both renderers highlight.
    #[test]
    fn the_model_marks_the_hop_the_event_blames() {
        let hops = [enriched_hop(), silent_hop()];
        let model = incident_model(&incident_record(), "Example API", &hops);
        assert_eq!(model.hops.len(), 2);
        assert!(!model.hops[0].blamed, "hop 1 answered");
        assert!(model.hops[1].blamed, "hop 2 is the blamed hop");
        assert_eq!(model.hops[0].as_name.as_deref(), Some("Example Transit"));
        // A silent hop keeps unknown values absent, never 0.
        assert_eq!(model.hops[1].address, None);
        assert_eq!(model.hops[1].rtt_avg_ms, None);
        assert_eq!(model.kind, "EndpointDown");
    }
}
