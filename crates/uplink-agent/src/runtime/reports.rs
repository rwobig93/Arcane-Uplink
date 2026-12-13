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
//! backend the IPC dispatcher serves - `Events` for the incident and its
//! recovery, `Target` for its display name, `IncidentAnalysis` for the
//! evidence recorded when it fired and `Runs` for the trace - so a report can
//! never show something the agent did not record, and no second data path
//! exists to drift from the first. Both output formats are then rendered from
//! that single [`IncidentReport`] model, so HTML and PDF cannot disagree.
//!
//! ## What may not reach a report (privilege review finding F1)
//!
//! A report is meant to be shared outside the machine, so [`incident_model`]
//! is deliberately narrow. It copies only the server-built incident summary,
//! the numbers the event itself carries, the target's display name, the
//! recorded analysis (hop addresses, ASNs and loss/RTT figures that `Events`
//! and `RollingHops` already show a Read caller), recovery timestamps, route
//! labels and traced hop statistics. It never copies:
//!
//! * the target's `ServiceCheck` - `CheckKind::Http` carries a full URL,
//!   userinfo and query string included, which is exactly the "full URL with
//!   credentials" F1 forbids;
//! * any `ProbeFailure::message`;
//! * any response body.
//!
//! `no_check_url_failure_message_or_body_reaches_either_format` asserts this
//! against both rendered outputs and fails if any of them is ever added.

use std::net::IpAddr;
use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::mpsc;
use uplink_collectors::service::{BackendContext, PillarBackend, SharedBackend};
use uplink_core::reports::{
    BlamedHop, CauseAnalysis, CauseRule, Caveat, EvidenceRole, IncidentDetail, IncidentInput,
    IncidentReport, PaletteInput, ReportEvidenceRow, ReportHop, ReportOutage, ReportTheme,
    RouteComparison, RouteHop, ThemeMode, TraceSource,
};
use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::query::{EventQuery, TimeRange, UnixMs};
use uplink_proto::reachability::{
    self as proto, AnalysisCaveat, CauseBasis, Command, Event, HopEnrichment, HopLabel, HopRole,
    HopStat, IncidentAnalysis, IncidentReportDoc, ProbeRun, ReachabilityEvent,
    ReachabilityEventKind, ReachabilityEventRecord, ReadCommand, ReportFormat, Response, Topic,
};

/// Shorthand for the reachability pillar's backend handle.
type ReachabilityBackend = SharedBackend<Command, Topic>;

/// An outage can emit several events in the same millisecond (`EndpointDown`
/// and `HopFailure` share a timestamp), so the lookup asks for more than one.
const INCIDENTS_AT_ONE_MS: u32 = 64;
/// How far back to look for the traced run an incident belongs to when the
/// incident records no streak start.
const RUN_LOOKBACK_MS: i64 = 60 * 60 * 1_000;
/// Runs considered when picking that trace.
const RUN_CANDIDATES: u32 = 64;
/// How far around a route change to look for runs that measured each route.
const ROUTE_RUN_WINDOW_MS: i64 = 2 * 60 * 60 * 1_000;
/// The first window searched for an outage's recovery; each later window
/// doubles, up to [`RECOVERY_HORIZON_MS`].
const RECOVERY_FIRST_WINDOW_MS: i64 = 60 * 60 * 1_000;
/// Longer than any event retention, so a stored recovery is always found.
const RECOVERY_HORIZON_MS: i64 = 400 * 24 * 60 * 60 * 1_000;
/// Events read per recovery query, and how many narrowing queries one window
/// may take when a busy target fills a page.
const RECOVERY_PAGE: u32 = 500;
const RECOVERY_PAGES_PER_WINDOW: usize = 16;
/// Upper bound on each `-`-separated part of a suggested file name.
const FILE_NAME_PART: usize = 64;

/// Serves incident reports in front of the real reachability backend.
pub struct IncidentReportBackend {
    inner: ReachabilityBackend,
}

/// Whether the outage an incident belongs to has ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Recovery {
    /// Not an outage, or the lookup failed: the report claims nothing.
    #[default]
    Unknown,
    Recovered {
        ts_unix_ms: UnixMs,
        down_for_ms: u64,
    },
    NotRecovered,
}

