//! The report model both renderers consume.
//!
//! Every field is a neutral string or number already worded for a reader, so
//! the HTML and PDF renderers only lay text out and never decide what an
//! incident means. The wording itself lives in [`super::narrative`].

use crate::export::{Cell, ExportRow, ExportTable};

use super::diagram::{DiagramNode, PathDiagram};
use super::route::RouteComparison;
use super::theme::ReportTheme;
use super::HTML_DIAGRAM_WIDTH;

/// Loss at or above this share marks a hop as heavily lossy when the incident
/// carries no threshold of its own.
const HIGH_LOSS_PCT: f64 = 50.0;

/// One hop of the incident's path.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ReportHop {
    pub ttl: u8,
    /// `None` when the hop never replied.
    pub address: Option<String>,
    pub asn: Option<u32>,
    pub as_name: Option<String>,
    pub sent: u32,
    pub received: u32,
    pub loss_pct: Option<f64>,
    pub rtt_avg_ms: Option<f64>,
    /// The hop blamed for the incident, if localisation named one.
    pub blamed: bool,
}

impl ReportHop {
    /// "AS7922 Comcast", falling back to the address, then "no reply".
    pub fn operator(&self) -> String {
        let mut parts = Vec::new();
        if let Some(asn) = self.asn {
            parts.push(format!("AS{asn}"));
        }
        if let Some(name) = &self.as_name {
            parts.push(name.clone());
        }
        if parts.is_empty() {
            return self
                .address
                .clone()
                .unwrap_or_else(|| "no reply".to_string());
        }
        parts.join(" ")
    }
}

impl ExportRow for ReportHop {
    fn headers() -> Vec<String> {
        vec![
            "Hop".into(),
            "Address".into(),
            "Operator".into(),
            "Sent".into(),
            "Received".into(),
            "Loss %".into(),
            "Avg RTT (ms)".into(),
        ]
    }

    fn cells(&self) -> Vec<Cell> {
        vec![
            Cell::Int(i64::from(self.ttl)),
            self.address.clone().into(),
            Cell::Text(self.operator()),
            self.sent.into(),
            self.received.into(),
            self.loss_pct.into(),
            self.rtt_avg_ms.into(),
        ]
    }
}

/// How serious an incident is, which picks its accent colour. Every use also
/// carries text, so colour is never the only signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ReportSeverity {
    Danger,
    Warning,
    #[default]
    Info,
    Success,
}

impl ReportSeverity {
    /// The CSS class and custom property suffix for this severity.
    pub fn css(self) -> &'static str {
        match self {
            ReportSeverity::Danger => "danger",
            ReportSeverity::Warning => "warning",
            ReportSeverity::Info => "info",
            ReportSeverity::Success => "success",
        }
    }
}

/// One labelled value in the report's details grid.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReportFact {
    pub label: String,
    pub value: String,
}

impl ReportFact {
    pub fn new(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
        }
    }
}

/// The outage an incident belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReportOutage {
    /// The first failed check, when known.
    pub started_unix_ms: Option<i64>,
    /// When the target answered again; `None` while it has not.
    pub recovered_unix_ms: Option<i64>,
    /// How long the target was down, as the engine measured it.
    pub duration_ms: Option<u64>,
}

impl ReportOutage {
    pub fn is_recovered(&self) -> bool {
        self.recovered_unix_ms.is_some()
    }
}

/// Where a hop sits relative to the blamed one in the recorded evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EvidenceRole {
    Upstream,
    Cause,
    Downstream,
    Destination,
}

/// One hop's numbers at the moment the incident fired.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ReportEvidenceRow {
    pub ttl: u8,
    pub address: Option<String>,
    pub role: Option<EvidenceRole>,
    pub answered: bool,
    pub sent: u32,
    pub received: u32,
    pub loss_pct: f64,
    pub rtt_avg_ms: Option<f64>,
    /// The hop's average over its last healthy window, for comparison.
    pub rtt_healthy_ms: Option<f64>,
}

