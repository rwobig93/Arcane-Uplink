use std::net::{IpAddr, Ipv4Addr};

use uplink_core::reports::NO_EVIDENCE;
use uplink_proto::reachability::{
    AddressFamily, CheckKind, HopEnrichment, HopEvidence, HopRef, HttpMethod, PingSummary,
    ProbeFailure, ProbeFailureKind, ProbeMode, ProbeProtocol, ProbeRun, ServiceCheck, Target,
    TargetState, TargetStatus, TraceStrategy,
};

use super::*;

const TS: UnixMs = 1_700_000_000_000;
const MINUTE: i64 = 60_000;
/// A check URL carrying both credentials and a secret query parameter -
/// exactly the shape finding F1 says must not reach a Read-tier caller.
const CHECK_URL: &str = "https://admin:hunter2@example.com/health?token=SUPERSECRET";
/// A probe failure message standing in for an echoed response body.
const FAILURE_MESSAGE: &str = "upstream said: database password rotation failed";

fn ip(last: u8) -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(192, 0, 2, last))
}

fn enriched_hop() -> HopStat {
    HopStat {
        ttl: 1,
        address: Some(ip(1)),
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

fn recovered_record(ts_unix_ms: UnixMs, down_for_ms: u64) -> ReachabilityEventRecord {
    ReachabilityEventRecord {
        event: ReachabilityEvent::EndpointRecovered {
            target_id: "t1".into(),
            down_for_ms,
            ts_unix_ms,
        },
        summary: "Example API responded again".into(),
    }
}

/// The analysis the engine records with [`incident_record`].
fn analysis() -> IncidentAnalysis {
    let evidence = |ttl: u8, role: HopRole, answered: bool| HopEvidence {
        ttl,
        address: answered.then(|| ip(ttl)),
        role,
        answered,
        sent: 3,
        received: if answered { 3 } else { 0 },
        loss_pct: if answered { 0.0 } else { 100.0 },
        rtt_avg_ms: answered.then_some(1.5),
        rtt_healthy_ms: answered.then_some(1.4),
    };
    IncidentAnalysis {
        basis: CauseBasis::LastAnsweringHop,
        cause: HopRef {
            ttl: 2,
            address: None,
            enrichment: None,
        },
        failed_runs: 3,
        streak_started_unix_ms: Some(TS - 3 * MINUTE),
        destination_loss_pct: Some(100.0),
        persistence_ratio: None,
        hops: vec![
            evidence(1, HopRole::Upstream, true),
            evidence(2, HopRole::Cause, false),
            evidence(3, HopRole::Downstream, false),
        ],
        caveats: vec![AnalysisCaveat::CauseDidNotReply],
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
        resolved_address: Some(ip(9)),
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

fn run_at(finished_unix_ms: UnixMs, hops: Vec<HopStat>) -> ProbeRun {
    ProbeRun {
        started_unix_ms: finished_unix_ms - 1_000,
        finished_unix_ms,
        hops,
        ..probe_run()
    }
}

/// Stands in for the real reachability backend, answering the reads the
/// report path issues.
struct FakePillar {
    records: Vec<ReachabilityEventRecord>,
    runs: Vec<ProbeRun>,
    analysis: Option<IncidentAnalysis>,
}

impl Default for FakePillar {
    fn default() -> Self {
        Self {
            records: vec![incident_record()],
            runs: vec![probe_run()],
            analysis: None,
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
            Command::Read(ReadCommand::Events { query, .. }) => {
                // Newest first and capped, like the store.
                let mut records: Vec<ReachabilityEventRecord> = self
                    .records
                    .iter()
                    .filter(|record| query.range.contains(record.event.ts_unix_ms()))
                    .cloned()
                    .collect();
                records.sort_by_key(|record| std::cmp::Reverse(record.event.ts_unix_ms()));
                records.truncate(query.effective_limit() as usize);
                Ok(Response::Events(records))
            }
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
            Command::Read(ReadCommand::IncidentAnalysis {
                kind, ts_unix_ms, ..
            }) => Ok(Response::IncidentAnalysis(self.analysis.clone().filter(
                |_| kind == ReachabilityEventKind::EndpointDown && ts_unix_ms == TS,
            ))),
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

/// A pillar holding the full story: analysis, failing runs and a recovery.
fn analysed() -> FakePillar {
    FakePillar {
        records: vec![
            incident_record(),
            recovered_record(TS + 4 * MINUTE, 7 * MINUTE as u64),
        ],
        analysis: Some(analysis()),
        ..FakePillar::default()
    }
}

fn report_command(format: ReportFormat) -> Command {
    themed_command(format, None)
}

fn command_for(kind: ReachabilityEventKind, ts_unix_ms: UnixMs, format: ReportFormat) -> Command {
    Command::Read(ReadCommand::IncidentReport {
        target_id: "t1".into(),
        kind,
        ts_unix_ms,
        format,
        theme: None,
    })
}

fn themed_command(format: ReportFormat, theme: Option<proto::ReportTheme>) -> Command {
    Command::Read(ReadCommand::IncidentReport {
        target_id: "t1".into(),
        kind: ReachabilityEventKind::EndpointDown,
        ts_unix_ms: TS,
        format,
        theme: theme.map(Box::new),
    })
}

fn light_theme() -> proto::ReportTheme {
    let color = |hex: &str| hex.to_string();
    proto::ReportTheme {
        name: "Paper".into(),
        mode: proto::ReportThemeMode::Light,
        colors: proto::ReportPalette {
            base: color("#FAFAFA"),
            panel: color("#f0f0f0"),
            border: color("#cccccc"),
            text: color("#111111"),
            text_muted: color("#555555"),
            accent: color("#3fd0ff"),
            accent2: color("#ff4fd8"),
            success: color("#4dff9a"),
            warning: color("#ffd24d"),
            danger: color("#ff0000"),
            info: color("#5ce1ff"),
        },
    }
}

async fn render_themed(
    theme: Option<proto::ReportTheme>,
    format: ReportFormat,
) -> Result<Response, RemoteError> {
    backend()
        .handle(themed_command(format, theme), &BackendContext::in_process())
        .await
}

async fn render_command(backend: &ReachabilityBackend, command: Command) -> IncidentReportDoc {
    match backend.handle(command, &BackendContext::in_process()).await {
        Ok(Response::IncidentReport(doc)) => doc,
        other => panic!("expected a report, got {other:?}"),
    }
}

async fn render(backend: &ReachabilityBackend, format: ReportFormat) -> IncidentReportDoc {
    render_command(backend, report_command(format)).await
}

async fn html_of(backend: &ReachabilityBackend) -> String {
    String::from_utf8(render(backend, ReportFormat::Html).await.bytes).expect("html is utf-8")
}

async fn pdf_of(backend: &ReachabilityBackend) -> String {
    String::from_utf8_lossy(&render(backend, ReportFormat::Pdf).await.bytes).to_string()
}

/// The caller's theme reaches the HTML as re-emitted lowercase hex, and
/// the PDF stays on white paper with the theme's accents darkened.
#[tokio::test]
async fn a_valid_theme_colours_the_report() {
    let Ok(Response::IncidentReport(html)) =
        render_themed(Some(light_theme()), ReportFormat::Html).await
    else {
        panic!("a valid theme renders");
    };
    let html = String::from_utf8(html.bytes).expect("utf-8");
    assert!(html.contains("color-scheme:light;--bg:#fafafa"));
    assert!(
        !html.contains("#FAFAFA"),
        "colours are re-emitted, not copied"
    );
    assert!(html.contains("content=\"Paper\""));

    let Ok(Response::IncidentReport(pdf)) =
        render_themed(Some(light_theme()), ReportFormat::Pdf).await
    else {
        panic!("a valid theme renders");
    };
    let themed = String::from_utf8_lossy(&pdf.bytes).to_string();
    let default = pdf_of(&backend()).await;
    assert_ne!(themed, default, "the theme's accents reach the pdf");
}

/// An older app sends no theme; the report renders in the default theme.
#[tokio::test]
async fn a_request_without_a_theme_renders_the_default_theme() {
    let html = html_of(&backend()).await;
    assert!(html.contains("content=\"Glass\""));
    assert!(html.contains("color-scheme:dark;--bg:#030406"));
}

/// Security: a colour that is not exactly `#rrggbb` is refused, so no
/// caller text can inject CSS, SVG or PDF operators; the error names the
/// role and never echoes the input.
#[tokio::test]
async fn a_hostile_theme_is_refused_for_both_formats() {
    let hostile = [
        "#fff",
        "red",
        "#12345g",
        "url(javascript:alert(1))",
        "#000000;}body{background:url(x)}",
        "\"/><script>alert(1)</script>",
        "#ff0000ff",
    ];
    for value in hostile {
        for format in [ReportFormat::Html, ReportFormat::Pdf] {
            let mut theme = light_theme();
            theme.colors.danger = value.to_string();
            let err = render_themed(Some(theme), format)
                .await
                .expect_err("a malformed colour is refused");
            assert_eq!(err.code, ErrorCode::BadRequest);
            assert!(err.message.contains("danger"), "{}", err.message);
            assert!(!err.message.contains(value), "{}", err.message);
        }
    }
    let mut long_name = light_theme();
    long_name.name = "x".repeat(65);
    let err = render_themed(Some(long_name), ReportFormat::Html)
        .await
        .expect_err("an over-long name is refused");
    assert_eq!(err.code, ErrorCode::BadRequest);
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
/// command produces byte-identical documents, so a report can be checksummed.
#[tokio::test]
async fn the_pdf_is_byte_identical_for_identical_input() {
    let first = render(&backend_over(analysed()), ReportFormat::Pdf).await;
    // A second, independently constructed backend - nothing is cached.
    let second = render(&backend_over(analysed()), ReportFormat::Pdf).await;
    assert_eq!(first.bytes, second.bytes);
    assert_eq!(first.file_name, second.file_name);
    assert_eq!(
        html_of(&backend_over(analysed())).await,
        html_of(&backend_over(analysed())).await
    );
}

/// Both formats are rendered from one model, so every fact in one is in
/// the other: the summary, the details, the cause and the operator.
#[tokio::test]
async fn html_and_pdf_render_the_same_model() {
    let backend = backend_over(analysed());
    let html = html_of(&backend).await;
    let pdf = pdf_of(&backend).await;

    for fact in [
        "loss begins at hop 2",
        "AS64500 Example Transit",
        "Example API",
        "no reply",
        "Target went down",
        "Failed checks in a row",
        "Recovered after 7 min",
        "Outage started",
        "Likely cause",
        "The blamed hop is the first one after the last hop that still answered.",
        "Hop 1 (192.0.2.1) still answered.",
        "The blamed hop never replied, so its own numbers are unknown.",
        "Evidence when the incident fired",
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
/// three available to the report path; none may appear in either output,
/// including the analysis, recovery and route sections.
#[tokio::test]
async fn no_check_url_failure_message_or_body_reaches_either_format() {
    let route = FakePillar {
        records: vec![path_changed_record(true)],
        runs: route_runs(),
        ..FakePillar::default()
    };
    let route = backend_over(route);
    let route_command = |format| command_for(ReachabilityEventKind::PathChanged, TS, format);
    let mut documents = Vec::new();
    for backend in [backend(), backend_over(analysed())] {
        documents.push(html_of(&backend).await);
        documents.push(pdf_of(&backend).await);
    }
    for format in [ReportFormat::Html, ReportFormat::Pdf] {
        let doc = render_command(&route, route_command(format)).await;
        documents.push(String::from_utf8_lossy(&doc.bytes).to_string());
    }

    for document in &documents {
        for forbidden in [
            CHECK_URL,
            "hunter2",
            "SUPERSECRET",
            "token=",
            "example.com/health",
            FAILURE_MESSAGE,
            "database password",
        ] {
            assert!(!document.contains(forbidden), "a report leaked {forbidden}");
        }
    }
}

/// The evidence shows only addresses the Read tier already serves through
/// `Events`, `Runs` and the analysis itself - no new address appears.
#[tokio::test]
async fn evidence_only_names_addresses_already_visible_at_read_tier() {
    let html = html_of(&backend_over(analysed())).await;
    let visible = ["192.0.2.1"];
    let mut seen: Vec<String> = Vec::new();
    for (at, _) in html.match_indices("192.0.2.") {
        let tail: String = html[at + 8..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        seen.push(format!("192.0.2.{tail}"));
    }
    assert!(!seen.is_empty());
    for address in seen {
        assert!(visible.contains(&address.as_str()), "{address} is new");
    }
}

/// An outage that has recovered states how long it lasted.
#[tokio::test]
async fn a_recovered_outage_states_its_duration() {
    let html = html_of(&backend_over(analysed())).await;
    assert!(html.contains("<span class=\"status\">Recovered after 7 min</span>"));
    assert!(html.contains("<dt>Down for</dt><dd>7 min</dd>"));
    assert!(html.contains("<dt>Recovered</dt><dd>2023-11-14T22:17:20Z</dd>"));
    assert!(html.contains("<dt>Outage started</dt><dd>2023-11-14T22:10:20Z</dd>"));
}

/// The recovery is found even when it is hours away and a busy target fills
/// every page of events in between.
#[tokio::test]
async fn a_distant_recovery_is_found_past_full_pages() {
    let mut records = vec![incident_record()];
    // Latency noise after the outage started, more than a page's worth.
    records.extend(
        (1..=(RECOVERY_PAGE as i64 * 2)).map(|index| ReachabilityEventRecord {
            event: ReachabilityEvent::HighLatency {
                target_id: "t1".into(),
                rtt_ms: 300.0,
                threshold_ms: 200.0,
                ts_unix_ms: TS + 5 * 60 * MINUTE + index,
            },
            summary: String::new(),
        }),
    );
    records.push(recovered_record(
        TS + 5 * 60 * MINUTE + 10,
        5 * 60 * MINUTE as u64,
    ));
    // A later outage's recovery must not be taken for this one.
    records.push(recovered_record(TS + 50 * 60 * MINUTE, 60_000));
    let backend = backend_over(FakePillar {
        records,
        ..FakePillar::default()
    });
    let html = html_of(&backend).await;
    assert!(html.contains("Recovered after 5 h"), "{html}");
}

/// An outage with no recovery on record says so in words.
#[tokio::test]
async fn an_unresolved_outage_says_not_recovered() {
    let backend = backend_over(FakePillar {
        analysis: Some(analysis()),
        ..FakePillar::default()
    });
    let html = html_of(&backend).await;
    assert!(html.contains("<span class=\"status\">Not recovered</span>"));
    assert!(html.contains("<dt>Recovered</dt><dd>Not recovered</dd>"));
    assert!(pdf_of(&backend).await.contains("(Not recovered)"));
}

/// An incident recorded before analysis existed gets no invented reasons.
#[tokio::test]
async fn an_incident_without_analysis_says_no_evidence_was_recorded() {
    let html = html_of(&backend()).await;
    assert!(html.contains(NO_EVIDENCE));
    assert!(html.contains("<p class=\"hop\">Hop 2 - no reply</p>"));
    assert!(!html.contains("<h3>Why</h3>"));
    assert!(!html.contains("<table class=\"evidence\">"));
    assert!(pdf_of(&backend()).await.contains(NO_EVIDENCE));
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
    let html = html_of(&backend).await;
    assert!(!html.contains("<table class=\"hops\">"), "no hop rows");
    assert!(html.contains("there is no hop table"));
}

#[tokio::test]
async fn a_trace_older_than_the_lookback_is_left_out_of_the_report() {
    let stale = run_at(
        TS - RUN_LOOKBACK_MS - 1_000,
        vec![enriched_hop(), silent_hop()],
    );
    let backend = backend_over(FakePillar {
        runs: vec![stale],
        ..FakePillar::default()
    });
    let html = html_of(&backend).await;
    assert!(!html.contains("<table class=\"hops\">"), "no hop rows");
}

/// With an analysis, the hop table comes from the failing streak - reaching
/// back as far as the streak started, past the fixed hour.
#[tokio::test]
async fn the_hop_table_prefers_a_run_from_the_failing_streak() {
    let mut long_outage = analysis();
    long_outage.streak_started_unix_ms = Some(TS - 3 * 60 * MINUTE);
    let failing = run_at(TS - 2 * 60 * MINUTE, vec![enriched_hop(), silent_hop()]);
    let healthy = run_at(TS - 4 * 60 * MINUTE, vec![enriched_hop()]);
    let backend = backend_over(FakePillar {
        runs: vec![healthy, failing],
        analysis: Some(long_outage),
        ..FakePillar::default()
    });
    let html = html_of(&backend).await;
    assert!(html.contains(
        "Hops from the traced check at 2023-11-14T20:13:20Z, one of the checks behind this incident."
    ));
    assert!(html.contains("<tr class=\"blamed\"><td class=\"num\">2</td>"));
}

/// When only a healthy run from before the streak is stored, the evidence
/// recorded with the incident stands in rather than an unrelated trace.
#[tokio::test]
async fn the_evidence_stands_in_when_no_failing_run_is_stored() {
    let healthy = run_at(TS - 10 * MINUTE, vec![enriched_hop()]);
    let backend = backend_over(FakePillar {
        runs: vec![healthy],
        analysis: Some(analysis()),
        ..FakePillar::default()
    });
    let html = html_of(&backend).await;
    assert!(html.contains("the hops recorded with the incident"));
    // Hop 3 exists only in the evidence window.
    assert!(html.contains("<tr><td class=\"num\">3</td><td class=\"addr\">-</td>"));
    assert!(html.contains("<tr class=\"blamed\"><td class=\"num\">2</td>"));
}

/// Without an analysis the newest run in the hour before is used, and the
/// note names it for what it is; the run that fired the incident shares its
/// timestamp and counts as failing.
#[tokio::test]
async fn without_analysis_the_newest_earlier_run_is_named() {
    let earlier = backend_over(FakePillar {
        runs: vec![run_at(TS - 5 * MINUTE, vec![enriched_hop(), silent_hop()])],
        ..FakePillar::default()
    });
    assert!(html_of(&earlier).await.contains(
        "Hops from the traced check at 2023-11-14T22:08:20Z, the newest one at or before the incident."
    ));
    assert!(html_of(&backend()).await.contains(
        "Hops from the traced check at 2023-11-14T22:13:20Z, one of the checks behind this incident."
    ));
}

fn path_changed_record(labelled: bool) -> ReachabilityEventRecord {
    let label = |asn: u32, name: &str, country: &str| {
        Some(HopLabel {
            rdns: Some("hop.example.net".into()),
            asn: Some(asn),
            as_name: Some(name.into()),
            country: Some(country.into()),
        })
    };
    ReachabilityEventRecord {
        event: ReachabilityEvent::PathChanged {
            target_id: "t1".into(),
            baseline: vec![Some(ip(1)), Some(ip(2)), Some(ip(9))],
            observed: vec![Some(ip(1)), Some(ip(5)), Some(ip(6)), Some(ip(9))],
            baseline_labels: if labelled {
                vec![
                    label(64500, "Home", "US"),
                    label(64501, "Old Transit", "US"),
                    label(64509, "Target", "US"),
                ]
            } else {
                Vec::new()
            },
            observed_labels: if labelled {
                vec![
                    label(64500, "Home", "US"),
                    label(64505, "New Transit", "DE"),
                    label(64506, "New Transit", "DE"),
                    label(64509, "Target", "US"),
                ]
            } else {
                Vec::new()
            },
            ts_unix_ms: TS,
        },
        summary: "Example API now takes a different route (3 -> 4 hops, first at hop 2)".into(),
    }
}

/// Runs that measured each route: the old one before the change, the new
/// one at it.
fn route_runs() -> Vec<ProbeRun> {
    let hop = |ttl: u8, last: u8, rtt: f64| HopStat {
        ttl,
        address: Some(ip(last)),
        rtt_avg_ms: Some(rtt),
        ..enriched_hop()
    };
    vec![
        run_at(
            TS - 30 * MINUTE,
            vec![hop(1, 1, 1.0), hop(2, 2, 12.0), hop(3, 9, 20.0)],
        ),
        run_at(
            TS,
            vec![
                hop(1, 1, 1.5),
                hop(2, 5, 30.0),
                hop(3, 6, 35.0),
                hop(4, 9, 40.0),
            ],
        ),
    ]
}

/// A route change shows both routes, what changed and RTT on either side.
#[tokio::test]
async fn a_route_change_report_compares_both_routes() {
    let backend = backend_over(FakePillar {
        records: vec![path_changed_record(true)],
        runs: route_runs(),
        ..FakePillar::default()
    });
    let html = String::from_utf8(
        render_command(
            &backend,
            command_for(ReachabilityEventKind::PathChanged, TS, ReportFormat::Html),
        )
        .await
        .bytes,
    )
    .unwrap();
    assert!(html.contains("<span class=\"badge info\">Route changed</span>"));
    assert!(html.contains(
        "The route now has 4 hops instead of 3; the first difference is at hop 2 (AS64501 Old Transit (192.0.2.2) -&gt; AS64505 New Transit (192.0.2.5))."
    ));
    assert_eq!(html.matches("<svg ").count(), 2, "both routes are drawn");
    assert!(html.contains("<dt>First difference</dt><dd>Hop 2</dd>"));
    // The old hop's RTT comes from the run before the change, the new one's
    // from the run at it.
    assert!(html.contains("<td class=\"num\">12.0 ms</td><td>AS64505 New Transit (192.0.2.5)</td><td class=\"num\">30.0 ms</td>"));
    assert!(html.contains("The countries on the route changed from US to US, DE."));
    assert!(
        !html.contains("hop.example.net"),
        "rDNS is not a route label"
    );
    assert!(!html.contains("<table class=\"hops\">"));

    let pdf = String::from_utf8_lossy(
        &render_command(
            &backend,
            command_for(ReachabilityEventKind::PathChanged, TS, ReportFormat::Pdf),
        )
        .await
        .bytes,
    )
    .to_string();
    for expected in [
        "(Before the change)",
        "(After the change)",
        "(changed)",
        "(12.0 ms)",
    ] {
        assert!(pdf.contains(expected), "pdf is missing {expected}");
    }
}

/// A route change recorded before labels existed renders addresses only.
#[tokio::test]
async fn a_legacy_route_change_renders_addresses_only() {
    let backend = backend_over(FakePillar {
        records: vec![path_changed_record(false)],
        runs: Vec::new(),
        ..FakePillar::default()
    });
    let html = String::from_utf8(
        render_command(
            &backend,
            command_for(ReachabilityEventKind::PathChanged, TS, ReportFormat::Html),
        )
        .await
        .bytes,
    )
    .unwrap();
    assert!(html.contains("first difference is at hop 2 (192.0.2.2 -&gt; 192.0.2.5)"));
    assert!(!html.contains("AS6450"));
    assert!(
        html.contains("<td class=\"num\">-</td>"),
        "no RTT without runs"
    );
}

/// An incident that was never recorded is refused rather than rendered as
/// an empty report, which would look like a real, clean incident.
#[tokio::test]
async fn an_unrecorded_incident_is_refused() {
    let backend = backend();
    let missing = command_for(ReachabilityEventKind::PathChanged, TS, ReportFormat::Html);
    let err = backend
        .handle(missing, &BackendContext::in_process())
        .await
        .expect_err("an unknown incident must be refused");
    assert_eq!(err.code, ErrorCode::BadRequest);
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
    let observed = Observations {
        trace: Trace::Run {
            hops: vec![enriched_hop(), silent_hop()],
            finished_unix_ms: TS,
            failing: false,
        },
        ..Observations::default()
    };
    let model = incident_model(&incident_record(), "Example API", &observed);
    assert_eq!(model.hops.len(), 2);
    assert!(!model.hops[0].blamed, "hop 1 answered");
    assert!(model.hops[1].blamed, "hop 2 is the blamed hop");
    assert_eq!(model.hops[0].as_name.as_deref(), Some("Example Transit"));
    // A silent hop keeps unknown values absent, never 0.
    assert_eq!(model.hops[1].address, None);
    assert_eq!(model.hops[1].rtt_avg_ms, None);
    assert_eq!(model.kind, "Target went down");
    assert_eq!(model.title(), "Example API - Target went down");
}

/// Each kind carries its own numbers into the details grid.
#[test]
fn every_kind_maps_to_its_detail() {
    let loss = ReachabilityEvent::PacketLoss {
        target_id: "t1".into(),
        loss_pct: 30.0,
        threshold_pct: 20.0,
        from_hop: Some(HopRef {
            ttl: 4,
            address: Some(ip(4)),
            enrichment: Some(HopEnrichment {
                asn: Some(64504),
                ..HopEnrichment::default()
            }),
        }),
        ts_unix_ms: TS,
    };
    assert_eq!(
        detail(&loss),
        IncidentDetail::PacketLoss {
            loss_pct: 30.0,
            threshold_pct: 20.0,
            from_ttl: Some(4)
        }
    );
    assert_eq!(
        blamed_hop(&loss),
        Some(BlamedHop {
            ttl: 4,
            operator: Some("AS64504".into()),
            address: Some("192.0.2.4".into()),
        })
    );
    let silent = ReachabilityEvent::HopsSilentDestinationReachable {
        target_id: "t1".into(),
        ts_unix_ms: TS,
    };
    assert_eq!(detail(&silent), IncidentDetail::HopsSilent);
    assert_eq!(blamed_hop(&silent), None);
    let model = incident_model(
        &ReachabilityEventRecord {
            event: silent,
            summary: String::new(),
        },
        "Example API",
        &Observations::default(),
    );
    assert!(model.cause.is_none(), "a silent route blames no hop");
}
