//! `reachability` pillar: scheduled ping series and path traces against
//! configured targets, per-hop statistics and drop-localisation events.
//!
//! Degraded mode (no agent) is ICMP-only on both OSes; check
//! [`ReachabilityCapabilities::probe_modes_available`] before offering TCP/UDP
//! protocols or ECMP strategies in the UI.

use std::net::IpAddr;

use serde::{Deserialize, Serialize};
use uplink_core::tier::PermissionTier;

use crate::pillar::{PillarCommand, PillarTopic, ReplyLimit};
use crate::query::{EventQuery, HistoryQuery, SeriesPoint, UnixMs};

pub const PILLAR: &str = "reachability";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Command {
    Read(ReadCommand),
    Configure(ConfigureCommand),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ReadCommand {
    /// Every target with its current state and last run.
    Targets,
    Target {
        target_id: String,
    },
    /// Past runs for one target, newest first.
    Runs {
        target_id: String,
        query: EventQuery,
    },
    /// Downsampled destination RTT (ms) history.
    LatencyHistory {
        target_id: String,
        query: HistoryQuery,
    },
    /// Per-hop loss/latency statistics aggregated over the analyzer's rolling
    /// window of recent traced runs, by TTL. Empty when the target has no
    /// traced runs yet.
    RollingHops {
        target_id: String,
    },
    Capabilities,
    /// Past [`ReachabilityEvent`]s, newest first, for one target or all.
    Events {
        target_id: Option<String>,
        query: EventQuery,
    },
    /// A rendered, shareable report for one incident.
    ///
    /// The incident is named by the same (target, kind, timestamp) triple the
    /// incident log already keys its rows by. The agent renders it from its
    /// own stored observations, never from anything the caller supplies, so a
    /// report cannot be made to say something the agent did not record.
    ///
    /// Read tier: the rendered document carries only what a `Read` caller may
    /// already see - no secret, no full URL and no response body ever reaches
    /// it (privilege review finding F1).
    IncidentReport {
        target_id: String,
        kind: ReachabilityEventKind,
        ts_unix_ms: UnixMs,
        format: ReportFormat,
        /// Colours to render with; `None` (or an older app) gets the default
        /// theme. A malformed theme is refused, not ignored. Boxed to keep
        /// the other commands small; the wire form is the same.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        theme: Option<Box<ReportTheme>>,
    },
    /// Why one incident blames its hop, as recorded when it fired.
    ///
    /// Read tier: the analysis holds the addresses and ASNs that `Events` and
    /// `RollingHops` already show a `Read` caller, and nothing from a service
    /// check, so it exposes nothing new.
    IncidentAnalysis {
        target_id: String,
        kind: ReachabilityEventKind,
        ts_unix_ms: UnixMs,
    },
    /// Past incidents that blamed one hop, newest first. The hop is named by
    /// `address`, or by `target_id` plus `ttl` for a hop that never answered;
    /// a request naming neither is refused rather than scanned unbounded.
    HopBlameHistory {
        target_id: Option<String>,
        address: Option<IpAddr>,
        ttl: Option<u8>,
        query: EventQuery,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ConfigureCommand {
    /// Create or replace a target (matched by [`Target::id`]).
    UpsertTarget(Target),
    RemoveTarget {
        target_id: String,
    },
    /// Run a ping series + trace immediately, outside the schedule.
    RunNow {
        target_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Response {
    Targets(Vec<TargetStatus>),
    Target(Box<TargetStatus>),
    Runs(Vec<ProbeRun>),
    LatencyHistory(Vec<SeriesPoint>),
    /// Rolling per-hop statistics, ordered by TTL.
    RollingHops(Vec<HopStat>),
    Capabilities(ReachabilityCapabilities),
    Ack,
    Events(Vec<ReachabilityEventRecord>),
    /// A rendered incident report.
    IncidentReport(IncidentReportDoc),
    /// The recorded analysis of one incident; `None` when it was recorded
    /// before analysis existed or is not a kind that blames a hop.
    IncidentAnalysis(Option<IncidentAnalysis>),
    HopBlameHistory(Vec<HopBlameRecord>),
}

/// A persisted [`ReachabilityEvent`] with its incident summary text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReachabilityEventRecord {
    pub event: ReachabilityEvent,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Topic {
    /// Completed runs, for one target or all.
    Runs { target_id: Option<String> },
    /// Alert-worthy [`ReachabilityEvent`]s.
    Events,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Event {
    Run(Box<ProbeRun>),
    /// Raw event without its summary text. Superseded by [`Event::Incident`],
    /// which the engine emits instead; kept so payloads encoded before that
    /// change still decode.
    Reachability(ReachabilityEvent),
    /// An alert-worthy event *with* its server-built incident summary, so a
    /// live subscriber can append it to the incident log directly instead of
    /// refetching history to obtain the summary text.
    Incident(Box<ReachabilityEventRecord>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProbeProtocol {
    Icmp,
    Tcp { port: u16 },
    Udp { port: u16 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AddressFamily {
    Any,
    PreferV4,
    PreferV6,
    V4Only,
    V6Only,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TraceStrategy {
    Classic,
    /// ECMP-stable flow id (privileged only).
    Paris,
    /// ECMP-stable flow id (privileged only).
    Dublin,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProbeThresholds {
    /// Consecutive failed runs before `EndpointDown` / `HopFailure`.
    pub consecutive_failures: u32,
    pub latency_ms: Option<f64>,
    pub loss_pct: Option<f64>,
}

impl Default for ProbeThresholds {
    fn default() -> Self {
        Self {
            consecutive_failures: 3,
            latency_ms: None,
            loss_pct: None,
        }
    }
}

/// HTTP method a service check may issue. Read-only verbs only: checks
/// observe, they never act.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HttpMethod {
    Get,
    Head,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DnsRecordType {
    A,
    Aaaa,
    Cname,
    Mx,
    Ns,
    Txt,
}

/// What a service check contacts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CheckKind {
    /// Request `url` and expose `[STATUS]`, `[RESPONSE_TIME]`, `[BODY]`,
    /// `[IP]`. The URL is validated against the egress guard before use.
    Http { url: String, method: HttpMethod },
    /// TLS handshake against `Target::host`, exposing
    /// `[CERTIFICATE_EXPIRATION]`.
    Tls { port: u16 },
    /// Resolve `Target::host`, exposing `[DNS_RCODE]` and `[BODY]` (the
    /// record values).
    Dns { record: DnsRecordType },
    /// Connect and expose `[CONNECTED]` plus `[RESPONSE_TIME]`.
    TcpPort { port: u16 },
}

/// A condition-based service check attached to a [`Target`].
///
/// The check reuses its target's `ping_interval_secs` cadence and
/// `timeout_ms`, so it shares the target's scheduler rather than adding a
/// second one, and its pass/fail transitions become the same
/// `EndpointDown`/`EndpointRecovered` events every existing alert rule
/// already matches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceCheck {
    pub kind: CheckKind,
    /// Condition DSL sources; the check passes when every one passes.
    pub conditions: Vec<String>,
    /// Opt in to loopback/private/link-local/CGNAT destinations for a
    /// deliberate LAN check. Off by default: outbound checks run from the
    /// privileged agent.
    #[serde(default)]
    pub allow_private_networks: bool,
    /// Opt in to plaintext `http://` for an HTTP check.
    #[serde(default)]
    pub allow_plaintext_http: bool,
    /// The write-only URL contract of an HTTP check, the same shape
    /// as `alerts::ChannelView::secret_set`.
    ///
    /// - **Read tier:** `true` on every HTTP check. `CheckKind::Http::url` then
    ///   holds only the redacted display form - scheme, host, port and path,
    ///   never userinfo or the query string, and empty when the stored URL
    ///   cannot be redacted - while the agent keeps the full URL to itself.
    /// - **`UpsertTarget`:** `true` keeps the URL already stored for this
    ///   target and ignores the `url` sent, so re-saving an edited target
    ///   without touching its URL preserves it exactly. Send `false` with a new
    ///   `url` to replace it. Refused when there is no stored HTTP URL to keep.
    ///
    /// Always `false` for a non-HTTP check.
    #[serde(default)]
    pub url_set: bool,
}

impl ServiceCheck {
    pub fn new(kind: CheckKind, conditions: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            kind,
            conditions: conditions.into_iter().map(Into::into).collect(),
            allow_private_networks: false,
            allow_plaintext_http: false,
            url_set: false,
        }
    }
}

/// A configured reachability target.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Target {
    pub id: String,
    pub name: String,
    /// Hostname or IP literal.
    pub host: String,
    pub protocol: ProbeProtocol,
    pub family: AddressFamily,
    pub strategy: TraceStrategy,
    pub ping_interval_secs: u32,
    pub trace_interval_secs: u32,
    pub ping_count: u32,
    pub timeout_ms: u32,
    pub max_hops: u8,
    pub thresholds: ProbeThresholds,
    pub enabled: bool,
    /// When set, runs this service check instead of the ping/trace series.
    /// Absent in targets written before service checks.
    #[serde(default)]
    pub check: Option<ServiceCheck>,
}

impl Target {
    /// Target with the default settings (ICMP, 60s ping, 5m trace, 10 probes).
    pub fn new(id: impl Into<String>, host: impl Into<String>) -> Self {
        let host = host.into();
        Self {
            id: id.into(),
            name: host.clone(),
            host,
            protocol: ProbeProtocol::Icmp,
            family: AddressFamily::Any,
            strategy: TraceStrategy::Classic,
            ping_interval_secs: 60,
            trace_interval_secs: 300,
            ping_count: 10,
            timeout_ms: 1_000,
            max_hops: 30,
            thresholds: ProbeThresholds::default(),
            enabled: true,
            check: None,
        }
    }

    /// Attaches a service check, which replaces the ping/trace series.
    pub fn with_check(mut self, check: ServiceCheck) -> Self {
        self.check = Some(check);
        self
    }
}

/// Which probe modes the active prober supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProbeModes {
    pub icmp: bool,
    pub tcp: bool,
    pub udp: bool,
    pub trace: bool,
    pub ecmp_strategies: bool,
}

impl ProbeModes {
    /// Degraded (unprivileged) mode on Windows and Linux: ICMP ping + trace.
    pub const ICMP_ONLY: Self = Self {
        icmp: true,
        tcp: false,
        udp: false,
        trace: true,
        ecmp_strategies: false,
    };

    /// Privileged trippy-core mode.
    pub const FULL: Self = Self {
        icmp: true,
        tcp: true,
        udp: true,
        trace: true,
        ecmp_strategies: true,
    };

    pub fn supports(&self, protocol: ProbeProtocol) -> bool {
        match protocol {
            ProbeProtocol::Icmp => self.icmp,
            ProbeProtocol::Tcp { .. } => self.tcp,
            ProbeProtocol::Udp { .. } => self.udp,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProbeMode {
    Privileged,
    Degraded,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReachabilityCapabilities {
    pub mode: ProbeMode,
    pub probe_modes_available: ProbeModes,
    pub degraded_reason: Option<String>,
}

/// ASN/GeoIP/rDNS context from the enrichment service.
///
/// Also the carrier for network-pillar endpoint enrichment (see
/// [`crate::network::RemoteEndpoint::with_enrichment`]), which is why it
/// holds coordinates the hop table itself does not render. Every field is
/// unset for private/bogon addresses: those are classified without any
/// lookup, so nothing is ever known about them.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct HopEnrichment {
    pub rdns: Option<String>,
    pub asn: Option<u32>,
    pub as_name: Option<String>,
    /// ISO 3166-1 alpha-2 country code.
    pub country: Option<String>,
    /// Approximate latitude; `None` when unknown, never `0.0`.
    #[serde(default)]
    pub lat: Option<f64>,
    /// Approximate longitude; `None` when unknown, never `0.0`.
    #[serde(default)]
    pub lon: Option<f64>,
    #[serde(default)]
    pub city: Option<String>,
}

/// The part of a hop's enrichment kept with a route change: what was known
/// when the route changed, without coordinates or city.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HopLabel {
    pub rdns: Option<String>,
    pub asn: Option<u32>,
    pub as_name: Option<String>,
    pub country: Option<String>,
}

impl From<&HopEnrichment> for HopLabel {
    fn from(e: &HopEnrichment) -> Self {
        Self {
            rdns: e.rdns.clone(),
            asn: e.asn,
            as_name: e.as_name.clone(),
            country: e.country.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HopStat {
    pub ttl: u8,
    /// `None` when no reply was received at this TTL.
    pub address: Option<IpAddr>,
    pub sent: u32,
    pub received: u32,
    pub loss_pct: f64,
    pub rtt_min_ms: Option<f64>,
    pub rtt_avg_ms: Option<f64>,
    pub rtt_max_ms: Option<f64>,
    pub jitter_ms: Option<f64>,
    /// RTT of the most recent probe that got a reply at this TTL - the
    /// mtr-style "Last" column, distinct from the rolling min/avg/max.
    /// `None` when no probe in this run/window was answered.
    #[serde(default)]
    pub last_rtt_ms: Option<f64>,
    pub enrichment: Option<HopEnrichment>,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct PingSummary {
    pub sent: u32,
    pub received: u32,
    pub loss_pct: f64,
    pub rtt_min_ms: Option<f64>,
    pub rtt_avg_ms: Option<f64>,
    pub rtt_max_ms: Option<f64>,
    pub jitter_ms: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProbeFailureKind {
    ResolveFailed,
    PermissionDenied,
    UnsupportedProtocol,
    Timeout,
    Io,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeFailure {
    pub kind: ProbeFailureKind,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProbeRun {
    pub target_id: String,
    pub started_unix_ms: UnixMs,
    pub finished_unix_ms: UnixMs,
    pub resolved_address: Option<IpAddr>,
    pub protocol: ProbeProtocol,
    pub mode: ProbeMode,
    pub ping: PingSummary,
    /// Empty when no trace ran this cycle.
    pub hops: Vec<HopStat>,
    pub destination_reached: bool,
    pub failure: Option<ProbeFailure>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TargetState {
    Unknown,
    Up,
    Degraded,
    Down,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TargetStatus {
    pub target: Target,
    pub state: TargetState,
    pub consecutive_failures: u32,
    pub last_run: Option<ProbeRun>,
}

/// A hop named in an event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HopRef {
    pub ttl: u8,
    pub address: Option<IpAddr>,
    pub enrichment: Option<HopEnrichment>,
}

/// The rule that picked the hop an incident blames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CauseBasis {
    /// No hop answered at all in the failing runs.
    NoHopAnswered,
    /// The hop after the last one that still answered.
    LastAnsweringHop,
    /// Packet loss that persists from this hop to the destination.
    LossOnset,
    /// Only the destination itself lost packets.
    DestinationOnlyLoss,
}

/// Where a hop sits relative to the blamed one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HopRole {
    Upstream,
    Cause,
    Downstream,
    Destination,
}

/// One hop's numbers at the moment an incident fired.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HopEvidence {
    pub ttl: u8,
    pub address: Option<IpAddr>,
    pub role: HopRole,
    pub answered: bool,
    pub sent: u32,
    pub received: u32,
    pub loss_pct: f64,
    pub rtt_avg_ms: Option<f64>,
    /// The hop's average over the last healthy window, for comparison.
    pub rtt_healthy_ms: Option<f64>,
}

/// A reason the blamed hop may be wrong or incomplete. Wording lives in the
/// app and reports, not on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AnalysisCaveat {
    /// Silent or lossy hops ahead of the cause that were ignored as ICMP
    /// rate limiting.
    RateLimitedHopsSkipped {
        ttls: Vec<u8>,
    },
    CauseDidNotReply,
    LossOnlyAtDestination,
    NoTraceData,
    SingleRunEvidence,
    EnrichmentUnavailable,
}

/// Why an incident blames its hop, snapshotted when the incident fired
/// because the runs behind it are pruned long before the incident is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IncidentAnalysis {
    pub basis: CauseBasis,
    pub cause: HopRef,
    /// Failed runs behind the verdict.
    pub failed_runs: u32,
    pub streak_started_unix_ms: Option<UnixMs>,
    pub destination_loss_pct: Option<f64>,
    /// Share of the destination's loss that persists from the cause onward.
    pub persistence_ratio: Option<f64>,
    /// The cause, up to two hops either side and the destination, by TTL.
    pub hops: Vec<HopEvidence>,
    pub caveats: Vec<AnalysisCaveat>,
}

/// One past incident that blamed a hop, as listed in that hop's blame history.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HopBlameRecord {
    pub target_id: String,
    /// The target's configured name, or its id once the target is removed.
    pub target_name: String,
    pub kind: ReachabilityEventKind,
    pub ts_unix_ms: UnixMs,
    pub ttl: u8,
    pub address: Option<IpAddr>,
    pub basis: CauseBasis,
    pub summary: String,
}

/// Raw alert-worthy events emitted by the path engine; alert rules live in
/// the alerts engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ReachabilityEvent {
    EndpointDown {
        target_id: String,
        consecutive_failures: u32,
        /// Where loss begins, when localisation succeeded.
        blamed_hop: Option<HopRef>,
        ts_unix_ms: UnixMs,
    },
    EndpointRecovered {
        target_id: String,
        down_for_ms: u64,
        ts_unix_ms: UnixMs,
    },
    HighLatency {
        target_id: String,
        rtt_ms: f64,
        threshold_ms: f64,
        ts_unix_ms: UnixMs,
    },
    PacketLoss {
        target_id: String,
        loss_pct: f64,
        threshold_pct: f64,
        from_hop: Option<HopRef>,
        ts_unix_ms: UnixMs,
    },
    PathChanged {
        target_id: String,
        baseline: Vec<Option<IpAddr>>,
        observed: Vec<Option<IpAddr>>,
        /// Parallel to `baseline`; empty on rows written before labels existed.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        baseline_labels: Vec<Option<HopLabel>>,
        /// Parallel to `observed`; empty on rows written before labels existed.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        observed_labels: Vec<Option<HopLabel>>,
        ts_unix_ms: UnixMs,
    },
    HopFailure {
        target_id: String,
        hop: HopRef,
        consecutive_failures: u32,
        ts_unix_ms: UnixMs,
    },
    /// All intermediate hops silent but the destination answers - usually a
    /// firewall dropping ICMP time-exceeded, not an outage.
    HopsSilentDestinationReachable {
        target_id: String,
        ts_unix_ms: UnixMs,
    },
}

impl ReachabilityEvent {
    pub fn kind(&self) -> ReachabilityEventKind {
        match self {
            ReachabilityEvent::EndpointDown { .. } => ReachabilityEventKind::EndpointDown,
            ReachabilityEvent::EndpointRecovered { .. } => ReachabilityEventKind::EndpointRecovered,
            ReachabilityEvent::HighLatency { .. } => ReachabilityEventKind::HighLatency,
            ReachabilityEvent::PacketLoss { .. } => ReachabilityEventKind::PacketLoss,
            ReachabilityEvent::PathChanged { .. } => ReachabilityEventKind::PathChanged,
            ReachabilityEvent::HopFailure { .. } => ReachabilityEventKind::HopFailure,
            ReachabilityEvent::HopsSilentDestinationReachable { .. } => {
                ReachabilityEventKind::HopsSilentDestinationReachable
            }
        }
    }

    pub fn target_id(&self) -> &str {
        match self {
            ReachabilityEvent::EndpointDown { target_id, .. }
            | ReachabilityEvent::EndpointRecovered { target_id, .. }
            | ReachabilityEvent::HighLatency { target_id, .. }
            | ReachabilityEvent::PacketLoss { target_id, .. }
            | ReachabilityEvent::PathChanged { target_id, .. }
            | ReachabilityEvent::HopFailure { target_id, .. }
            | ReachabilityEvent::HopsSilentDestinationReachable { target_id, .. } => target_id,
        }
    }

    pub fn ts_unix_ms(&self) -> UnixMs {
        match self {
            ReachabilityEvent::EndpointDown { ts_unix_ms, .. }
            | ReachabilityEvent::EndpointRecovered { ts_unix_ms, .. }
            | ReachabilityEvent::HighLatency { ts_unix_ms, .. }
            | ReachabilityEvent::PacketLoss { ts_unix_ms, .. }
            | ReachabilityEvent::PathChanged { ts_unix_ms, .. }
            | ReachabilityEvent::HopFailure { ts_unix_ms, .. }
            | ReachabilityEvent::HopsSilentDestinationReachable { ts_unix_ms, .. } => *ts_unix_ms,
        }
    }
}

/// Payload-free discriminant of [`ReachabilityEvent`], used by alert rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ReachabilityEventKind {
    EndpointDown,
    EndpointRecovered,
    HighLatency,
    PacketLoss,
    PathChanged,
    HopFailure,
    HopsSilentDestinationReachable,
}

/// Which rendering of an incident report a caller wants.
///
/// Both formats are rendered from the *same* report model rather than one
/// being converted from the other, so they cannot drift apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReportFormat {
    /// Self-contained HTML, including the static inline path snapshot.
    Html,
    /// Deterministic PDF: identical input renders byte-identical output.
    Pdf,
}

impl ReportFormat {
    pub const fn media_type(self) -> &'static str {
        match self {
            ReportFormat::Html => "text/html",
            ReportFormat::Pdf => "application/pdf",
        }
    }

    pub const fn extension(self) -> &'static str {
        match self {
            ReportFormat::Html => "html",
            ReportFormat::Pdf => "pdf",
        }
    }
}

/// The colours a caller wants a report rendered in, taken from its active
/// theme. Presentation only: the agent parses every colour as exactly
/// `#rrggbb` and refuses the request otherwise, re-emitting colours from the
/// parsed value so nothing here can reach the document as markup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportTheme {
    /// Display label only, at most 64 characters.
    pub name: String,
    pub mode: ReportThemeMode,
    pub colors: ReportPalette,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReportThemeMode {
    Dark,
    Light,
}

/// One opaque `#rrggbb` colour per role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportPalette {
    pub base: String,
    pub panel: String,
    pub border: String,
    pub text: String,
    pub text_muted: String,
    pub accent: String,
    pub accent2: String,
    pub success: String,
    pub warning: String,
    pub danger: String,
    pub info: String,
}

/// A rendered incident report document.
///
/// `file_name` is built by the agent (and sanitised there) rather than by the
/// caller, so a target id can never introduce a path separator into a
/// suggested download name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncidentReportDoc {
    pub format: ReportFormat,
    /// Suggested file name, e.g. `incident-t1-EndpointDown-1700000000000.pdf`.
    pub file_name: String,
    /// IANA media type matching [`Self::format`].
    pub media_type: String,
    /// The whole document. Binary on the wire (MessagePack `bin`), so a PDF
    /// survives the round trip without a text encoding mangling it.
    #[serde(with = "serde_bytes")]
    pub bytes: Vec<u8>,
}

impl PillarCommand for Command {
    const PILLAR: &'static str = PILLAR;
    type Response = Response;

    fn tier(&self) -> PermissionTier {
        match self {
            Command::Read(_) => PermissionTier::Read,
            Command::Configure(_) => PermissionTier::Configure,
        }
    }

    fn reply_limit(&self) -> ReplyLimit {
        match self {
            // Collects the measurements around an incident from every table.
            Command::Read(ReadCommand::IncidentReport { .. }) => ReplyLimit::Long,
            _ => ReplyLimit::of_tier(self.tier()),
        }
    }
}

impl PillarTopic for Topic {
    const PILLAR: &'static str = PILLAR;
    type Event = Event;
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;
    use crate::envelope::Request;
    use crate::query::test_support::assert_round_trip;
    use crate::query::TimeRange;

    fn hop(ttl: u8) -> HopRef {
        HopRef {
            ttl,
            address: Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, ttl))),
            enrichment: Some(HopEnrichment {
                asn: Some(7922),
                as_name: Some("Comcast".into()),
                ..HopEnrichment::default()
            }),
        }
    }

    fn run() -> ProbeRun {
        ProbeRun {
            target_id: "t1".into(),
            started_unix_ms: 0,
            finished_unix_ms: 10,
            resolved_address: Some(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))),
            protocol: ProbeProtocol::Tcp { port: 443 },
            mode: ProbeMode::Privileged,
            ping: PingSummary {
                sent: 10,
                received: 9,
                loss_pct: 10.0,
                rtt_min_ms: Some(1.0),
                rtt_avg_ms: Some(2.0),
                rtt_max_ms: Some(3.0),
                jitter_ms: Some(0.5),
            },
            hops: vec![HopStat {
                ttl: 1,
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
            }],
            destination_reached: true,
            failure: None,
        }
    }

    #[test]
    fn tier_is_derived_from_the_namespace() {
        let read = Request::from_command(&Command::Read(ReadCommand::Targets)).unwrap();
        assert_eq!(read.tier, PermissionTier::Read);
        assert_eq!(read.pillar, PILLAR);
        let configure = Request::from_command(&Command::Configure(ConfigureCommand::RunNow {
            target_id: "t1".into(),
        }))
        .unwrap();
        assert_eq!(configure.tier, PermissionTier::Configure);
    }

    #[test]
    fn messages_round_trip() {
        let range = TimeRange::new(0, 1);
        let capabilities = ReachabilityCapabilities {
            mode: ProbeMode::Degraded,
            probe_modes_available: ProbeModes::ICMP_ONLY,
            degraded_reason: Some("no CAP_NET_RAW".into()),
        };
        for command in [
            Command::Read(ReadCommand::Targets),
            Command::Read(ReadCommand::Target {
                target_id: "t1".into(),
            }),
            Command::Read(ReadCommand::Runs {
                target_id: "t1".into(),
                query: EventQuery::new(range, 10),
            }),
            Command::Read(ReadCommand::LatencyHistory {
                target_id: "t1".into(),
                query: HistoryQuery::new(range, 100),
            }),
            Command::Read(ReadCommand::RollingHops {
                target_id: "t1".into(),
            }),
            Command::Read(ReadCommand::Capabilities),
            Command::Read(ReadCommand::Events {
                target_id: None,
                query: EventQuery::new(range, 10),
            }),
            Command::Read(ReadCommand::IncidentReport {
                target_id: "t1".into(),
                kind: ReachabilityEventKind::EndpointDown,
                ts_unix_ms: 1_700_000_000_000,
                format: ReportFormat::Pdf,
                theme: None,
            }),
            Command::Read(ReadCommand::IncidentReport {
                target_id: "t1".into(),
                kind: ReachabilityEventKind::EndpointDown,
                ts_unix_ms: 1_700_000_000_000,
                format: ReportFormat::Html,
                theme: Some(Box::new(report_theme())),
            }),
            Command::Configure(ConfigureCommand::UpsertTarget(Target::new("t1", "1.1.1.1"))),
            Command::Configure(ConfigureCommand::UpsertTarget(
                Target::new("t2", "example.com").with_check(ServiceCheck::new(
                    CheckKind::Http {
                        url: "https://example.com/health".into(),
                        method: HttpMethod::Get,
                    },
                    ["[STATUS] == 200", "[RESPONSE_TIME] < 500"],
                )),
            )),
            Command::Configure(ConfigureCommand::RemoveTarget {
                target_id: "t1".into(),
            }),
        ] {
            assert_round_trip(&command);
        }
        let status = TargetStatus {
            target: Target::new("t1", "example.com"),
            state: TargetState::Down,
            consecutive_failures: 3,
            last_run: Some(run()),
        };
        for response in [
            Response::Targets(vec![status.clone()]),
            Response::Target(Box::new(status)),
            Response::Runs(vec![run()]),
            Response::LatencyHistory(vec![SeriesPoint {
                ts_unix_ms: 0,
                value: 12.0,
            }]),
            Response::RollingHops(run().hops),
            Response::Capabilities(capabilities),
            Response::Ack,
            Response::Events(vec![ReachabilityEventRecord {
                event: ReachabilityEvent::EndpointRecovered {
                    target_id: "t1".into(),
                    down_for_ms: 5,
                    ts_unix_ms: 7,
                },
                summary: "t1 recovered".into(),
            }]),
            Response::IncidentReport(IncidentReportDoc {
                format: ReportFormat::Pdf,
                file_name: "incident-t1-EndpointDown-7.pdf".into(),
                media_type: ReportFormat::Pdf.media_type().into(),
                // Deliberately not valid UTF-8: a PDF is binary, and the
                // round trip must not depend on it being decodable as text.
                bytes: vec![0x25, 0x50, 0x44, 0x46, 0x80, 0xFF, 0x00],
            }),
        ] {
            assert_round_trip(&response);
        }
        assert_round_trip(&Topic::Runs { target_id: None });
        assert_round_trip(&Topic::Events);
        assert_round_trip(&Event::Run(Box::new(run())));
        for event in [
            ReachabilityEvent::EndpointDown {
                target_id: "t1".into(),
                consecutive_failures: 3,
                blamed_hop: Some(hop(5)),
                ts_unix_ms: 1,
            },
            ReachabilityEvent::PathChanged {
                target_id: "t1".into(),
                baseline: vec![Some(IpAddr::V4(Ipv4Addr::LOCALHOST)), None],
                observed: vec![None],
                baseline_labels: vec![
                    Some(HopLabel {
                        rdns: Some("gw.example".into()),
                        asn: Some(64500),
                        as_name: Some("Example".into()),
                        country: Some("NL".into()),
                    }),
                    None,
                ],
                observed_labels: vec![None],
                ts_unix_ms: 2,
            },
            ReachabilityEvent::HopFailure {
                target_id: "t1".into(),
                hop: hop(4),
                consecutive_failures: 3,
                ts_unix_ms: 3,
            },
            ReachabilityEvent::HopsSilentDestinationReachable {
                target_id: "t1".into(),
                ts_unix_ms: 4,
            },
        ] {
            assert_eq!(event.target_id(), "t1");
            assert!((1..=4).contains(&event.ts_unix_ms()));
            assert_round_trip(&Event::Incident(Box::new(ReachabilityEventRecord {
                summary: incident_text(&event),
                event: event.clone(),
            })));
            assert_round_trip(&Event::Reachability(event));
        }
    }

    #[test]
    fn legacy_path_change_json_decodes_with_empty_labels() {
        let legacy = r#"{"PathChanged":{"target_id":"t1","baseline":["10.0.0.1",null],"observed":["10.0.0.2"],"ts_unix_ms":5}}"#;
        let event: ReachabilityEvent = serde_json::from_str(legacy).expect("legacy row decodes");
        let ReachabilityEvent::PathChanged {
            baseline,
            baseline_labels,
            observed_labels,
            ..
        } = &event
        else {
            panic!("not a path change");
        };
        assert_eq!(baseline.len(), 2);
        assert!(baseline_labels.is_empty() && observed_labels.is_empty());
        let json = serde_json::to_string(&event).unwrap();
        assert!(!json.contains("labels"), "empty labels are not written");
    }

    fn sample_analysis() -> IncidentAnalysis {
        IncidentAnalysis {
            basis: CauseBasis::LastAnsweringHop,
            cause: HopRef {
                ttl: 4,
                address: Some("10.0.0.4".parse().unwrap()),
                enrichment: None,
            },
            failed_runs: 3,
            streak_started_unix_ms: Some(1_000),
            destination_loss_pct: Some(100.0),
            persistence_ratio: None,
            hops: vec![HopEvidence {
                ttl: 3,
                address: Some("10.0.0.3".parse().unwrap()),
                role: HopRole::Upstream,
                answered: true,
                sent: 6,
                received: 6,
                loss_pct: 0.0,
                rtt_avg_ms: Some(4.5),
                rtt_healthy_ms: Some(4.0),
            }],
            caveats: vec![
                AnalysisCaveat::RateLimitedHopsSkipped { ttls: vec![2] },
                AnalysisCaveat::CauseDidNotReply,
            ],
        }
    }

    #[test]
    fn incident_analysis_round_trips_through_json_and_the_wire_codec() {
        let analysis = sample_analysis();
        let json = serde_json::to_string(&analysis).unwrap();
        assert_eq!(
            serde_json::from_str::<IncidentAnalysis>(&json).unwrap(),
            analysis
        );
        let bytes = rmp_serde::to_vec_named(&analysis).unwrap();
        assert_eq!(
            rmp_serde::from_slice::<IncidentAnalysis>(&bytes).unwrap(),
            analysis
        );
    }

    #[test]
    fn analysis_and_blame_history_messages_round_trip_appended_after_the_older_variants() {
        let range = TimeRange::new(0, 1);
        for command in [
            ReadCommand::IncidentAnalysis {
                target_id: "t1".into(),
                kind: ReachabilityEventKind::EndpointDown,
                ts_unix_ms: 5,
            },
            ReadCommand::HopBlameHistory {
                target_id: None,
                address: Some("10.0.0.4".parse().unwrap()),
                ttl: None,
                query: EventQuery::new(range, 10),
            },
        ] {
            assert_round_trip(&Command::Read(command));
        }
        let record = HopBlameRecord {
            target_id: "t1".into(),
            target_name: "Gateway".into(),
            kind: ReachabilityEventKind::HopFailure,
            ts_unix_ms: 5,
            ttl: 4,
            address: None,
            basis: CauseBasis::NoHopAnswered,
            summary: "t1 failed".into(),
        };
        for response in [
            Response::IncidentAnalysis(None),
            Response::IncidentAnalysis(Some(sample_analysis())),
            Response::HopBlameHistory(vec![record]),
        ] {
            assert_round_trip(&response);
        }
    }

    fn incident_text(event: &ReachabilityEvent) -> String {
        format!("{:?} on {}", event.kind(), event.target_id())
    }

    /// The streamed incident carries the same summary the persisted record
    /// does, which is what lets the incident log append a live event rather
    /// than refetching history for its text.
    #[test]
    fn streamed_incidents_carry_their_summary() {
        let event = ReachabilityEvent::EndpointDown {
            target_id: "t1".into(),
            consecutive_failures: 3,
            blamed_hop: Some(hop(4)),
            ts_unix_ms: 9,
        };
        let streamed = Event::Incident(Box::new(ReachabilityEventRecord {
            event: event.clone(),
            summary: "t1 unreachable; loss begins at hop 4".into(),
        }));
        assert_round_trip(&streamed);
        match streamed {
            Event::Incident(record) => {
                assert_eq!(record.summary, "t1 unreachable; loss begins at hop 4");
                assert_eq!(record.event, event);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    /// The pre-change [`HopStat`], which had no `last_rtt_ms` field.
    #[derive(Serialize)]
    struct LegacyHopStat {
        ttl: u8,
        address: Option<IpAddr>,
        sent: u32,
        received: u32,
        loss_pct: f64,
        rtt_min_ms: Option<f64>,
        rtt_avg_ms: Option<f64>,
        rtt_max_ms: Option<f64>,
        jitter_ms: Option<f64>,
        enrichment: Option<LegacyHopEnrichment>,
    }

    /// The pre-change [`HopEnrichment`], which had no coordinates or city.
    #[derive(Serialize)]
    struct LegacyHopEnrichment {
        rdns: Option<String>,
        asn: Option<u32>,
        as_name: Option<String>,
        country: Option<String>,
    }

    /// Hops persisted before the new fields must still load, so the new fields
    /// default to "unknown" rather than failing the whole run.
    #[test]
    fn hops_written_before_last_rtt_and_coordinates_still_deserialise() {
        let legacy = LegacyHopStat {
            ttl: 7,
            address: Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 7))),
            sent: 3,
            received: 2,
            loss_pct: 33.3,
            rtt_min_ms: Some(1.0),
            rtt_avg_ms: Some(2.0),
            rtt_max_ms: Some(3.0),
            jitter_ms: Some(0.5),
            enrichment: Some(LegacyHopEnrichment {
                rdns: Some("gw.example".into()),
                asn: Some(7922),
                as_name: Some("Comcast".into()),
                country: Some("US".into()),
            }),
        };
        let encoded = crate::codec::FrameCodec::encode(&legacy).expect("legacy hop encodes");
        let hop: HopStat = crate::codec::FrameCodec::decode(&encoded).expect("legacy hop decodes");

        assert_eq!(hop.last_rtt_ms, None);
        assert_eq!(hop.ttl, 7);
        assert_eq!(hop.rtt_avg_ms, Some(2.0));
        let enrichment = hop.enrichment.expect("legacy enrichment survives");
        assert_eq!(
            (enrichment.lat, enrichment.lon, enrichment.city),
            (None, None, None)
        );
        assert_eq!(enrichment.as_name.as_deref(), Some("Comcast"));
    }

    /// The pre-change [`Target`], which had no `check` field at all.
    #[derive(Serialize)]
    struct LegacyTarget {
        id: String,
        name: String,
        host: String,
        protocol: ProbeProtocol,
        family: AddressFamily,
        strategy: TraceStrategy,
        ping_interval_secs: u32,
        trace_interval_secs: u32,
        ping_count: u32,
        timeout_ms: u32,
        max_hops: u8,
        thresholds: ProbeThresholds,
        enabled: bool,
    }

    /// Targets persisted before service checks must still load, so `check` defaults
    /// rather than failing the whole settings blob.
    #[test]
    fn targets_written_before_service_checks_still_deserialise() {
        let legacy = LegacyTarget {
            id: "t1".into(),
            name: "t1".into(),
            host: "1.1.1.1".into(),
            protocol: ProbeProtocol::Icmp,
            family: AddressFamily::Any,
            strategy: TraceStrategy::Classic,
            ping_interval_secs: 60,
            trace_interval_secs: 300,
            ping_count: 10,
            timeout_ms: 1_000,
            max_hops: 30,
            thresholds: ProbeThresholds::default(),
            enabled: true,
        };
        let encoded = crate::codec::FrameCodec::encode(&legacy).expect("legacy target encodes");
        let target: Target =
            crate::codec::FrameCodec::decode(&encoded).expect("legacy target decodes");
        assert_eq!(target.check, None);
        assert_eq!(target.id, "t1");
        for kind in [
            CheckKind::Tls { port: 443 },
            CheckKind::Dns {
                record: DnsRecordType::A,
            },
            CheckKind::TcpPort { port: 5432 },
        ] {
            let check = ServiceCheck::new(kind, ["[CONNECTED] == true"]);
            assert!(!check.allow_private_networks, "LAN checks are opt-in");
            assert!(!check.allow_plaintext_http, "plaintext http is opt-in");
            assert_round_trip(&Target::new("t", "example.com").with_check(check));
        }
    }

    /// The pre-change [`ServiceCheck`], which had no `url_set` field.
    #[derive(Serialize)]
    struct LegacyServiceCheck {
        kind: CheckKind,
        conditions: Vec<String>,
        allow_private_networks: bool,
        allow_plaintext_http: bool,
    }

    /// Checks persisted or sent before the write-only URL contract must still decode, and must
    /// decode as "replace with this URL", never as "keep a stored one".
    #[test]
    fn service_checks_written_before_url_set_still_deserialise() {
        let url = "https://api.example.com/v1/health?token=abc";
        let legacy = LegacyServiceCheck {
            kind: CheckKind::Http {
                url: url.into(),
                method: HttpMethod::Get,
            },
            conditions: vec!["[STATUS] == 200".into()],
            allow_private_networks: false,
            allow_plaintext_http: false,
        };
        let encoded = crate::codec::FrameCodec::encode(&legacy).expect("legacy check encodes");
        let check: ServiceCheck =
            crate::codec::FrameCodec::decode(&encoded).expect("legacy check decodes");
        assert!(!check.url_set, "a legacy check carries its own URL");
        assert_eq!(
            check.kind,
            CheckKind::Http {
                url: url.into(),
                method: HttpMethod::Get,
            }
        );

        let mut current = ServiceCheck::new(check.kind, ["[STATUS] == 200"]);
        current.url_set = true;
        assert_round_trip(&Target::new("t", "api.example.com").with_check(current));
    }

    /// The pre-change [`ReadCommand`], which had no `IncidentReport`.
    #[derive(Serialize)]
    enum LegacyReadCommand {
        Targets,
        Events {
            target_id: Option<String>,
            query: EventQuery,
        },
    }

    /// The pre-change [`Response`], which had no `IncidentReport`.
    #[derive(Serialize)]
    enum LegacyResponse {
        Targets(Vec<TargetStatus>),
        Ack,
        Events(Vec<ReachabilityEventRecord>),
    }

    /// The incident-report command and response are **appended**, which is
    /// what makes this an additive change: a variant added at the end never
    /// shifts the ones before it, so every frame a pre-change peer wrote still
    /// decodes, and a pre-change peer simply never asks for the new one.
    ///
    /// This is the same property `last_rtt_ms` and
    /// `Target::check` rely on, asserted here for the enum case rather than
    /// the `#[serde(default)]` field case.
    #[test]
    fn messages_written_before_incident_reports_still_deserialise() {
        let range = TimeRange::new(0, 1);
        let encoded =
            crate::codec::FrameCodec::encode(&LegacyReadCommand::Targets).expect("legacy encodes");
        assert_eq!(
            crate::codec::FrameCodec::decode::<ReadCommand>(&encoded).expect("legacy decodes"),
            ReadCommand::Targets
        );

        let encoded = crate::codec::FrameCodec::encode(&LegacyReadCommand::Events {
            target_id: Some("t1".into()),
            query: EventQuery::new(range, 10),
        })
        .expect("legacy encodes");
        assert_eq!(
            crate::codec::FrameCodec::decode::<ReadCommand>(&encoded).expect("legacy decodes"),
            ReadCommand::Events {
                target_id: Some("t1".into()),
                query: EventQuery::new(range, 10),
            }
        );

        for legacy in [
            LegacyResponse::Ack,
            LegacyResponse::Targets(vec![]),
            LegacyResponse::Events(vec![]),
        ] {
            let encoded = crate::codec::FrameCodec::encode(&legacy).expect("legacy encodes");
            crate::codec::FrameCodec::decode::<Response>(&encoded).expect("legacy decodes");
        }
    }

    /// A report's bytes are opaque binary, and the format decides both the
    /// media type and the file extension - so neither can be set to something
    /// that disagrees with the other.
    #[test]
    fn report_formats_describe_their_own_output() {
        assert_eq!(ReportFormat::Html.media_type(), "text/html");
        assert_eq!(ReportFormat::Pdf.media_type(), "application/pdf");
        assert_eq!(ReportFormat::Html.extension(), "html");
        assert_eq!(ReportFormat::Pdf.extension(), "pdf");
    }

    fn report_theme() -> ReportTheme {
        let color = |hex: &str| hex.to_string();
        ReportTheme {
            name: "Glass".into(),
            mode: ReportThemeMode::Dark,
            colors: ReportPalette {
                base: color("#030406"),
                panel: color("#0f141d"),
                border: color("#1b566a"),
                text: color("#f4f8ff"),
                text_muted: color("#7d899c"),
                accent: color("#3fd0ff"),
                accent2: color("#ff4fd8"),
                success: color("#4dff9a"),
                warning: color("#ffd24d"),
                danger: color("#ff5c8a"),
                info: color("#5ce1ff"),
            },
        }
    }

    /// The report request before it carried a theme, as an older app sends it.
    #[derive(Serialize)]
    enum LegacyReportCommand {
        IncidentReport {
            target_id: String,
            kind: ReachabilityEventKind,
            ts_unix_ms: UnixMs,
            format: ReportFormat,
        },
    }

    /// The theme is an appended `#[serde(default)]` field: an older app's
    /// request decodes with no theme, and a request without one encodes
    /// exactly as before, so an older agent reads it unchanged.
    #[test]
    fn a_report_request_without_a_theme_is_wire_compatible_both_ways() {
        let legacy = LegacyReportCommand::IncidentReport {
            target_id: "t1".into(),
            kind: ReachabilityEventKind::EndpointDown,
            ts_unix_ms: 1_700_000_000_000,
            format: ReportFormat::Pdf,
        };
        let current = ReadCommand::IncidentReport {
            target_id: "t1".into(),
            kind: ReachabilityEventKind::EndpointDown,
            ts_unix_ms: 1_700_000_000_000,
            format: ReportFormat::Pdf,
            theme: None,
        };
        let encoded = crate::codec::FrameCodec::encode(&legacy).expect("legacy encodes");
        assert_eq!(
            crate::codec::FrameCodec::decode::<ReadCommand>(&encoded).expect("legacy decodes"),
            current
        );
        assert_eq!(
            crate::codec::FrameCodec::encode(&current).expect("encodes"),
            encoded
        );
    }

    #[test]
    fn degraded_probe_modes_are_icmp_only() {
        let modes = ProbeModes::ICMP_ONLY;
        assert!(modes.supports(ProbeProtocol::Icmp));
        assert!(!modes.supports(ProbeProtocol::Tcp { port: 443 }));
        assert!(ProbeModes::FULL.supports(ProbeProtocol::Udp { port: 33434 }));
    }
}