/// The likely cause section: which hop, why, and how sure.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ReportCause {
    /// The blamed hop; `None` when the incident names none.
    pub ttl: Option<u8>,
    /// Operator or address of the blamed hop, "no reply" when unknown.
    pub operator: String,
    pub address: Option<String>,
    /// The rule that picked the hop, as a sentence.
    pub basis: String,
    /// Measured facts that support the verdict.
    pub reasons: Vec<String>,
    /// Reasons the verdict may be wrong or incomplete.
    pub caveats: Vec<String>,
    pub evidence: Vec<ReportEvidenceRow>,
    /// `false` for an incident recorded without its evidence; the section
    /// then says so instead of explaining anything.
    pub recorded: bool,
}

impl ReportCause {
    /// "Hop 4 - AS64500 Example (192.0.2.1)", or `None` without a hop.
    pub fn headline(&self) -> Option<String> {
        let ttl = self.ttl?;
        let mut line = format!("Hop {ttl} - {}", self.operator);
        if let Some(address) = &self.address {
            if *address != self.operator {
                line.push_str(&format!(" ({address})"));
            }
        }
        Some(line)
    }
}

/// How heavily a hop lost packets, for tinting its loss cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LossLevel {
    Some,
    High,
}

impl LossLevel {
    pub fn css(self) -> &'static str {
        match self {
            LossLevel::Some => "loss-some",
            LossLevel::High => "loss-high",
        }
    }
}

/// One incident, ready to render.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct IncidentReport {
    pub target_id: String,
    pub target_name: String,
    /// Readable incident kind, e.g. "Target went down".
    pub kind: String,
    /// The one-line incident summary the reachability engine produced.
    pub summary: String,
    pub occurred_unix_ms: i64,
    pub hops: Vec<ReportHop>,
    /// Colours to render with; the app's default theme unless the caller
    /// supplied one.
    pub theme: ReportTheme,
    pub severity: ReportSeverity,
    /// The details grid, in display order.
    pub facts: Vec<ReportFact>,
    /// The likely cause section; `None` for a kind that blames no hop.
    pub cause: Option<ReportCause>,
    pub outage: Option<ReportOutage>,
    /// Both routes of a route change, which replace the single hop table.
    pub route_change: Option<RouteComparison>,
    /// Which run the hop table comes from, or why there is none.
    pub trace_note: Option<String>,
    /// The loss threshold the incident tripped, when it has one.
    pub loss_threshold_pct: Option<f64>,
}

impl IncidentReport {
    /// "Example API - Target went down".
    pub fn title(&self) -> String {
        format!("{} - {}", self.target_name, self.kind)
    }

    /// "Recovered after 4 min" or "Not recovered" for an outage.
    pub fn status_line(&self) -> Option<String> {
        self.outage.as_ref().map(super::narrative::outage_status)
    }

    /// The hop table, reusing the shared export utility so the same data can
    /// be written as CSV or JSON without a second implementation.
    pub fn hop_table(&self) -> ExportTable {
        ExportTable::from_rows(self.hops.iter().cloned()).unwrap_or_default()
    }

    /// The hops as path diagram nodes.
    pub fn diagram_nodes(&self) -> Vec<DiagramNode> {
        self.hops.iter().map(DiagramNode::from).collect()
    }

    /// A static path snapshot in the report theme: one node per hop, wrapped
    /// into rows, the blamed hop marked.
    pub fn path_svg(&self) -> String {
        PathDiagram::layout(&self.diagram_nodes(), HTML_DIAGRAM_WIDTH).to_svg(self.theme.colors())
    }

    /// How lossy `hop` was. A hop that never answered is reported as silent
    /// rather than lossy: routers often ignore trace probes entirely.
    pub fn loss_level(&self, hop: &ReportHop) -> Option<LossLevel> {
        let loss = hop.loss_pct?;
        if hop.received == 0 || loss <= 0.0 {
            return None;
        }
        let high = self.loss_threshold_pct.unwrap_or(HIGH_LOSS_PCT);
        Some(if loss >= high {
            LossLevel::High
        } else {
            LossLevel::Some
        })
    }
}