/// The run the hop table is taken from.
#[derive(Debug, Clone, PartialEq, Default)]
enum Trace {
    #[default]
    Missing,
    Run {
        hops: Vec<HopStat>,
        finished_unix_ms: UnixMs,
        /// One of the runs behind the incident - the failing streak or the
        /// run that raised it - rather than an earlier one.
        failing: bool,
    },
    /// The hops recorded with the analysis; the runs are gone.
    Evidence,
}

/// Everything read for one report beyond the incident itself.
#[derive(Debug, Clone, Default)]
struct Observations {
    analysis: Option<IncidentAnalysis>,
    recovery: Recovery,
    trace: Trace,
    /// Runs around a route change, newest first, for per-hop RTTs.
    route_runs: Vec<ProbeRun>,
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
        theme: ReportTheme,
        ctx: &BackendContext,
    ) -> Result<IncidentReportDoc, RemoteError> {
        let record = self.incident(target_id, kind, ts_unix_ms, ctx).await?;
        let target_name = self.target_name(target_id, ctx).await;
        let observations = self.observe(&record, ctx).await;
        let report = IncidentReport {
            theme,
            ..incident_model(&record, &target_name, &observations)
        };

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

    /// The lookups one incident's report needs, by kind.
    async fn observe(
        &self,
        record: &ReachabilityEventRecord,
        ctx: &BackendContext,
    ) -> Observations {
        let event = &record.event;
        let target_id = event.target_id();
        let ts = event.ts_unix_ms();
        let kind = event.kind();
        if let ReachabilityEvent::PathChanged { .. } = event {
            return Observations {
                route_runs: self.route_runs(target_id, ts, ctx).await,
                ..Observations::default()
            };
        }
        let analysis = if blames_a_hop(kind) {
            self.analysis(target_id, kind, ts, ctx).await
        } else {
            None
        };
        let recovery = if matches!(
            kind,
            ReachabilityEventKind::EndpointDown | ReachabilityEventKind::HopFailure
        ) {
            self.recovery_after(target_id, ts, ctx).await
        } else {
            Recovery::Unknown
        };
        let trace = self.trace_for(target_id, ts, analysis.as_ref(), ctx).await;
        Observations {
            analysis,
            recovery,
            trace,
            route_runs: Vec::new(),
        }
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

    /// The analysis recorded with the incident. `None` for an incident
    /// recorded before analysis existed - the report then says no evidence
    /// was recorded rather than inventing any.
    async fn analysis(
        &self,
        target_id: &str,
        kind: ReachabilityEventKind,
        ts_unix_ms: UnixMs,
        ctx: &BackendContext,
    ) -> Option<IncidentAnalysis> {
        match self
            .read(
                ReadCommand::IncidentAnalysis {
                    target_id: target_id.to_string(),
                    kind,
                    ts_unix_ms,
                },
                ctx,
            )
            .await
        {
            Ok(Response::IncidentAnalysis(analysis)) => analysis,
            _ => None,
        }
    }

    /// The `EndpointRecovered` that ended the outage an incident belongs to.
    ///
    /// Events are served newest first, so the search walks forward in
    /// doubling windows and, inside a window that fills a page, narrows the
    /// window to the part not yet seen; the earliest recovery wins. Another
    /// `EndpointDown` before any recovery means the outage's end was not
    /// recorded, so nothing is claimed.
    async fn recovery_after(
        &self,
        target_id: &str,
        ts_unix_ms: UnixMs,
        ctx: &BackendContext,
    ) -> Recovery {
        let horizon = ts_unix_ms.saturating_add(RECOVERY_HORIZON_MS);
        let mut start = ts_unix_ms.saturating_add(1);
        let mut span = RECOVERY_FIRST_WINDOW_MS;
        while start < horizon {
            let end = start.saturating_add(span).min(horizon);
            match self.first_outage_event(target_id, start, end, ctx).await {
                Err(()) => return Recovery::Unknown,
                Ok(Some(ReachabilityEvent::EndpointRecovered {
                    down_for_ms,
                    ts_unix_ms,
                    ..
                })) => {
                    return Recovery::Recovered {
                        ts_unix_ms,
                        down_for_ms,
                    }
                }
                Ok(Some(_)) => return Recovery::Unknown,
                Ok(None) => {}
            }
            start = end;
            span = span.saturating_mul(2);
        }
        Recovery::NotRecovered
    }

    /// The earliest `EndpointRecovered` or `EndpointDown` of the target in
    /// `start..end`.
    async fn first_outage_event(
        &self,
        target_id: &str,
        start: UnixMs,
        mut end: UnixMs,
        ctx: &BackendContext,
    ) -> Result<Option<ReachabilityEvent>, ()> {
        let mut earliest: Option<ReachabilityEvent> = None;
        for _ in 0..RECOVERY_PAGES_PER_WINDOW {
            let query = EventQuery::new(TimeRange::new(start, end), RECOVERY_PAGE);
            let Ok(Response::Events(records)) = self
                .read(
                    ReadCommand::Events {
                        target_id: Some(target_id.to_string()),
                        query,
                    },
                    ctx,
                )
                .await
            else {
                return Err(());
            };
            let page_full = records.len() >= RECOVERY_PAGE as usize;
            let oldest = records.iter().map(|record| record.event.ts_unix_ms()).min();
            let found = records
                .into_iter()
                .map(|record| record.event)
                .filter(|event| {
                    event.target_id() == target_id
                        && query.range.contains(event.ts_unix_ms())
                        && matches!(
                            event.kind(),
                            ReachabilityEventKind::EndpointRecovered
                                | ReachabilityEventKind::EndpointDown
                        )
                })
                .min_by_key(|event| (event.ts_unix_ms(), event.kind() as u8));
            if let Some(event) = found {
                if earliest
                    .as_ref()
                    .is_none_or(|known| event.ts_unix_ms() <= known.ts_unix_ms())
                {
                    earliest = Some(event);
                }
            }
            // A full page holds the newest events only; anything older is
            // still unseen, so look again below the oldest one returned.
            match oldest {
                Some(oldest) if page_full && oldest.saturating_add(1) < end => {
                    end = oldest.saturating_add(1);
                }
                _ => return Ok(earliest),
            }
        }
        Ok(earliest)
    }

    /// The traced run the hop table comes from.
    ///
    /// With a recorded streak start the search reaches back to it, however
    /// long the outage, and prefers a run from the failing streak - the same
    /// runs the analysis was made from. Without one in storage the evidence
    /// recorded with the analysis stands in, because an older, healthy trace
    /// may show nothing of the cause. Without an analysis the newest traced
    /// run within the last hour is used.
    async fn trace_for(
        &self,
        target_id: &str,
        ts_unix_ms: UnixMs,
        analysis: Option<&IncidentAnalysis>,
        ctx: &BackendContext,
    ) -> Trace {
        let streak_start = analysis.and_then(|analysis| analysis.streak_started_unix_ms);
        let lookback_start = ts_unix_ms.saturating_sub(RUN_LOOKBACK_MS);
        let from = streak_start.map_or(lookback_start, |start| start.min(lookback_start));
        let newest = self
            .runs(target_id, from, ts_unix_ms.saturating_add(1), ctx)
            .await
            .into_iter()
            .filter(|run| run.finished_unix_ms <= ts_unix_ms && !run.hops.is_empty())
            // Picked by timestamp rather than by trusting the reply's ordering.
            .max_by_key(|run| run.finished_unix_ms);
        let has_evidence = analysis.is_some_and(|analysis| !analysis.hops.is_empty());
        let failing_since = streak_start.unwrap_or(ts_unix_ms);
        match newest {
            Some(run) if run.finished_unix_ms >= failing_since => Trace::Run {
                hops: run.hops,
                finished_unix_ms: run.finished_unix_ms,
                failing: true,
            },
            _ if has_evidence => Trace::Evidence,
            Some(run) if run.finished_unix_ms >= lookback_start => Trace::Run {
                hops: run.hops,
                finished_unix_ms: run.finished_unix_ms,
                failing: false,
            },
            _ => Trace::Missing,
        }
    }

    /// Traced runs around a route change, newest first, so each hop's RTT
    /// can be read from the newest run that saw that hop at that TTL.
    async fn route_runs(
        &self,
        target_id: &str,
        ts_unix_ms: UnixMs,
        ctx: &BackendContext,
    ) -> Vec<ProbeRun> {
        let mut runs: Vec<ProbeRun> = self
            .runs(
                target_id,
                ts_unix_ms.saturating_sub(ROUTE_RUN_WINDOW_MS),
                ts_unix_ms.saturating_add(1),
                ctx,
            )
            .await
            .into_iter()
            .filter(|run| run.finished_unix_ms <= ts_unix_ms && !run.hops.is_empty())
            .collect();
        runs.sort_by_key(|run| std::cmp::Reverse(run.finished_unix_ms));
        runs
    }

    /// The target's runs in `start..end`; empty when the read fails, which
    /// is normal for a target that never traces.
    async fn runs(
        &self,
        target_id: &str,
        start: UnixMs,
        end: UnixMs,
        ctx: &BackendContext,
    ) -> Vec<ProbeRun> {
        let query = EventQuery::new(TimeRange::new(start, end), RUN_CANDIDATES);
        match self
            .read(
                ReadCommand::Runs {
                    target_id: target_id.to_string(),
                    query,
                },
                ctx,
            )
            .await
        {
            Ok(Response::Runs(runs)) => runs,
            _ => Vec::new(),
        }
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
                theme,
            }) => {
                let theme = report_theme(theme.as_deref())?;
                let doc = self
                    .document(&target_id, kind, ts_unix_ms, format, theme, ctx)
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

/// Kinds the engine records an analysis for.
fn blames_a_hop(kind: ReachabilityEventKind) -> bool {
    matches!(
        kind,
        ReachabilityEventKind::EndpointDown
            | ReachabilityEventKind::HopFailure
            | ReachabilityEventKind::PacketLoss
    )
}

/// Builds the neutral report model from Read-tier pillar data.
///
/// See this module's header for what is deliberately excluded and why.
fn incident_model(
    record: &ReachabilityEventRecord,
    target_name: &str,
    observed: &Observations,
) -> IncidentReport {
    let event = &record.event;
    let analysis = observed.analysis.as_ref();
    let blamed = analysis
        .map(|analysis| analysis.cause.ttl)
        .or_else(|| blamed_ttl(event));

    let (hops, trace) = match &observed.trace {
        _ if matches!(event, ReachabilityEvent::PathChanged { .. }) => {
            (Vec::new(), TraceSource::RouteChange)
        }
        Trace::Run {
            hops,
            finished_unix_ms,
            failing,
        } => (
            hops.iter().map(|hop| report_hop(hop, blamed)).collect(),
            if *failing {
                TraceSource::FailingRun {
                    finished_unix_ms: *finished_unix_ms,
                }
            } else {
                TraceSource::EarlierRun {
                    finished_unix_ms: *finished_unix_ms,
                }
            },
        ),
        Trace::Evidence => match analysis {
            Some(analysis) => (evidence_hops(analysis), TraceSource::Evidence),
            None => (Vec::new(), TraceSource::Missing),
        },
        Trace::Missing => (Vec::new(), TraceSource::Missing),
    };

    let outage = match observed.recovery {
        Recovery::Unknown => None,
        Recovery::NotRecovered => Some(ReportOutage {
            started_unix_ms: analysis.and_then(|analysis| analysis.streak_started_unix_ms),
            recovered_unix_ms: None,
            duration_ms: None,
        }),
        Recovery::Recovered {
            ts_unix_ms,
            down_for_ms,
        } => Some(ReportOutage {
            started_unix_ms: analysis
                .and_then(|analysis| analysis.streak_started_unix_ms)
                .or_else(|| {
                    i64::try_from(down_for_ms)
                        .ok()
                        .map(|down| ts_unix_ms.saturating_sub(down))
                }),
            recovered_unix_ms: Some(ts_unix_ms),
            duration_ms: Some(down_for_ms),
        }),
    };

    IncidentReport::from_input(IncidentInput {
        target_id: event.target_id().to_string(),
        target_name: target_name.to_string(),
        detail: detail(event),
        // The server-built summary verbatim, so a report, the incident log and
        // the alerts centre all read the same.
        summary: record.summary.clone(),
        occurred_unix_ms: event.ts_unix_ms(),
        hops,
        trace,
        analysis: analysis.map(cause_analysis),
        blamed: blamed_hop(event),
        outage,
        route_change: route_comparison(event, &observed.route_runs),
    })
}

/// The kind with the numbers its event carries.
fn detail(event: &ReachabilityEvent) -> IncidentDetail {
    match event {
        ReachabilityEvent::EndpointDown {
            consecutive_failures,
            ..
        } => IncidentDetail::Outage {
            consecutive_failures: *consecutive_failures,
        },
        ReachabilityEvent::EndpointRecovered { down_for_ms, .. } => IncidentDetail::Recovered {
            down_for_ms: *down_for_ms,
        },
        ReachabilityEvent::HighLatency {
            rtt_ms,
            threshold_ms,
            ..
        } => IncidentDetail::HighLatency {
            rtt_ms: *rtt_ms,
            threshold_ms: *threshold_ms,
        },
        ReachabilityEvent::PacketLoss {
            loss_pct,
            threshold_pct,
            from_hop,
            ..
        } => IncidentDetail::PacketLoss {
            loss_pct: *loss_pct,
            threshold_pct: *threshold_pct,
            from_ttl: from_hop.as_ref().map(|hop| hop.ttl),
        },
        ReachabilityEvent::PathChanged { .. } => IncidentDetail::RouteChange,
        ReachabilityEvent::HopFailure {
            hop,
            consecutive_failures,
            ..
        } => IncidentDetail::HopFailure {
            ttl: hop.ttl,
            consecutive_failures: *consecutive_failures,
        },
        ReachabilityEvent::HopsSilentDestinationReachable { .. } => IncidentDetail::HopsSilent,
    }
}

/// The caller's theme, validated; the default theme when none was sent.
///
/// Colours are presentation only, but they end up inside CSS, SVG and PDF
/// operators, so each must parse as exactly `#rrggbb` and is re-emitted from
/// the parsed value. A malformed theme is refused outright rather than
/// silently replaced, and the error names the role, never the input.
fn report_theme(theme: Option<&proto::ReportTheme>) -> Result<ReportTheme, RemoteError> {
    let Some(theme) = theme else {
        return Ok(ReportTheme::default());
    };
    let colors = &theme.colors;
    let palette = PaletteInput {
        base: &colors.base,
        panel: &colors.panel,
        border: &colors.border,
        text: &colors.text,
        text_muted: &colors.text_muted,
        accent: &colors.accent,
        accent2: &colors.accent2,
        success: &colors.success,
        warning: &colors.warning,
        danger: &colors.danger,
        info: &colors.info,
    }
    .parse();
    let mode = match theme.mode {
        proto::ReportThemeMode::Dark => ThemeMode::Dark,
        proto::ReportThemeMode::Light => ThemeMode::Light,
    };
    palette
        .and_then(|palette| ReportTheme::new(&theme.name, mode, palette))
        .map_err(|err| {
            RemoteError::new(
                ErrorCode::BadRequest,
                format!("invalid report theme: {err}"),
            )
        })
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

/// The hop an event names, as the report shows it without evidence.
fn blamed_hop(event: &ReachabilityEvent) -> Option<BlamedHop> {
    let hop = match event {
        ReachabilityEvent::EndpointDown { blamed_hop, .. } => blamed_hop.as_ref()?,
        ReachabilityEvent::PacketLoss { from_hop, .. } => from_hop.as_ref()?,
        ReachabilityEvent::HopFailure { hop, .. } => hop,
        _ => return None,
    };
    Some(BlamedHop {
        ttl: hop.ttl,
        operator: as_operator(
            hop.enrichment
                .as_ref()
                .map(|e| (e.asn, e.as_name.as_deref())),
        ),
        address: hop.address.map(|address| address.to_string()),
    })
}

/// "AS64500 Example", from whichever of the two is known.
fn as_operator(parts: Option<(Option<u32>, Option<&str>)>) -> Option<String> {
    let (asn, name) = parts?;
    let mut words = Vec::new();
    if let Some(asn) = asn {
        words.push(format!("AS{asn}"));
    }
    if let Some(name) = name {
        words.push(name.to_string());
    }
    (!words.is_empty()).then(|| words.join(" "))
}

/// The recorded analysis in neutral terms. Only addresses, ASNs and the
/// measured numbers cross over - the same data `Events` and `RollingHops`
/// already serve at Read tier.
fn cause_analysis(analysis: &IncidentAnalysis) -> CauseAnalysis {
    let enrichment: Option<&HopEnrichment> = analysis.cause.enrichment.as_ref();
    CauseAnalysis {
        rule: Some(match analysis.basis {
            CauseBasis::NoHopAnswered => CauseRule::NoHopAnswered,
            CauseBasis::LastAnsweringHop => CauseRule::LastAnsweringHop,
            CauseBasis::LossOnset => CauseRule::LossOnset,
            CauseBasis::DestinationOnlyLoss => CauseRule::DestinationOnlyLoss,
        }),
        ttl: analysis.cause.ttl,
        operator: as_operator(enrichment.map(|e| (e.asn, e.as_name.as_deref()))),
        address: analysis.cause.address.map(|address| address.to_string()),
        failed_runs: analysis.failed_runs,
        streak_started_unix_ms: analysis.streak_started_unix_ms,
        destination_loss_pct: analysis.destination_loss_pct,
        persistence_ratio: analysis.persistence_ratio,
        evidence: analysis
            .hops
            .iter()
            .map(|hop| ReportEvidenceRow {
                ttl: hop.ttl,
                address: hop.address.map(|address| address.to_string()),
                role: Some(match hop.role {
                    HopRole::Upstream => EvidenceRole::Upstream,
                    HopRole::Cause => EvidenceRole::Cause,
                    HopRole::Downstream => EvidenceRole::Downstream,
                    HopRole::Destination => EvidenceRole::Destination,
                }),
                answered: hop.answered,
                sent: hop.sent,
                received: hop.received,
                loss_pct: hop.loss_pct,
                rtt_avg_ms: hop.rtt_avg_ms,
                rtt_healthy_ms: hop.rtt_healthy_ms,
            })
            .collect(),
        caveats: analysis
            .caveats
            .iter()
            .map(|caveat| match caveat {
                AnalysisCaveat::RateLimitedHopsSkipped { ttls } => {
                    Caveat::RateLimitedHopsSkipped(ttls.clone())
                }
                AnalysisCaveat::CauseDidNotReply => Caveat::CauseDidNotReply,
                AnalysisCaveat::LossOnlyAtDestination => Caveat::LossOnlyAtDestination,
                AnalysisCaveat::NoTraceData => Caveat::NoTraceData,
                AnalysisCaveat::SingleRunEvidence => Caveat::SingleRunEvidence,
                AnalysisCaveat::EnrichmentUnavailable => Caveat::EnrichmentUnavailable,
            })
            .collect(),
    }
}

/// The evidence window as hop table rows, for when the runs are pruned. Only
/// the cause carries its operator; the analysis keeps no other enrichment.
fn evidence_hops(analysis: &IncidentAnalysis) -> Vec<ReportHop> {
    let enrichment = analysis.cause.enrichment.as_ref();
    analysis
        .hops
        .iter()
        .map(|hop| {
            let is_cause = hop.role == HopRole::Cause;
            ReportHop {
                ttl: hop.ttl,
                address: hop.address.map(|address| address.to_string()),
                asn: enrichment.filter(|_| is_cause).and_then(|e| e.asn),
                as_name: enrichment
                    .filter(|_| is_cause)
                    .and_then(|e| e.as_name.clone()),
                sent: hop.sent,
                received: hop.received,
                loss_pct: Some(hop.loss_pct),
                rtt_avg_ms: hop.rtt_avg_ms,
                blamed: is_cause,
            }
        })
        .collect()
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

/// Both routes of a `PathChanged`, each hop with the RTT of the newest run
/// that saw that address at that TTL. Labels are absent on rows written
/// before they existed; those routes show addresses only.
fn route_comparison(event: &ReachabilityEvent, runs: &[ProbeRun]) -> Option<RouteComparison> {
    let ReachabilityEvent::PathChanged {
        baseline,
        observed,
        baseline_labels,
        observed_labels,
        ..
    } = event
    else {
        return None;
    };
    let route = |addresses: &[Option<IpAddr>], labels: &[Option<HopLabel>]| -> Vec<RouteHop> {
        addresses
            .iter()
            .enumerate()
            .map(|(index, address)| {
                let label = labels.get(index).and_then(Option::as_ref);
                let ttl = u8::try_from(index + 1).ok();
                RouteHop {
                    address: address.map(|address| address.to_string()),
                    operator: as_operator(label.map(|label| (label.asn, label.as_name.as_deref()))),
                    country: label.and_then(|label| label.country.clone()),
                    rtt_avg_ms: ttl
                        .zip(*address)
                        .and_then(|(ttl, address)| measured_rtt(runs, ttl, address)),
                }
            })
            .collect()
    };
    Some(RouteComparison::compare(
        route(baseline, baseline_labels),
        route(observed, observed_labels),
    ))
}

/// The average RTT of `address` at `ttl` in the newest run that saw it there.
fn measured_rtt(runs: &[ProbeRun], ttl: u8, address: IpAddr) -> Option<f64> {
    runs.iter().find_map(|run| {
        run.hops
            .iter()
            .find(|hop| hop.ttl == ttl && hop.address == Some(address))
            .and_then(|hop| hop.rtt_avg_ms)
    })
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
mod tests;
