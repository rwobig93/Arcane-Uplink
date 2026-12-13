//! Report wording: every sentence and label a report shows, built from
//! neutral inputs.
//!
//! Callers map their own incident types into [`IncidentInput`] (and
//! [`CauseAnalysis`] for the recorded evidence); [`IncidentReport::from_input`]
//! turns that into a worded model. Keeping the vocabulary in one place lets the
//! HTML and PDF renderers stay pure layout, and keeps it in step with the
//! app's own wording for the same concepts.
//!
//! Output is deterministic: numbers are formatted to fixed precision and
//! nothing iterates a map.

use super::model::{
    EvidenceRole, IncidentReport, ReportCause, ReportEvidenceRow, ReportFact, ReportHop,
    ReportOutage, ReportSeverity,
};
use super::route::RouteComparison;
use super::{format_unix_ms, ReportTheme};

/// Shown in place of an explanation for an incident recorded without one.
pub const NO_EVIDENCE: &str = "No evidence was recorded for this incident.";

/// What happened, with the numbers each kind carries.
#[derive(Debug, Clone, PartialEq)]
pub enum IncidentDetail {
    /// The target stopped answering.
    Outage {
        consecutive_failures: u32,
    },
    /// The outage localised to one hop.
    HopFailure {
        ttl: u8,
        consecutive_failures: u32,
    },
    HighLatency {
        rtt_ms: f64,
        threshold_ms: f64,
    },
    PacketLoss {
        loss_pct: f64,
        threshold_pct: f64,
        /// Where the loss begins, when localisation named a hop.
        from_ttl: Option<u8>,
    },
    RouteChange,
    Recovered {
        down_for_ms: u64,
    },
    /// Every hop silent while the target answers.
    HopsSilent,
}

impl IncidentDetail {
    /// The readable kind, matching the app's incident labels.
    pub fn label(&self) -> &'static str {
        match self {
            IncidentDetail::Outage { .. } => "Target went down",
            IncidentDetail::HopFailure { .. } => "A hop on the route failed",
            IncidentDetail::HighLatency { .. } => "High latency",
            IncidentDetail::PacketLoss { .. } => "Packet loss",
            IncidentDetail::RouteChange => "Route changed",
            IncidentDetail::Recovered { .. } => "Target recovered",
            IncidentDetail::HopsSilent => "Route hops silent but target reachable",
        }
    }

    pub fn severity(&self) -> ReportSeverity {
        match self {
            IncidentDetail::Outage { .. } | IncidentDetail::HopFailure { .. } => {
                ReportSeverity::Danger
            }
            IncidentDetail::HighLatency { .. } | IncidentDetail::PacketLoss { .. } => {
                ReportSeverity::Warning
            }
            IncidentDetail::RouteChange | IncidentDetail::HopsSilent => ReportSeverity::Info,
            IncidentDetail::Recovered { .. } => ReportSeverity::Success,
        }
    }

    /// Kinds whose engine localises a hop, so a likely cause section belongs
    /// in the report even when no evidence was recorded.
    pub fn blames_a_hop(&self) -> bool {
        matches!(
            self,
            IncidentDetail::Outage { .. }
                | IncidentDetail::HopFailure { .. }
                | IncidentDetail::PacketLoss { .. }
        )
    }

    /// Kinds that are, or end, an outage with a down time.
    pub fn is_outage(&self) -> bool {
        matches!(
            self,
            IncidentDetail::Outage { .. }
                | IncidentDetail::HopFailure { .. }
                | IncidentDetail::Recovered { .. }
        )
    }

    fn loss_threshold_pct(&self) -> Option<f64> {
        match self {
            IncidentDetail::PacketLoss { threshold_pct, .. } => Some(*threshold_pct),
            _ => None,
        }
    }
}

/// The rule that picked the blamed hop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CauseRule {
    NoHopAnswered,
    LastAnsweringHop,
    LossOnset,
    DestinationOnlyLoss,
}

