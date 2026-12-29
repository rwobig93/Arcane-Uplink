//! `network` pillar: per-app traffic and endpoints on Windows (ETW privileged,
//! TCP/UDP table degraded) and Linux (eBPF privileged, sock_diag
//! degraded).
//!
//! Degraded paths cannot always count bytes: check
//! [`NetworkCapabilities::byte_counts_available`] (byte fields are then
//! `None`, never `0`). Shared by two OS items: append new fields with
//! `#[serde(default)]` only - never reorder or remove existing items.

use std::net::IpAddr;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use uplink_core::tier::PermissionTier;

use crate::pillar::{PillarCommand, PillarTopic};
use crate::query::{EventQuery, HistoryQuery, SeriesPoint, TimeRange, UnixMs};
use crate::reachability::HopEnrichment;

pub const PILLAR: &str = "network";

/// Smallest accepted live push interval; lower values are clamped.
pub const MIN_LIVE_INTERVAL_MS: u32 = 500;

/// Largest accepted [`NetworkSettings::live_interval_ms`].
pub const MAX_LIVE_INTERVAL_MS: u32 = 60_000;
/// Largest accepted [`NetworkSettings::rollup_interval_secs`].
pub const MAX_ROLLUP_INTERVAL_SECS: u32 = 3_600;
/// Most [`NetworkSettings::bandwidth_thresholds`]; each is checked on every
/// live flush.
pub const MAX_BANDWIDTH_THRESHOLDS: usize = 256;

/// Default for [`NetworkSettings::live_idle_prune_secs`].
pub const DEFAULT_LIVE_IDLE_PRUNE_SECS: u32 = 15;
/// Smallest accepted idle prune threshold; lower values are clamped.
pub const MIN_LIVE_IDLE_PRUNE_SECS: u32 = 5;
/// Largest accepted idle prune threshold; higher values are clamped.
pub const MAX_LIVE_IDLE_PRUNE_SECS: u32 = 300;