/// A reason the blamed hop may be wrong or incomplete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Caveat {
    /// Silent or lossy hops ahead of the cause ignored as rate limiting.
    RateLimitedHopsSkipped(Vec<u8>),
    CauseDidNotReply,
    LossOnlyAtDestination,
    NoTraceData,
    SingleRunEvidence,
    EnrichmentUnavailable,
}

/// The evidence recorded with an incident when it fired.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CauseAnalysis {
    pub rule: Option<CauseRule>,
    pub ttl: u8,
    /// Operator of the blamed hop ("AS64500 Example"), when known.
    pub operator: Option<String>,
    pub address: Option<String>,
    pub failed_runs: u32,
    pub streak_started_unix_ms: Option<i64>,
    pub destination_loss_pct: Option<f64>,
    /// Share (`0..=1`) of the target's loss that persists from the cause on.
    pub persistence_ratio: Option<f64>,
    pub evidence: Vec<ReportEvidenceRow>,
    pub caveats: Vec<Caveat>,
}

/// The hop an incident names, for an incident recorded without evidence.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BlamedHop {
    pub ttl: u8,
    pub operator: Option<String>,
    pub address: Option<String>,
}

/// Which run the hop table was taken from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TraceSource {
    /// A traced check from the failing checks behind the incident.
    FailingRun { finished_unix_ms: i64 },
    /// The newest traced check at or before the incident.
    EarlierRun { finished_unix_ms: i64 },
    /// The hops recorded with the incident's evidence.
    Evidence,
    /// A route change, whose two routes replace the hop table.
    RouteChange,
    #[default]
    Missing,
}

impl TraceSource {
    pub fn note(self) -> Option<String> {
        match self {
            TraceSource::FailingRun { finished_unix_ms } => Some(format!(
                "Hops from the traced check at {}, one of the checks behind this incident.",
                format_unix_ms(finished_unix_ms)
            )),
            TraceSource::EarlierRun { finished_unix_ms } => Some(format!(
                "Hops from the traced check at {}, the newest one at or before the incident.",
                format_unix_ms(finished_unix_ms)
            )),
            TraceSource::Evidence => Some(
                "The traced checks from this time are no longer stored, so the table shows the hops recorded with the incident: the likely cause and its neighbours."
                    .to_string(),
            ),
            TraceSource::RouteChange => None,
            TraceSource::Missing => Some(
                "No traced check was recorded near this incident, so there is no hop table."
                    .to_string(),
            ),
        }
    }
}

/// Everything a report is built from, in neutral types.
#[derive(Debug, Clone, PartialEq)]
pub struct IncidentInput {
    pub target_id: String,
    pub target_name: String,
    pub detail: IncidentDetail,
    /// The engine's one-line summary, used verbatim.
    pub summary: String,
    pub occurred_unix_ms: i64,
    /// The hop table, with the blamed hop already marked.
    pub hops: Vec<ReportHop>,
    pub trace: TraceSource,
    pub analysis: Option<CauseAnalysis>,
    /// The hop the incident names, used when no evidence was recorded.
    pub blamed: Option<BlamedHop>,
    pub outage: Option<ReportOutage>,
    pub route_change: Option<RouteComparison>,
}

impl IncidentReport {
    /// Words `input` into a report in the default theme.
    pub fn from_input(input: IncidentInput) -> IncidentReport {
        let outage = match (&input.detail, input.outage) {
            (_, Some(outage)) => Some(outage),
            // A recovery is its own outage record.
            (IncidentDetail::Recovered { down_for_ms }, None) => Some(ReportOutage {
                started_unix_ms: i64::try_from(*down_for_ms)
                    .ok()
                    .map(|down| input.occurred_unix_ms.saturating_sub(down)),
                recovered_unix_ms: Some(input.occurred_unix_ms),
                duration_ms: Some(*down_for_ms),
            }),
            _ => None,
        };
        let cause = match (&input.analysis, &input.blamed) {
            (Some(analysis), _) => Some(ReportCause::explain(analysis)),
            (None, blamed) if input.detail.blames_a_hop() => {
                Some(ReportCause::unrecorded(blamed.as_ref()))
            }
            _ => None,
        };
        let facts = facts(&input, outage.as_ref());
        IncidentReport {
            target_id: input.target_id,
            target_name: input.target_name,
            kind: input.detail.label().to_string(),
            summary: input.summary,
            occurred_unix_ms: input.occurred_unix_ms,
            hops: input.hops,
            theme: ReportTheme::default(),
            severity: input.detail.severity(),
            facts,
            cause,
            outage,
            route_change: input.route_change,
            trace_note: input.trace.note(),
            loss_threshold_pct: input.detail.loss_threshold_pct(),
        }
    }
}

/// The details grid for one incident, in display order.
fn facts(input: &IncidentInput, outage: Option<&ReportOutage>) -> Vec<ReportFact> {
    let target = if input.target_name == input.target_id || input.target_name.is_empty() {
        input.target_id.clone()
    } else {
        format!("{} ({})", input.target_name, input.target_id)
    };
    let mut facts = vec![
        ReportFact::new("Target", target),
        ReportFact::new("Occurred", format_unix_ms(input.occurred_unix_ms)),
    ];
    match &input.detail {
        IncidentDetail::Outage {
            consecutive_failures,
        } => facts.push(ReportFact::new(
            "Failed checks in a row",
            consecutive_failures.to_string(),
        )),
        IncidentDetail::HopFailure {
            ttl,
            consecutive_failures,
        } => {
            facts.push(ReportFact::new("Failing hop", format!("Hop {ttl}")));
            facts.push(ReportFact::new(
                "Failed checks in a row",
                consecutive_failures.to_string(),
            ));
        }
        IncidentDetail::HighLatency {
            rtt_ms,
            threshold_ms,
        } => {
            facts.push(ReportFact::new("Round-trip time", millis(*rtt_ms)));
            facts.push(ReportFact::new("Threshold", millis(*threshold_ms)));
        }
        IncidentDetail::PacketLoss {
            loss_pct,
            threshold_pct,
            from_ttl,
        } => {
            facts.push(ReportFact::new("Packet loss", percent(*loss_pct)));
            facts.push(ReportFact::new("Threshold", percent(*threshold_pct)));
            if let Some(ttl) = from_ttl {
                facts.push(ReportFact::new("Loss begins at", format!("Hop {ttl}")));
            }
        }
        IncidentDetail::RouteChange => {
            if let Some(route) = &input.route_change {
                let summary = &route.summary;
                facts.push(ReportFact::new(
                    "Hops before",
                    summary.before_hops.to_string(),
                ));
                facts.push(ReportFact::new(
                    "Hops after",
                    summary.after_hops.to_string(),
                ));
                facts.push(ReportFact::new(
                    "First difference",
                    summary
                        .first_differing_ttl
                        .map_or_else(|| "None".to_string(), |ttl| format!("Hop {ttl}")),
                ));
                facts.push(ReportFact::new(
                    "Hops that differ",
                    summary.changed_count.to_string(),
                ));
            }
        }
        IncidentDetail::Recovered { .. } | IncidentDetail::HopsSilent => {}
    }
    if let Some(outage) = outage {
        if let Some(started) = outage.started_unix_ms {
            facts.push(ReportFact::new("Outage started", format_unix_ms(started)));
        }
        match outage.recovered_unix_ms {
            Some(recovered) => {
                facts.push(ReportFact::new("Recovered", format_unix_ms(recovered)));
                if let Some(duration) = outage.duration_ms {
                    facts.push(ReportFact::new("Down for", duration_text(duration)));
                }
            }
            None => facts.push(ReportFact::new("Recovered", "Not recovered")),
        }
    }
    facts
}