/// Upper bound on flows in one [`MapSnapshot`]; larger requests are clamped.
pub const MAP_SNAPSHOT_LIMIT: u32 = 2_000;
/// Narrowest and widest [`MapSnapshotQuery::window_ms`]; the rollup bucket
/// is one minute wide, so a narrower window could hold no bucket.
pub const MIN_MAP_WINDOW_MS: u32 = 60_000;
pub const MAX_MAP_WINDOW_MS: u32 = 3_600_000;
/// Width of one stored rollup bucket and the granularity of
/// [`MapActivity::bucket_ms`].
pub const ROLLUP_BUCKET_MS: i64 = 60_000;
/// Default and upper bound on [`MapActivityQuery::max_points`].
pub const DEFAULT_MAP_ACTIVITY_POINTS: u32 = 200;
pub const MAX_MAP_ACTIVITY_POINTS: u32 = 1_000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Command {
    Read(ReadCommand),
    Configure(ConfigureCommand),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ReadCommand {
    /// Latest [`LiveView`].
    Live,
    /// Rolled-up flows (1-minute buckets), optionally for one app.
    Flows {
        query: EventQuery,
        app_identity_id: Option<String>,
    },
    /// Downsampled send/receive rate history, total or for one app.
    TrafficHistory {
        app_identity_id: Option<String>,
        query: HistoryQuery,
    },
    Capabilities,
    Settings,
    /// Every app with recorded flows in the range (idle apps outside it are
    /// omitted), including the shared unknown-process identity.
    Apps {
        query: EventQuery,
    },
    /// The endpoints active in the window ending at `query.at_unix_ms`,
    /// aggregated per app and endpoint from stored rollups.
    MapSnapshot {
        query: MapSnapshotQuery,
    },
    /// Traffic and endpoint count per time bucket over a range, for the map
    /// history bar.
    MapActivity {
        query: MapActivityQuery,
    },
    /// The endpoints active over any stored range, aggregated per app and
    /// endpoint, optionally for one app.
    FlowTable {
        query: FlowTableQuery,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ConfigureCommand {
    SetSettings(NetworkSettings),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Response {
    Live(LiveView),
    Flows(Vec<FlowRollup>),
    TrafficHistory(TrafficHistory),
    Capabilities(NetworkCapabilities),
    Settings(NetworkSettings),
    Ack,
    Apps(Vec<AppRef>),
    MapSnapshot(MapSnapshot),
    MapActivity(MapActivity),
    FlowTable(FlowTable),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Topic {
    /// Periodic [`LiveView`] pushes.
    Live { interval_ms: u32 },
    /// [`ActivityEvent`]s (first connections, threshold crossings) and
    /// capability changes.
    Activity,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)]
pub enum Event {
    Live(Arc<LiveView>),
    Activity(ActivityEvent),
    CapabilitiesChanged(NetworkCapabilities),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Transport {
    Tcp,
    Udp,
}

impl Transport {
    pub const fn label(self) -> &'static str {
        match self {
            Transport::Tcp => "tcp",
            Transport::Udp => "udp",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Direction {
    Outbound,
    Inbound,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CollectionMode {
    /// ETW (Windows) / eBPF (Linux): all processes, byte counts.
    Full,
    /// Windows `GetExtendedTcpTable`/`GetExtendedUdpTable`: endpoints only.
    ConnectionsOnly,
    /// Linux `sock_diag`: current user's sockets, acked/received bytes.
    OwnUserSockets,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkCapabilities {
    pub mode: CollectionMode,
    pub byte_counts_available: bool,
    pub all_processes_visible: bool,
    pub dns_names_available: bool,
    /// Windows svchost service / Linux systemd unit attribution.
    pub service_attribution_available: bool,
    /// ETW `EventsLost` / eBPF map overflow count since start.
    pub events_lost: u64,
    pub degraded_reason: Option<String>,
    /// State of the GeoIP databases behind [`EndpointGeo`]/[`EndpointAsn`].
    /// Payloads from before this field existed load [`GeoIpStatus::Missing`].
    #[serde(default)]
    pub geoip: GeoIpStatus,
}

impl NetworkCapabilities {
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            mode: CollectionMode::Unavailable,
            byte_counts_available: false,
            all_processes_visible: false,
            dns_names_available: false,
            service_attribution_available: false,
            events_lost: 0,
            degraded_reason: Some(reason.into()),
            geoip: GeoIpStatus::default(),
        }
    }
}

/// Whether endpoint country, city and ASN data can be resolved.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum GeoIpStatus {
    /// Neither database file is installed.
    #[default]
    Missing,
    /// At least one database is installed. Ages are whole seconds since the
    /// file was last modified; `None` for an absent file or an unknown
    /// modification time.
    Present {
        city_age_secs: Option<u64>,
        asn_age_secs: Option<u64>,
        city_present: bool,
        asn_present: bool,
    },
    /// An installed database could not be opened.
    Unreadable,
    /// A database download is in progress.
    Updating,
    /// The last database download failed.
    UpdateFailed(String),
}

/// App attribution carried on every flow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppRef {
    pub app_identity_id: String,
    pub display_name: String,
    pub exe_path: Option<String>,
    pub pid: Option<u32>,
    /// All services hosted by the process (a shared svchost group lists
    /// several).
    pub services: Vec<String>,
    pub systemd_unit: Option<String>,
    /// Runs as a built-in system account: on Windows a system pseudo-process
    /// or SYSTEM, LocalService, NetworkService or a service SID; on Linux a
    /// uid below 1000 (root included) or a kernel thread. Live attribution
    /// only: rebuilt from storage it is `false`.
    #[serde(default)]
    pub system_process: bool,
}

impl AppRef {
    /// Whether the app is a service: it hosts Windows services, or runs in a
    /// systemd `.service` unit (a `.scope` unit is not a service).
    pub fn is_service(&self) -> bool {
        !self.services.is_empty()
            || self
                .systemd_unit
                .as_deref()
                .is_some_and(|unit| unit.ends_with(".service"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostSource {
    /// Observed DNS answer (ETW DNS-Client / resolved varlink / port 53).
    DnsObserved,
    /// Reverse DNS via enrichment.
    ReverseDns,
    /// No DNS record observed (e.g. DoH/DoT) - never fabricated.
    None,
}

/// Approximate geolocation of a remote endpoint, from the enrichment
/// service's GeoIP database.
///
/// Every field is independently optional: a database may know an endpoint's
/// country but neither its city nor its coordinates. An unknown position is
/// `None`, never `0.0` - `(0, 0)` is a real place in the Gulf of Guinea, so
/// zero-filling would draw a false arc on the map.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EndpointGeo {
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    /// ISO 3166-1 alpha-2, e.g. `"SE"`.
    pub country_code: Option<String>,
    pub city: Option<String>,
}

impl EndpointGeo {
    /// The map position, only when *both* coordinates are known.
    pub fn coordinates(&self) -> Option<(f64, f64)> {
        self.lat.zip(self.lon)
    }

    /// `None` when enrichment knew nothing about the address - the
    /// private/bogon case (never looked up), the no-database case and the
    /// no-agent case all land here - so an empty record is never stored as
    /// a "known" geolocation.
    pub fn from_enrichment(enrichment: &HopEnrichment) -> Option<Self> {
        let geo = Self {
            lat: enrichment.lat,
            lon: enrichment.lon,
            country_code: enrichment.country.clone(),
            city: enrichment.city.clone(),
        };
        (geo != Self::default()).then_some(geo)
    }
}

/// Autonomous system owning a remote endpoint's address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointAsn {
    pub number: u32,
    pub org: Option<String>,
}

impl EndpointAsn {
    /// `None` unless the AS number itself is known; an organisation name
    /// without a number is not enough to identify an AS.
    pub fn from_enrichment(enrichment: &HopEnrichment) -> Option<Self> {
        enrichment.asn.map(|number| Self {
            number,
            org: enrichment.as_name.clone(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteEndpoint {
    pub ip: IpAddr,
    pub port: u16,
    pub host: Option<String>,
    pub host_source: HostSource,
    /// GeoIP position/country/city. `None` for private/bogon addresses
    /// (never looked up), whenever no agent - and so no enrichment - is
    /// available, and in rows persisted before this field existed.
    #[serde(default)]
    pub geo: Option<EndpointGeo>,
    /// Owning autonomous system, on the same terms as [`Self::geo`].
    #[serde(default)]
    pub asn: Option<EndpointAsn>,
}

impl RemoteEndpoint {
    /// Unenriched endpoint: `geo`/`asn` stay `None` until an
    /// [`HopEnrichment`] is attached with [`Self::with_enrichment`].
    pub fn new(ip: IpAddr, port: u16, host: Option<String>, host_source: HostSource) -> Self {
        Self {
            ip,
            port,
            host,
            host_source,
            geo: None,
            asn: None,
        }
    }

    /// Attaches geolocation/ASN from the enrichment service. Absent
    /// enrichment, or enrichment that knows nothing (every private/bogon
    /// address), leaves both fields `None` rather than storing an empty
    /// record.
    pub fn with_enrichment(mut self, enrichment: Option<&HopEnrichment>) -> Self {
        if let Some(enrichment) = enrichment {
            self.geo = EndpointGeo::from_enrichment(enrichment);
            self.asn = EndpointAsn::from_enrichment(enrichment);
        }
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlowStat {
    pub app: AppRef,
    pub transport: Transport,
    pub direction: Direction,
    pub remote: RemoteEndpoint,
    /// `None` when [`NetworkCapabilities::byte_counts_available`] is false.
    pub bytes_sent: Option<u64>,
    pub bytes_recv: Option<u64>,
    pub tx_bps: Option<f64>,
    pub rx_bps: Option<f64>,
    pub connection_count: u64,
    pub first_seen_unix_ms: UnixMs,
    pub last_seen_unix_ms: UnixMs,
    /// Whole seconds since this still-listed flow last moved bytes (or
    /// connected). `None` when it was active in this window, and also when
    /// activity cannot be measured (byte counts unavailable) - never `0` as
    /// a stand-in for "unknown". Absent in views produced before this field
    /// existed.
    #[serde(default)]
    pub idle_secs: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppTraffic {
    pub app: AppRef,
    pub tx_bps: Option<f64>,
    pub rx_bps: Option<f64>,
    pub bytes_sent: Option<u64>,
    pub bytes_recv: Option<u64>,
    pub active_flows: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveView {
    pub ts_unix_ms: UnixMs,
    pub window_ms: u32,
    pub apps: Vec<AppTraffic>,
    pub flows: Vec<FlowStat>,
    pub capabilities: NetworkCapabilities,
}

/// One persisted 1-minute bucket row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlowRollup {
    pub bucket_start_unix_ms: UnixMs,
    pub app_identity_id: String,
    pub transport: Transport,
    pub remote: RemoteEndpoint,
    pub bytes_sent: Option<u64>,
    pub bytes_recv: Option<u64>,
    pub connection_count: u64,
}

/// Request for the endpoints active in `[at_unix_ms - window_ms, at_unix_ms)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MapSnapshotQuery {
    pub at_unix_ms: UnixMs,
    pub window_ms: u32,
    pub limit: u32,
}

impl MapSnapshotQuery {
    pub const fn new(at_unix_ms: UnixMs, window_ms: u32, limit: u32) -> Self {
        Self {
            at_unix_ms,
            window_ms,
            limit,
        }
    }

    /// `window_ms` clamped to [`MIN_MAP_WINDOW_MS`]..=[`MAX_MAP_WINDOW_MS`] and
    /// `limit` to `1..=`[`MAP_SNAPSHOT_LIMIT`].
    pub fn clamped(self) -> Self {
        Self {
            at_unix_ms: self.at_unix_ms,
            window_ms: self.window_ms.clamp(MIN_MAP_WINDOW_MS, MAX_MAP_WINDOW_MS),
            limit: self.limit.clamp(1, MAP_SNAPSHOT_LIMIT),
        }
    }
}

/// What the map showed over a past window. Flows are ordered by traffic and
/// carry stored (not re-resolved) geo and ASN; `direction` is
/// [`Direction::Unknown`] and `pid` is `None` because neither is stored, and
/// `tx_bps`/`rx_bps` are the window average.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MapSnapshot {
    pub at_unix_ms: UnixMs,
    pub window_ms: u32,
    pub flows: Vec<FlowStat>,
    /// Endpoints active in the window, before the limit cut.
    pub total_endpoints: u32,
    pub truncated: bool,
    /// Start of the oldest stored bucket; `None` when nothing is stored.
    pub oldest_unix_ms: Option<UnixMs>,
}

/// Request for the endpoints active in `range`, for one app when
/// `app_identity_id` is set. Unlike [`MapSnapshotQuery`] the range is bounded
/// only by what is stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowTableQuery {
    pub range: TimeRange,
    pub app_identity_id: Option<String>,
    pub limit: u32,
}

impl FlowTableQuery {
    pub fn new(range: TimeRange, app_identity_id: Option<String>, limit: u32) -> Self {
        Self {
            range,
            app_identity_id,
            limit,
        }
    }

    /// `limit` clamped to `1..=`[`MAP_SNAPSHOT_LIMIT`].
    pub fn clamped(self) -> Self {
        Self {
            limit: self.limit.clamp(1, MAP_SNAPSHOT_LIMIT),
            ..self
        }
    }
}

/// Endpoints over a [`FlowTableQuery`] range, ordered by traffic, with the
/// stored (not re-resolved) geo and ASN of [`MapSnapshot`]; `tx_bps`/`rx_bps`
/// average the whole range.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlowTable {
    pub range: TimeRange,
    pub flows: Vec<FlowStat>,
    /// Endpoints active in the range, before the limit cut.
    pub total_endpoints: u32,
    pub truncated: bool,
    /// Start of the oldest stored bucket; `None` when nothing is stored.
    pub oldest_unix_ms: Option<UnixMs>,
}

/// Request for the history bar series over `range`, at most `max_points` wide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MapActivityQuery {
    pub range: TimeRange,
    pub max_points: u32,
}

impl MapActivityQuery {
    pub const fn new(range: TimeRange, max_points: u32) -> Self {
        Self { range, max_points }
    }

    /// `max_points` with `0` mapped to [`DEFAULT_MAP_ACTIVITY_POINTS`] and the
    /// result clamped to `1..=`[`MAX_MAP_ACTIVITY_POINTS`].
    pub fn effective_max_points(&self) -> u32 {
        let requested = if self.max_points == 0 {
            DEFAULT_MAP_ACTIVITY_POINTS
        } else {
            self.max_points
        };
        requested.clamp(1, MAX_MAP_ACTIVITY_POINTS)
    }

    /// The smallest whole number of rollup buckets per point that keeps the
    /// range within [`Self::effective_max_points`] points.
    pub fn bucket_ms(&self) -> u32 {
        let span = self.range.duration_ms().max(1).unsigned_abs();
        let points = u64::from(self.effective_max_points());
        let per_point = span.div_ceil(points);
        let buckets = per_point.div_ceil(ROLLUP_BUCKET_MS.unsigned_abs()).max(1);
        u32::try_from(buckets.saturating_mul(ROLLUP_BUCKET_MS.unsigned_abs())).unwrap_or(u32::MAX)
    }
}

/// One bucket of the history bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityPoint {
    pub bucket_start_unix_ms: UnixMs,
    /// Sent plus received; `None` when no byte count is known for the bucket.
    pub bytes: Option<u64>,
    /// Distinct (app, endpoint, transport) flows seen in the bucket. Counts
    /// every stored flow, including ones with no map position.
    pub entries: u32,
}

/// The history bar series: contiguous buckets over the requested range, empty
/// ones included with zero entries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MapActivity {
    pub bucket_ms: u32,
    pub points: Vec<ActivityPoint>,
    /// Start of the oldest stored bucket; `None` when nothing is stored.
    pub oldest_unix_ms: Option<UnixMs>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrafficHistory {
    pub app_identity_id: Option<String>,
    pub tx_bps: Vec<SeriesPoint>,
    pub rx_bps: Vec<SeriesPoint>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ActivityEvent {
    /// First connection ever observed for this app identity.
    NewAppConnection {
        app: AppRef,
        remote: RemoteEndpoint,
        transport: Transport,
        ts_unix_ms: UnixMs,
    },
    /// Raw threshold-crossing signal for a configured
    /// [`BandwidthThreshold`]; alert rules live in the alerts engine.
    BandwidthThresholdCrossed {
        app: AppRef,
        direction: Direction,
        observed_bps: f64,
        threshold_bps: u64,
        above: bool,
        ts_unix_ms: UnixMs,
        /// Which consumer configured the crossed threshold.
        #[serde(default)]
        source: ThresholdSource,
    },
}

impl ActivityEvent {
    pub fn kind(&self) -> ActivityKind {
        match self {
            ActivityEvent::NewAppConnection { .. } => ActivityKind::NewAppConnection,
            ActivityEvent::BandwidthThresholdCrossed { .. } => {
                ActivityKind::BandwidthThresholdCrossed
            }
        }
    }
}

/// Payload-free discriminant of [`ActivityEvent`], used by alert rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ActivityKind {
    NewAppConnection,
    BandwidthThresholdCrossed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BandwidthThreshold {
    /// `None` applies to every app individually.
    pub app_identity_id: Option<String>,
    pub direction: Direction,
    pub bps: u64,
    #[serde(default)]
    pub source: ThresholdSource,
}

/// Who a [`BandwidthThreshold`] belongs to, carried onto its crossings so
/// consumers act only on their own.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ThresholdSource {
    /// A user bandwidth alert rule.
    #[default]
    Rule,
    /// The per-app throughput event watch.
    EventWatch,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetworkSettings {
    pub live_interval_ms: u32,
    pub rollup_interval_secs: u32,
    pub first_connection_events: bool,
    pub bandwidth_thresholds: Vec<BandwidthThreshold>,
    /// A live flow idle (no bytes moved) for longer than this is dropped from
    /// the live view; until then it stays listed with its idle time. Bounds
    /// [`MIN_LIVE_IDLE_PRUNE_SECS`]..=[`MAX_LIVE_IDLE_PRUNE_SECS`], clamped.
    /// Settings saved before this field existed load the default.
    pub live_idle_prune_secs: u32,
}

impl Default for NetworkSettings {
    fn default() -> Self {
        Self {
            live_interval_ms: 1_000,
            rollup_interval_secs: 60,
            first_connection_events: true,
            bandwidth_thresholds: Vec::new(),
            live_idle_prune_secs: DEFAULT_LIVE_IDLE_PRUNE_SECS,
        }
    }
}

impl NetworkSettings {
    /// These settings brought within the accepted bounds; thresholds past
    /// [`MAX_BANDWIDTH_THRESHOLDS`] are dropped.
    pub fn clamped(mut self) -> Self {
        self.live_interval_ms = self
            .live_interval_ms
            .clamp(MIN_LIVE_INTERVAL_MS, MAX_LIVE_INTERVAL_MS);
        self.rollup_interval_secs = self.rollup_interval_secs.clamp(1, MAX_ROLLUP_INTERVAL_SECS);
        self.live_idle_prune_secs = self.clamped_live_idle_prune_secs();
        self.bandwidth_thresholds.truncate(MAX_BANDWIDTH_THRESHOLDS);
        self
    }

    /// Rejects values above the upper bounds. Low values and
    /// `live_idle_prune_secs` are clamped by [`Self::clamped`] instead.
    pub fn validate(&self) -> Result<(), String> {
        if self.live_interval_ms > MAX_LIVE_INTERVAL_MS {
            return Err(format!(
                "live_interval_ms must be at most {MAX_LIVE_INTERVAL_MS}"
            ));
        }
        if self.rollup_interval_secs > MAX_ROLLUP_INTERVAL_SECS {
            return Err(format!(
                "rollup_interval_secs must be at most {MAX_ROLLUP_INTERVAL_SECS}"
            ));
        }
        if self.bandwidth_thresholds.len() > MAX_BANDWIDTH_THRESHOLDS {
            return Err(format!(
                "at most {MAX_BANDWIDTH_THRESHOLDS} bandwidth thresholds are allowed"
            ));
        }
        Ok(())
    }

    /// [`Self::live_idle_prune_secs`] clamped to its accepted bounds.
    pub fn clamped_live_idle_prune_secs(&self) -> u32 {
        self.live_idle_prune_secs
            .clamp(MIN_LIVE_IDLE_PRUNE_SECS, MAX_LIVE_IDLE_PRUNE_SECS)
    }

    /// The clamped idle prune threshold in milliseconds.
    pub fn live_idle_prune_ms(&self) -> i64 {
        i64::from(self.clamped_live_idle_prune_secs()) * 1_000
    }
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
}

impl PillarTopic for Topic {
    const PILLAR: &'static str = PILLAR;
    type Event = Event;
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use super::*;
    use crate::envelope::Request;
    use crate::query::test_support::assert_round_trip;

    fn app() -> AppRef {
        AppRef {
            app_identity_id: "app-1".into(),
            display_name: "svchost.exe".into(),
            exe_path: Some(r"C:\Windows\System32\svchost.exe".into()),
            pid: Some(2128),
            services: vec!["RpcSs".into(), "RpcEptMapper".into()],
            systemd_unit: None,
            system_process: true,
        }
    }

    fn remote() -> RemoteEndpoint {
        RemoteEndpoint::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 443, None, HostSource::None)
    }

    fn public_enrichment() -> HopEnrichment {
        HopEnrichment {
            rdns: Some("edge.example".into()),
            asn: Some(29518),
            as_name: Some("Bredband2".into()),
            country: Some("SE".into()),
            lat: Some(59.3247),
            lon: Some(18.056),
            city: Some("Stockholm".into()),
        }
    }

    fn degraded() -> NetworkCapabilities {
        NetworkCapabilities {
            mode: CollectionMode::ConnectionsOnly,
            byte_counts_available: false,
            all_processes_visible: true,
            dns_names_available: false,
            service_attribution_available: true,
            events_lost: 0,
            degraded_reason: Some("agent not running".into()),
            geoip: GeoIpStatus::Updating,
        }
    }

    /// The pre-change [`NetworkCapabilities`], with no `geoip`.
    #[derive(Serialize)]
    struct LegacyNetworkCapabilities {
        mode: CollectionMode,
        byte_counts_available: bool,
        all_processes_visible: bool,
        dns_names_available: bool,
        service_attribution_available: bool,
        events_lost: u64,
        degraded_reason: Option<String>,
    }

    #[test]
    fn capabilities_without_geoip_still_deserialise() {
        let legacy = LegacyNetworkCapabilities {
            mode: CollectionMode::Full,
            byte_counts_available: true,
            all_processes_visible: true,
            dns_names_available: true,
            service_attribution_available: true,
            events_lost: 3,
            degraded_reason: None,
        };
        let encoded = crate::codec::FrameCodec::encode(&legacy).expect("legacy caps encode");
        let caps: NetworkCapabilities =
            crate::codec::FrameCodec::decode(&encoded).expect("legacy caps decode");
        assert_eq!(caps.geoip, GeoIpStatus::default());
        assert_eq!(caps.events_lost, 3);
    }

    #[test]
    fn an_app_ref_without_system_process_decodes_as_not_system() {
        let mut legacy = serde_json::to_value(app()).expect("encode");
        legacy
            .as_object_mut()
            .expect("object")
            .remove("system_process");
        let encoded = crate::codec::FrameCodec::encode(&legacy).expect("legacy encode");
        let decoded: AppRef = crate::codec::FrameCodec::decode(&encoded).expect("legacy decode");
        assert!(!decoded.system_process);
        assert_eq!(
            decoded,
            AppRef {
                system_process: false,
                ..app()
            }
        );
        assert_round_trip(&app());
    }

    #[test]
    fn every_geoip_status_round_trips() {
        for geoip in [
            GeoIpStatus::Missing,
            GeoIpStatus::Present {
                city_age_secs: Some(86_400),
                asn_age_secs: None,
                city_present: true,
                asn_present: false,
            },
            GeoIpStatus::Unreadable,
            GeoIpStatus::Updating,
            GeoIpStatus::UpdateFailed("http 503".into()),
        ] {
            assert_round_trip(&NetworkCapabilities {
                geoip,
                ..degraded()
            });
        }
    }

    #[test]
    fn tier_is_derived_from_the_namespace() {
        let read = Request::from_command(&Command::Read(ReadCommand::Live)).unwrap();
        assert_eq!(read.tier, PermissionTier::Read);
        assert_eq!(read.pillar, PILLAR);
        let configure = Request::from_command(&Command::Configure(ConfigureCommand::SetSettings(
            NetworkSettings::default(),
        )))
        .unwrap();
        assert_eq!(configure.tier, PermissionTier::Configure);
    }

    #[test]
    fn messages_round_trip() {
        let range = TimeRange::new(0, 60_000);
        let live = LiveView {
            ts_unix_ms: 1,
            window_ms: 1_000,
            apps: vec![AppTraffic {
                app: app(),
                tx_bps: None,
                rx_bps: None,
                bytes_sent: None,
                bytes_recv: None,
                active_flows: 1,
            }],
            flows: vec![FlowStat {
                app: app(),
                transport: Transport::Udp,
                direction: Direction::Outbound,
                remote: remote(),
                bytes_sent: None,
                bytes_recv: None,
                tx_bps: None,
                rx_bps: None,
                connection_count: 1,
                first_seen_unix_ms: 0,
                last_seen_unix_ms: 1,
                idle_secs: Some(7),
            }],
            capabilities: degraded(),
        };
        let activity = ActivityEvent::BandwidthThresholdCrossed {
            app: app(),
            direction: Direction::Inbound,
            observed_bps: 1e6,
            threshold_bps: 500_000,
            above: true,
            ts_unix_ms: 2,
            source: ThresholdSource::EventWatch,
        };
        for command in [
            Command::Read(ReadCommand::Live),
            Command::Read(ReadCommand::Flows {
                query: EventQuery::new(range, 100),
                app_identity_id: Some("app-1".into()),
            }),
            Command::Read(ReadCommand::TrafficHistory {
                app_identity_id: None,
                query: HistoryQuery::new(range, 300),
            }),
            Command::Read(ReadCommand::Capabilities),
            Command::Read(ReadCommand::Settings),
            Command::Read(ReadCommand::Apps {
                query: EventQuery::new(range, 500),
            }),
            Command::Read(ReadCommand::MapSnapshot {
                query: MapSnapshotQuery::new(600_000, 300_000, 2_000),
            }),
            Command::Read(ReadCommand::MapActivity {
                query: MapActivityQuery::new(range, 200),
            }),
            Command::Read(ReadCommand::FlowTable {
                query: FlowTableQuery::new(range, Some("app-1".into()), 500),
            }),
            Command::Read(ReadCommand::FlowTable {
                query: FlowTableQuery::new(range, None, 2_000),
            }),
            Command::Configure(ConfigureCommand::SetSettings(NetworkSettings {
                bandwidth_thresholds: vec![BandwidthThreshold {
                    app_identity_id: None,
                    direction: Direction::Outbound,
                    bps: 1_000,
                    source: ThresholdSource::EventWatch,
                }],
                ..NetworkSettings::default()
            })),
        ] {
            assert_round_trip(&command);
        }
        for response in [
            Response::Live(live.clone()),
            Response::Flows(vec![FlowRollup {
                bucket_start_unix_ms: 0,
                app_identity_id: "app-1".into(),
                transport: Transport::Tcp,
                remote: remote(),
                bytes_sent: Some(10),
                bytes_recv: Some(20),
                connection_count: 2,
            }]),
            Response::TrafficHistory(TrafficHistory {
                app_identity_id: None,
                tx_bps: vec![SeriesPoint {
                    ts_unix_ms: 0,
                    value: 1.0,
                }],
                rx_bps: vec![],
            }),
            Response::Capabilities(NetworkCapabilities::unavailable("no BTF")),
            Response::Settings(NetworkSettings::default()),
            Response::Ack,
            Response::Apps(vec![app()]),
            Response::MapSnapshot(MapSnapshot {
                at_unix_ms: 600_000,
                window_ms: 300_000,
                flows: live.flows.clone(),
                total_endpoints: 5,
                truncated: true,
                oldest_unix_ms: Some(60_000),
            }),
            Response::MapActivity(MapActivity {
                bucket_ms: 60_000,
                points: vec![
                    ActivityPoint {
                        bucket_start_unix_ms: 0,
                        bytes: Some(10),
                        entries: 2,
                    },
                    ActivityPoint {
                        bucket_start_unix_ms: 60_000,
                        bytes: None,
                        entries: 0,
                    },
                ],
                oldest_unix_ms: None,
            }),
            Response::FlowTable(FlowTable {
                range,
                flows: live.flows.clone(),
                total_endpoints: 9,
                truncated: true,
                oldest_unix_ms: Some(60_000),
            }),
        ] {
            assert_round_trip(&response);
        }
        assert_round_trip(&Topic::Live { interval_ms: 1_000 });
        assert_round_trip(&Topic::Activity);
        assert_round_trip(&Event::Live(Arc::new(live)));
        assert_eq!(activity.kind(), ActivityKind::BandwidthThresholdCrossed);
        assert_round_trip(&Event::Activity(activity));
        assert_round_trip(&Event::CapabilitiesChanged(degraded()));
        assert_round_trip(&remote().with_enrichment(Some(&public_enrichment())));
    }

    #[test]
    fn map_snapshot_query_clamps_window_and_limit() {
        let clamp = |window_ms, limit| MapSnapshotQuery::new(7, window_ms, limit).clamped();
        let low = clamp(0, 0);
        assert_eq!((low.window_ms, low.limit), (MIN_MAP_WINDOW_MS, 1));
        let high = clamp(u32::MAX, u32::MAX);
        assert_eq!(
            (high.window_ms, high.limit),
            (MAX_MAP_WINDOW_MS, MAP_SNAPSHOT_LIMIT)
        );
        let within = clamp(300_000, 50);
        assert_eq!(
            (within.at_unix_ms, within.window_ms, within.limit),
            (7, 300_000, 50)
        );
    }

    #[test]
    fn flow_table_query_clamps_only_the_limit() {
        let range = TimeRange::new(0, 90 * 86_400_000);
        let clamp = |limit| FlowTableQuery::new(range, Some("a".into()), limit).clamped();
        assert_eq!(clamp(0).limit, 1);
        assert_eq!(clamp(u32::MAX).limit, MAP_SNAPSHOT_LIMIT);
        let within = clamp(50);
        assert_eq!(
            (
                within.range,
                within.app_identity_id.as_deref(),
                within.limit
            ),
            (range, Some("a"), 50)
        );
    }

    #[test]
    fn map_activity_query_clamps_points_and_picks_whole_minute_buckets() {
        let hours = |h: i64| TimeRange::new(0, h * 3_600_000);
        let query = MapActivityQuery::new;
        assert_eq!(
            query(hours(1), 0).effective_max_points(),
            DEFAULT_MAP_ACTIVITY_POINTS
        );
        assert_eq!(
            query(hours(1), u32::MAX).effective_max_points(),
            MAX_MAP_ACTIVITY_POINTS
        );
        assert_eq!(query(hours(1), 200).bucket_ms(), 60_000);
        assert_eq!(query(hours(24), 200).bucket_ms(), 480_000);
        assert_eq!(query(hours(24 * 7), 200).bucket_ms(), 3_060_000);
        assert_eq!(query(TimeRange::new(5, 5), 200).bucket_ms(), 60_000);
        for max in [1, 7, 200, 1_000] {
            for h in [1, 6, 24, 168] {
                let q = query(hours(h), max);
                let slots = q
                    .range
                    .duration_ms()
                    .unsigned_abs()
                    .div_ceil(u64::from(q.bucket_ms()));
                assert!(
                    slots <= u64::from(q.effective_max_points()),
                    "{h}h at {max}"
                );
                assert_eq!(q.bucket_ms() % 60_000, 0);
            }
        }
    }

    #[test]
    fn enrichment_fills_geo_and_asn_for_a_public_address() {
        let endpoint = RemoteEndpoint::new(
            IpAddr::V4(Ipv4Addr::new(89, 160, 20, 112)),
            443,
            None,
            HostSource::None,
        )
        .with_enrichment(Some(&public_enrichment()));

        let geo = endpoint.geo.expect("public address has geo");
        assert_eq!(geo.coordinates(), Some((59.3247, 18.056)));
        assert_eq!(geo.country_code.as_deref(), Some("SE"));
        assert_eq!(geo.city.as_deref(), Some("Stockholm"));
        assert_eq!(
            endpoint.asn,
            Some(EndpointAsn {
                number: 29518,
                org: Some("Bredband2".into())
            })
        );
    }

    /// The enrichment service classifies private/bogon addresses without
    /// looking them up, so their result is an empty [`HopEnrichment`]. That
    /// must stay `None` here rather than becoming an empty-but-present
    /// record (which the map would treat as a known endpoint).
    #[test]
    fn bogon_and_unenriched_endpoints_keep_geo_and_asn_none() {
        let bogon = RemoteEndpoint::new(
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
            443,
            None,
            HostSource::None,
        )
        .with_enrichment(Some(&HopEnrichment::default()));
        assert_eq!((bogon.geo, bogon.asn), (None, None));

        // No agent at all: nothing to attach.
        let fallback = remote().with_enrichment(None);
        assert_eq!((fallback.geo, fallback.asn), (None, None));
    }

    /// A partially-known record is kept, but an unknown coordinate pair
    /// never becomes `0.0`.
    #[test]
    fn country_without_coordinates_yields_geo_without_a_position() {
        let country_only = remote().with_enrichment(Some(&HopEnrichment {
            country: Some("US".into()),
            ..HopEnrichment::default()
        }));
        let geo = country_only.geo.expect("country alone is still geo data");
        assert_eq!(geo.country_code.as_deref(), Some("US"));
        assert_eq!(geo.coordinates(), None);
        assert_eq!((geo.lat, geo.lon), (None, None));
    }

    /// The pre-change [`RemoteEndpoint`], with no `geo`/`asn` fields at all.
    #[derive(Serialize)]
    struct LegacyRemoteEndpoint {
        ip: IpAddr,
        port: u16,
        host: Option<String>,
        host_source: HostSource,
    }

    /// Flow rollups persisted before `geo` existed must still load, so `geo`
    /// and `asn` default rather than failing the whole row.
    #[test]
    fn endpoints_written_before_geo_and_asn_still_deserialise() {
        let legacy = LegacyRemoteEndpoint {
            ip: IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
            port: 853,
            host: Some("one.one.one.one".into()),
            host_source: HostSource::DnsObserved,
        };
        let encoded = crate::codec::FrameCodec::encode(&legacy).expect("legacy endpoint encodes");
        let endpoint: RemoteEndpoint =
            crate::codec::FrameCodec::decode(&encoded).expect("legacy endpoint decodes");
        assert_eq!((endpoint.geo, endpoint.asn), (None, None));
        assert_eq!(endpoint.host.as_deref(), Some("one.one.one.one"));
        assert_eq!(endpoint.port, 853);
    }

    /// The pre-change [`NetworkSettings`], with no `live_idle_prune_secs`.
    #[derive(Serialize)]
    struct LegacyNetworkSettings {
        live_interval_ms: u32,
        rollup_interval_secs: u32,
        first_connection_events: bool,
        bandwidth_thresholds: Vec<BandwidthThreshold>,
    }

    /// Settings persisted before the idle prune setting load with the default idle prune
    /// threshold, and keep every value they did carry.
    #[test]
    fn settings_saved_before_idle_prune_still_deserialise() {
        let legacy = LegacyNetworkSettings {
            live_interval_ms: 2_000,
            rollup_interval_secs: 30,
            first_connection_events: false,
            bandwidth_thresholds: Vec::new(),
        };
        let encoded = crate::codec::FrameCodec::encode(&legacy).expect("legacy settings encode");
        let settings: NetworkSettings =
            crate::codec::FrameCodec::decode(&encoded).expect("legacy settings decode");
        assert_eq!(settings.live_idle_prune_secs, DEFAULT_LIVE_IDLE_PRUNE_SECS);
        assert_eq!(settings.live_interval_ms, 2_000);
        assert_eq!(settings.rollup_interval_secs, 30);
        assert!(!settings.first_connection_events);
        assert_round_trip(&NetworkSettings {
            live_idle_prune_secs: 42,
            ..NetworkSettings::default()
        });
    }

    #[test]
    fn idle_prune_threshold_is_clamped_to_its_bounds() {
        let with = |secs| NetworkSettings {
            live_idle_prune_secs: secs,
            ..NetworkSettings::default()
        };
        assert_eq!(
            with(0).clamped_live_idle_prune_secs(),
            MIN_LIVE_IDLE_PRUNE_SECS
        );
        assert_eq!(with(20).live_idle_prune_ms(), 20_000);
        assert_eq!(
            with(u32::MAX).clamped_live_idle_prune_secs(),
            MAX_LIVE_IDLE_PRUNE_SECS
        );
    }

    /// The pre-change [`FlowStat`], with no `idle_secs`.
    #[derive(Serialize)]
    struct LegacyFlowStat {
        app: AppRef,
        transport: Transport,
        direction: Direction,
        remote: RemoteEndpoint,
        bytes_sent: Option<u64>,
        bytes_recv: Option<u64>,
        tx_bps: Option<f64>,
        rx_bps: Option<f64>,
        connection_count: u64,
        first_seen_unix_ms: UnixMs,
        last_seen_unix_ms: UnixMs,
    }

    /// A live flow from an older agent decodes with `idle_secs` unknown
    /// (`None`), never a fabricated `0`.
    #[test]
    fn flow_stats_without_idle_secs_still_deserialise() {
        let legacy = LegacyFlowStat {
            app: app(),
            transport: Transport::Tcp,
            direction: Direction::Outbound,
            remote: remote(),
            bytes_sent: Some(1),
            bytes_recv: Some(2),
            tx_bps: Some(1.0),
            rx_bps: Some(2.0),
            connection_count: 1,
            first_seen_unix_ms: 3,
            last_seen_unix_ms: 4,
        };
        let encoded = crate::codec::FrameCodec::encode(&legacy).expect("legacy flow encodes");
        let flow: FlowStat =
            crate::codec::FrameCodec::decode(&encoded).expect("legacy flow decodes");
        assert_eq!(flow.idle_secs, None);
        assert_eq!(flow.last_seen_unix_ms, 4);
    }

    #[test]
    fn settings_over_the_bounds_are_refused_and_clamped_when_stored() {
        let threshold = BandwidthThreshold {
            app_identity_id: None,
            direction: Direction::Outbound,
            bps: 1,
            source: ThresholdSource::Rule,
        };
        let cases = [
            NetworkSettings {
                live_interval_ms: u32::MAX,
                ..NetworkSettings::default()
            },
            NetworkSettings {
                rollup_interval_secs: u32::MAX,
                ..NetworkSettings::default()
            },
            NetworkSettings {
                bandwidth_thresholds: vec![threshold; MAX_BANDWIDTH_THRESHOLDS + 1],
                ..NetworkSettings::default()
            },
        ];
        for settings in cases {
            assert!(settings.validate().is_err());
            assert!(settings.clamped().validate().is_ok());
        }
        assert!(NetworkSettings::default().validate().is_ok());
    }
}