/// "Recovered after 4 min", "Recovered" or "Not recovered".
pub fn outage_status(outage: &ReportOutage) -> String {
    match (outage.recovered_unix_ms, outage.duration_ms) {
        (Some(_), Some(duration)) => format!("Recovered after {}", duration_text(duration)),
        (Some(_), None) => "Recovered".to_string(),
        (None, _) => "Not recovered".to_string(),
    }
}

impl ReportCause {
    /// Explains a recorded analysis.
    pub fn explain(analysis: &CauseAnalysis) -> ReportCause {
        let operator = analysis
            .operator
            .clone()
            .or_else(|| analysis.address.clone())
            .unwrap_or_else(|| "no reply".to_string());
        ReportCause {
            ttl: Some(analysis.ttl),
            operator,
            address: analysis.address.clone(),
            basis: analysis.rule.map_or_else(
                || NO_EVIDENCE.to_string(),
                |rule| basis_text(rule).to_string(),
            ),
            reasons: reasons(analysis),
            caveats: analysis.caveats.iter().map(caveat_text).collect(),
            evidence: analysis.evidence.clone(),
            recorded: true,
        }
    }

    /// The hop an incident names, without inventing why.
    pub fn unrecorded(blamed: Option<&BlamedHop>) -> ReportCause {
        let operator = blamed
            .and_then(|hop| hop.operator.clone().or_else(|| hop.address.clone()))
            .unwrap_or_else(|| "no reply".to_string());
        ReportCause {
            ttl: blamed.map(|hop| hop.ttl),
            operator,
            address: blamed.and_then(|hop| hop.address.clone()),
            basis: NO_EVIDENCE.to_string(),
            reasons: Vec::new(),
            caveats: Vec::new(),
            evidence: Vec::new(),
            recorded: false,
        }
    }
}

/// Why the rule blames the hop it names.
pub fn basis_text(rule: CauseRule) -> &'static str {
    match rule {
        CauseRule::NoHopAnswered => {
            "No hop answered in the failing checks, so the route is blamed from its first hop."
        }
        CauseRule::LastAnsweringHop => {
            "The blamed hop is the first one after the last hop that still answered."
        }
        CauseRule::LossOnset => {
            "Packet loss starts at the blamed hop and continues all the way to the target."
        }
        CauseRule::DestinationOnlyLoss => {
            "Only the target itself lost packets, so the problem is most likely at the target."
        }
    }
}

pub fn caveat_text(caveat: &Caveat) -> String {
    match caveat {
        Caveat::RateLimitedHopsSkipped(ttls) => {
            let hops: Vec<String> = ttls.iter().map(u8::to_string).collect();
            let noun = if ttls.len() == 1 { "hop" } else { "hops" };
            format!(
                "Loss at {noun} {} was ignored because routers often rate limit the replies these checks rely on.",
                hops.join(", ")
            )
        }
        Caveat::CauseDidNotReply => {
            "The blamed hop never replied, so its own numbers are unknown.".to_string()
        }
        Caveat::LossOnlyAtDestination => {
            "Loss was seen only at the target; hops on the route were clean.".to_string()
        }
        Caveat::NoTraceData => "No route data was available when this incident fired.".to_string(),
        Caveat::SingleRunEvidence => "Only one failed check backs this verdict.".to_string(),
        Caveat::EnrichmentUnavailable => {
            "Host name and network details could not be looked up for the hops.".to_string()
        }
    }
}

/// Short name of the part a hop plays in an incident.
pub fn role_label(role: EvidenceRole) -> &'static str {
    match role {
        EvidenceRole::Upstream => "Before the cause",
        EvidenceRole::Cause => "Likely cause",
        EvidenceRole::Downstream => "After the cause",
        EvidenceRole::Destination => "Target",
    }
}

/// The measured facts behind a verdict, from the recorded evidence only.
fn reasons(analysis: &CauseAnalysis) -> Vec<String> {
    let mut reasons = Vec::new();
    let evidence = &analysis.evidence;
    let ttl = analysis.ttl;
    let with_role = |role: EvidenceRole| evidence.iter().filter(move |row| row.role == Some(role));
    let cause = with_role(EvidenceRole::Cause).next();
    let destination = with_role(EvidenceRole::Destination).next();
    let upstream_worst = with_role(EvidenceRole::Upstream)
        .map(|row| row.loss_pct)
        .fold(None, |worst: Option<f64>, loss| {
            Some(worst.map_or(loss, |worst| worst.max(loss)))
        });

    if analysis.failed_runs >= 2 {
        reasons.push(format!(
            "{} failed checks in a row back this verdict.",
            analysis.failed_runs
        ));
    }
    match analysis.rule {
        Some(CauseRule::NoHopAnswered) => {
            if destination.is_some_and(|row| !row.answered) {
                reasons.push("The target did not answer either.".to_string());
            }
        }
        Some(CauseRule::LastAnsweringHop) => {
            let last_answering = with_role(EvidenceRole::Upstream)
                .filter(|row| row.answered)
                .max_by_key(|row| row.ttl);
            if let Some(row) = last_answering {
                reasons.push(format!(
                    "Hop {}{} still answered.",
                    row.ttl,
                    address_suffix(row.address.as_deref())
                ));
            }
            match cause {
                Some(row) if row.answered => reasons.push(format!(
                    "Hop {ttl} answered but lost {} of its probes.",
                    percent(row.loss_pct)
                )),
                Some(_) => reasons.push(format!("Hop {ttl} did not answer.")),
                None => {}
            }
            let downstream: Vec<&ReportEvidenceRow> = with_role(EvidenceRole::Downstream).collect();
            if !downstream.is_empty() && downstream.iter().all(|row| !row.answered) {
                reasons.push(format!("No hop after hop {ttl} answered."));
            }
            if destination.is_some_and(|row| !row.answered) {
                reasons.push("The target did not answer.".to_string());
            }
        }
        Some(CauseRule::LossOnset) => {
            if let Some(row) = cause {
                reasons.push(format!(
                    "Loss starts at hop {ttl}, which lost {} of its probes.",
                    percent(row.loss_pct)
                ));
            }
            match upstream_worst {
                Some(worst) if worst <= 0.0 => {
                    reasons.push("The hops before it lost nothing.".to_string())
                }
                Some(worst) => reasons.push(format!(
                    "The hops before it lost at most {}.",
                    percent(worst)
                )),
                None => {}
            }
            if let Some(loss) = analysis.destination_loss_pct {
                reasons.push(format!("The target lost {} of its probes.", percent(loss)));
            }
            if let Some(ratio) = analysis.persistence_ratio {
                reasons.push(format!(
                    "From hop {ttl} on, every hop keeps at least {} of the target's loss.",
                    percent(ratio * 100.0)
                ));
            }
        }
        Some(CauseRule::DestinationOnlyLoss) => {
            if let Some(loss) = analysis.destination_loss_pct {
                reasons.push(format!("The target lost {} of its probes.", percent(loss)));
            }
            match upstream_worst {
                Some(worst) if worst <= 0.0 => {
                    reasons.push("The hops on the route lost nothing.".to_string())
                }
                Some(worst) => reasons.push(format!(
                    "The hops on the route lost at most {}.",
                    percent(worst)
                )),
                None => {}
            }
        }
        None => {}
    }
    if let Some((now, healthy)) = cause.and_then(|row| Some((row.rtt_avg_ms?, row.rtt_healthy_ms?)))
    {
        if now >= healthy * 1.5 && now - healthy >= 5.0 {
            reasons.push(format!(
                "Round-trip time at hop {ttl} rose from {} when healthy to {}.",
                millis(healthy),
                millis(now)
            ));
        }
    }
    reasons
}

fn address_suffix(address: Option<&str>) -> String {
    address.map_or_else(String::new, |address| format!(" ({address})"))
}

/// "30%" or "12.5%": one decimal, dropped when it is zero.
pub fn percent(value: f64) -> String {
    let tenths = (value * 10.0).round();
    if tenths % 10.0 == 0.0 {
        format!("{:.0}%", tenths / 10.0)
    } else {
        format!("{:.1}%", tenths / 10.0)
    }
}

/// "12.3 ms".
pub fn millis(value: f64) -> String {
    format!("{value:.1} ms")
}

/// "45 s", "4 min 10 s", "2 h 5 min", "3 d 4 h".
pub fn duration_text(ms: u64) -> String {
    let seconds = ms / 1_000;
    let (minutes, hours, days) = (seconds / 60, seconds / 3_600, seconds / 86_400);
    if seconds < 60 {
        format!("{seconds} s")
    } else if minutes < 10 && !seconds.is_multiple_of(60) {
        format!("{minutes} min {} s", seconds % 60)
    } else if hours == 0 {
        format!("{minutes} min")
    } else if days == 0 {
        match minutes % 60 {
            0 => format!("{hours} h"),
            rest => format!("{hours} h {rest} min"),
        }
    } else {
        match hours % 24 {
            0 => format!("{days} d"),
            rest => format!("{days} d {rest} h"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TS: i64 = 1_700_000_000_000;

    fn input(detail: IncidentDetail) -> IncidentInput {
        IncidentInput {
            target_id: "t1".into(),
            target_name: "Example API".into(),
            detail,
            summary: "summary".into(),
            occurred_unix_ms: TS,
            hops: Vec::new(),
            trace: TraceSource::Missing,
            analysis: None,
            blamed: None,
            outage: None,
            route_change: None,
        }
    }

    fn fact<'a>(report: &'a IncidentReport, label: &str) -> Option<&'a str> {
        report
            .facts
            .iter()
            .find(|fact| fact.label == label)
            .map(|fact| fact.value.as_str())
    }

    fn row(ttl: u8, role: EvidenceRole, answered: bool, loss_pct: f64) -> ReportEvidenceRow {
        ReportEvidenceRow {
            ttl,
            address: answered.then(|| format!("192.0.2.{ttl}")),
            role: Some(role),
            answered,
            sent: 10,
            received: if answered { 10 } else { 0 },
            loss_pct,
            ..ReportEvidenceRow::default()
        }
    }

    #[test]
    fn an_outage_lists_its_failures_and_recovery() {
        let report = IncidentReport::from_input(IncidentInput {
            outage: Some(ReportOutage {
                started_unix_ms: Some(TS - 180_000),
                recovered_unix_ms: Some(TS + 60_000),
                duration_ms: Some(240_000),
            }),
            ..input(IncidentDetail::Outage {
                consecutive_failures: 3,
            })
        });
        assert_eq!(report.kind, "Target went down");
        assert_eq!(report.severity, ReportSeverity::Danger);
        assert_eq!(fact(&report, "Target"), Some("Example API (t1)"));
        assert_eq!(fact(&report, "Failed checks in a row"), Some("3"));
        assert_eq!(fact(&report, "Down for"), Some("4 min"));
        assert_eq!(
            fact(&report, "Outage started"),
            Some("2023-11-14T22:10:20Z")
        );
        assert_eq!(
            report.status_line().as_deref(),
            Some("Recovered after 4 min")
        );
    }

    #[test]
    fn an_unresolved_outage_says_not_recovered() {
        let report = IncidentReport::from_input(IncidentInput {
            outage: Some(ReportOutage::default()),
            ..input(IncidentDetail::Outage {
                consecutive_failures: 3,
            })
        });
        assert_eq!(fact(&report, "Recovered"), Some("Not recovered"));
        assert_eq!(fact(&report, "Down for"), None);
        assert_eq!(report.status_line().as_deref(), Some("Not recovered"));
    }

    #[test]
    fn each_kind_carries_its_own_numbers() {
        let latency = IncidentReport::from_input(input(IncidentDetail::HighLatency {
            rtt_ms: 250.0,
            threshold_ms: 200.0,
        }));
        assert_eq!(fact(&latency, "Round-trip time"), Some("250.0 ms"));
        assert_eq!(fact(&latency, "Threshold"), Some("200.0 ms"));
        assert_eq!(latency.severity, ReportSeverity::Warning);
        assert!(latency.cause.is_none(), "latency blames no hop");
        assert!(latency.status_line().is_none());

        let loss = IncidentReport::from_input(input(IncidentDetail::PacketLoss {
            loss_pct: 32.5,
            threshold_pct: 20.0,
            from_ttl: Some(4),
        }));
        assert_eq!(fact(&loss, "Packet loss"), Some("32.5%"));
        assert_eq!(fact(&loss, "Threshold"), Some("20%"));
        assert_eq!(fact(&loss, "Loss begins at"), Some("Hop 4"));
        assert_eq!(loss.loss_threshold_pct, Some(20.0));

        let hop = IncidentReport::from_input(input(IncidentDetail::HopFailure {
            ttl: 5,
            consecutive_failures: 4,
        }));
        assert_eq!(fact(&hop, "Failing hop"), Some("Hop 5"));

        let recovered = IncidentReport::from_input(input(IncidentDetail::Recovered {
            down_for_ms: 3_725_000,
        }));
        assert_eq!(recovered.severity, ReportSeverity::Success);
        assert_eq!(fact(&recovered, "Down for"), Some("1 h 2 min"));
        assert_eq!(
            recovered.status_line().as_deref(),
            Some("Recovered after 1 h 2 min")
        );

        let silent = IncidentReport::from_input(input(IncidentDetail::HopsSilent));
        assert_eq!(silent.facts.len(), 2, "target and occurrence only");
    }

    #[test]
    fn an_incident_without_evidence_says_so_and_invents_nothing() {
        let report = IncidentReport::from_input(IncidentInput {
            blamed: Some(BlamedHop {
                ttl: 2,
                operator: None,
                address: None,
            }),
            ..input(IncidentDetail::Outage {
                consecutive_failures: 3,
            })
        });
        let cause = report.cause.expect("an outage has a cause section");
        assert!(!cause.recorded);
        assert_eq!(cause.basis, NO_EVIDENCE);
        assert!(cause.reasons.is_empty() && cause.caveats.is_empty());
        assert!(cause.evidence.is_empty());
        assert_eq!(cause.headline().as_deref(), Some("Hop 2 - no reply"));
    }

    #[test]
    fn a_last_answering_hop_verdict_explains_itself_from_the_evidence() {
        let analysis = CauseAnalysis {
            rule: Some(CauseRule::LastAnsweringHop),
            ttl: 3,
            operator: Some("AS64500 Example Transit".into()),
            address: Some("192.0.2.3".into()),
            failed_runs: 3,
            evidence: vec![
                row(1, EvidenceRole::Upstream, true, 0.0),
                row(2, EvidenceRole::Upstream, true, 0.0),
                row(3, EvidenceRole::Cause, false, 100.0),
                row(4, EvidenceRole::Downstream, false, 100.0),
                row(9, EvidenceRole::Destination, false, 100.0),
            ],
            caveats: vec![Caveat::CauseDidNotReply],
            ..CauseAnalysis::default()
        };
        let cause = ReportCause::explain(&analysis);
        assert!(cause.recorded);
        assert_eq!(cause.basis, basis_text(CauseRule::LastAnsweringHop));
        assert_eq!(
            cause.reasons,
            [
                "3 failed checks in a row back this verdict.",
                "Hop 2 (192.0.2.2) still answered.",
                "Hop 3 did not answer.",
                "No hop after hop 3 answered.",
                "The target did not answer.",
            ]
        );
        assert_eq!(
            cause.caveats,
            ["The blamed hop never replied, so its own numbers are unknown."]
        );
        assert_eq!(
            cause.headline().as_deref(),
            Some("Hop 3 - AS64500 Example Transit (192.0.2.3)")
        );
    }

    #[test]
    fn a_loss_onset_verdict_names_the_loss_on_both_sides() {
        let mut cause_row = row(4, EvidenceRole::Cause, true, 40.0);
        cause_row.rtt_avg_ms = Some(80.0);
        cause_row.rtt_healthy_ms = Some(20.0);
        let analysis = CauseAnalysis {
            rule: Some(CauseRule::LossOnset),
            ttl: 4,
            failed_runs: 1,
            destination_loss_pct: Some(35.0),
            persistence_ratio: Some(0.8),
            evidence: vec![
                row(3, EvidenceRole::Upstream, true, 2.5),
                cause_row,
                row(8, EvidenceRole::Destination, true, 35.0),
            ],
            caveats: vec![
                Caveat::SingleRunEvidence,
                Caveat::RateLimitedHopsSkipped(vec![2]),
            ],
            ..CauseAnalysis::default()
        };
        let cause = ReportCause::explain(&analysis);
        assert_eq!(
            cause.reasons,
            [
                "Loss starts at hop 4, which lost 40% of its probes.",
                "The hops before it lost at most 2.5%.",
                "The target lost 35% of its probes.",
                "From hop 4 on, every hop keeps at least 80% of the target's loss.",
                "Round-trip time at hop 4 rose from 20.0 ms when healthy to 80.0 ms.",
            ]
        );
        assert_eq!(cause.caveats.len(), 2);
        assert!(cause.caveats[1].starts_with("Loss at hop 2 was ignored"));
        assert_eq!(cause.operator, "no reply", "no operator or address known");
    }

    #[test]
    fn every_caveat_and_rule_has_wording() {
        for caveat in [
            Caveat::RateLimitedHopsSkipped(vec![1, 2]),
            Caveat::CauseDidNotReply,
            Caveat::LossOnlyAtDestination,
            Caveat::NoTraceData,
            Caveat::SingleRunEvidence,
            Caveat::EnrichmentUnavailable,
        ] {
            let text = caveat_text(&caveat);
            assert!(text.ends_with('.') && text.is_ascii(), "{text}");
        }
        assert!(caveat_text(&Caveat::RateLimitedHopsSkipped(vec![1, 2])).contains("hops 1, 2"));
        for rule in [
            CauseRule::NoHopAnswered,
            CauseRule::LastAnsweringHop,
            CauseRule::LossOnset,
            CauseRule::DestinationOnlyLoss,
        ] {
            assert!(basis_text(rule).is_ascii());
        }
        let only_target = ReportCause::explain(&CauseAnalysis {
            rule: Some(CauseRule::DestinationOnlyLoss),
            destination_loss_pct: Some(12.0),
            evidence: vec![row(1, EvidenceRole::Upstream, true, 0.0)],
            ..CauseAnalysis::default()
        });
        assert_eq!(
            only_target.reasons,
            [
                "The target lost 12% of its probes.",
                "The hops on the route lost nothing."
            ]
        );
    }

    #[test]
    fn numbers_are_formatted_to_fixed_precision() {
        assert_eq!(percent(0.0), "0%");
        assert_eq!(percent(12.34), "12.3%");
        assert_eq!(percent(99.96), "100%");
        assert_eq!(millis(1.234_5), "1.2 ms");
        assert_eq!(duration_text(999), "0 s");
        assert_eq!(duration_text(45_000), "45 s");
        assert_eq!(duration_text(250_000), "4 min 10 s");
        assert_eq!(duration_text(600_000), "10 min");
        assert_eq!(duration_text(7_200_000), "2 h");
        assert_eq!(duration_text(90_000_000), "1 d 1 h");
    }

    #[test]
    fn trace_notes_name_the_run_or_say_why_there_is_none() {
        assert!(TraceSource::FailingRun {
            finished_unix_ms: TS
        }
        .note()
        .unwrap()
        .contains("2023-11-14T22:13:20Z"));
        assert!(TraceSource::Missing
            .note()
            .unwrap()
            .contains("no hop table"));
        assert_eq!(TraceSource::RouteChange.note(), None);
    }
}
