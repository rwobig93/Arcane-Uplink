//! The demo `reachability` pillar: four targets over one documentation-range
//! path, with a past outage, a latency episode and an outage in progress, each
//! with incident analysis and per-hop evidence.

use std::net::IpAddr;

use async_trait::async_trait;
use tokio::sync::mpsc;
use uplink_collectors::reachability::common::analysis::incident_summary_named;
use uplink_collectors::service::{BackendContext, PillarBackend};
use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::query::{EventQuery, SeriesPoint};
use uplink_proto::reachability::{
    AddressFamily, CauseBasis, CheckKind, Command, ConfigureCommand, Event, HopBlameRecord,
    HopEnrichment, HopEvidence, HopLabel, HopRef, HopRole, HopStat, HttpMethod, IncidentAnalysis,
    PingSummary, ProbeFailure, ProbeFailureKind, ProbeMode, ProbeModes, ProbeProtocol, ProbeRun,
    ProbeThresholds, ReachabilityCapabilities, ReachabilityEvent, ReachabilityEventRecord,
    ReadCommand, Response, ServiceCheck, Target, TargetState, TargetStatus, Topic, TraceStrategy,
};

use super::signal::Signal;
use super::stream::{idle, periodic};
use super::DemoClock;

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const MAX_RUNS: usize = 300;

#[derive(Clone, Copy)]
struct Hop {
    ip: &'static str,
    rdns: &'static str,
    asn: u32,
    org: &'static str,
    country: &'static str,
    city: &'static str,
    lat: f64,
    lon: f64,
    /// Round trip at the hop in milliseconds when healthy.
    rtt: f64,
}

impl Hop {
    fn address(&self) -> IpAddr {
        self.ip.parse().expect("documentation address")
    }

    fn enrichment(&self) -> HopEnrichment {
        HopEnrichment {
            rdns: Some(self.rdns.to_owned()),
            asn: Some(self.asn),
            as_name: Some(self.org.to_owned()),
            country: Some(self.country.to_owned()),
            lat: Some(self.lat),
            lon: Some(self.lon),
            city: Some(self.city.to_owned()),
        }
    }

    fn label(&self) -> HopLabel {
        HopLabel::from(&self.enrichment())
    }

    fn hop_ref(&self, ttl: u8) -> HopRef {
        HopRef {
            ttl,
            address: Some(self.address()),
            enrichment: Some(self.enrichment()),
        }
    }
}

/// The path every target shares up to the regional network.
const SHARED: [Hop; 3] = [
    Hop {
        ip: "192.0.2.1",
        rdns: "gateway.lan.example.test",
        asn: 64496,
        org: "Example Home Network",
        country: "SE",
        city: "Stockholm",
        lat: 59.3293,
        lon: 18.0686,
        rtt: 0.6,
    },
    Hop {
        ip: "192.0.2.17",
        rdns: "edge1.isp.example.test",
        asn: 64497,
        org: "Example Broadband",
        country: "SE",
        city: "Stockholm",
        lat: 59.3293,
        lon: 18.0686,
        rtt: 6.2,
    },
    Hop {
        ip: "198.51.100.1",
        rdns: "core1.regional.example.test",
        asn: 64498,
        org: "Example Regional Carrier",
        country: "SE",
        city: "Malmo",
        lat: 55.6050,
        lon: 13.0038,
        rtt: 11.4,
    },
];

const TRANSIT: [Hop; 2] = [
    Hop {
        ip: "198.51.100.129",
        rdns: "xe-0-1.transit.example.test",
        asn: 64499,
        org: "Example Transit",
        country: "DE",
        city: "Frankfurt",
        lat: 50.1109,
        lon: 8.6821,
        rtt: 21.0,
    },
    Hop {
        ip: "203.0.113.1",
        rdns: "peer.hosting.example.test",
        asn: 64500,
        org: "Example Hosting",
        country: "NL",
        city: "Amsterdam",
        lat: 52.3676,
        lon: 4.9041,
        rtt: 28.5,
    },
];

const ALTERNATE: Hop = Hop {
    ip: "198.51.100.200",
    rdns: "xe-2-0.alt.example.test",
    asn: 64501,
    org: "Example Backup Transit",
    country: "DK",
    city: "Copenhagen",
    lat: 55.6761,
    lon: 12.5683,
    rtt: 24.0,
};

struct DemoTarget {
    id: &'static str,
    name: &'static str,
    host: &'static str,
    resolved: &'static str,
    /// Hops of `SHARED` on the way, then of `TRANSIT`.
    shared: usize,
    transit: usize,
    base_rtt: f64,
    latency_threshold: Option<f64>,
    check: Option<&'static str>,
}

const TARGETS: [DemoTarget; 4] = [
    DemoTarget {
        id: "gateway",
        name: "Home gateway",
        host: "192.0.2.1",
        resolved: "192.0.2.1",
        shared: 1,
        transit: 0,
        base_rtt: 0.6,
        latency_threshold: Some(20.0),
        check: None,
    },
    DemoTarget {
        id: "dns",
        name: "Public DNS",
        host: "dns.example.test",
        resolved: "198.51.100.53",
        shared: 3,
        transit: 0,
        base_rtt: 12.0,
        latency_threshold: Some(60.0),
        check: None,
    },
    DemoTarget {
        id: "web",
        name: "Contoso web",
        host: "www.contoso.example.test",
        resolved: "203.0.113.80",
        shared: 3,
        transit: 2,
        base_rtt: 31.0,
        latency_threshold: Some(150.0),
        check: Some("https://www.contoso.example.test/health"),
    },
    DemoTarget {
        id: "branch",
        name: "Branch office VPN",
        host: "vpn.branch.example.test",
        resolved: "203.0.113.250",
        shared: 3,
        transit: 1,
        base_rtt: 38.0,
        latency_threshold: Some(120.0),
        check: None,
    },
];

fn target_index(id: &str) -> Option<usize> {
    TARGETS.iter().position(|target| target.id == id)
}

fn target_of(demo: &DemoTarget) -> Target {
    let mut target = Target::new(demo.id, demo.host);
    target.name = demo.name.to_owned();
    target.protocol = ProbeProtocol::Icmp;
    target.family = AddressFamily::Any;
    target.strategy = TraceStrategy::Paris;
    target.thresholds = ProbeThresholds {
        consecutive_failures: 3,
        latency_ms: demo.latency_threshold,
        loss_pct: Some(5.0),
    };
    if let Some(url) = demo.check {
        let mut check = ServiceCheck::new(
            CheckKind::Http {
                url: url.to_owned(),
                method: HttpMethod::Get,
            },
            ["[STATUS] == 200", "[RESPONSE_TIME] < 500"],
        );
        check.url_set = true;
        target.check = Some(check);
    }
    target
}

fn destination_hop(demo: &DemoTarget) -> Hop {
    Hop {
        ip: demo.resolved,
        rdns: demo.host,
        asn: 64502,
        org: "Example Destination",
        country: "NL",
        city: "Amsterdam",
        lat: 52.3676,
        lon: 4.9041,
        rtt: demo.base_rtt,
    }
}

/// The hops of a target's path, destination last.
fn path(demo: &DemoTarget) -> Vec<Hop> {
    let mut hops: Vec<Hop> = Vec::new();
    for hop in SHARED.iter().take(demo.shared) {
        hops.push(*hop);
    }
    for hop in TRANSIT.iter().take(demo.transit) {
        hops.push(*hop);
    }
    if demo.shared > 1 || demo.transit > 0 {
        hops.push(destination_hop(demo));
    }
    hops
}

/// Windows (start, end) in which a target fails or is slow. `end` of `None`
/// is an outage still in progress.
struct Episodes {
    outages: Vec<(i64, Option<i64>)>,
    slow: Vec<(i64, i64)>,
}

fn episodes(index: usize, now: i64) -> Episodes {
    match TARGETS[index].id {
        "branch" => Episodes {
            outages: vec![
                (now - 25 * MINUTE_MS, None),
                (
                    now - 48 * HOUR_MS,
                    Some(now - 48 * HOUR_MS + 14 * MINUTE_MS),
                ),
            ],
            slow: Vec::new(),
        },
        "web" => Episodes {
            slow: vec![(now - 3 * HOUR_MS - 10 * MINUTE_MS, now - 3 * HOUR_MS)],
            outages: Vec::new(),
        },
        _ => Episodes {
            outages: Vec::new(),
            slow: Vec::new(),
        },
    }
}

fn failing(index: usize, ts: i64, now: i64) -> bool {
    episodes(index, now)
        .outages
        .iter()
        .any(|(start, end)| ts >= *start && end.is_none_or(|end| ts < end))
}

fn ping_rtt(index: usize, ts: i64, now: i64) -> f64 {
    let demo = &TARGETS[index];
    let wobble = Signal::new(
        500 + index as u64,
        demo.base_rtt,
        demo.base_rtt * 0.12,
        600.0,
    )
    .at(ts);
    let slow = episodes(index, now)
        .slow
        .iter()
        .any(|(start, end)| ts >= *start && ts < *end);
    if slow {
        wobble + 150.0
    } else {
        wobble
    }
}

fn run_at(index: usize, ts: i64, now: i64) -> ProbeRun {
    let demo = &TARGETS[index];
    let hops = path(demo);
    let down = failing(index, ts, now);
    let rtt = ping_rtt(index, ts, now);
    let scale = rtt / demo.base_rtt;
    let stats: Vec<HopStat> = hops
        .iter()
        .enumerate()
        .map(|(position, hop)| {
            let ttl = position as u8 + 1;
            let is_destination = position + 1 == hops.len();
            let silent = down && (position >= SHARED.len() || is_destination && position > 0);
            let avg = hop.rtt * scale;
            HopStat {
                ttl,
                address: (!silent).then(|| hop.address()),
                sent: 10,
                received: if silent { 0 } else { 10 },
                loss_pct: if silent { 100.0 } else { 0.0 },
                rtt_min_ms: (!silent).then_some(avg * 0.9),
                rtt_avg_ms: (!silent).then_some(avg),
                rtt_max_ms: (!silent).then_some(avg * 1.4),
                jitter_ms: (!silent).then_some(avg * 0.05 + 0.1),
                last_rtt_ms: (!silent).then_some(avg * 1.03),
                enrichment: (!silent).then(|| hop.enrichment()),
            }
        })
        .collect();
    ProbeRun {
        target_id: demo.id.to_owned(),
        started_unix_ms: ts,
        finished_unix_ms: ts + 11_000,
        resolved_address: Some(demo.resolved.parse().expect("documentation address")),
        protocol: ProbeProtocol::Icmp,
        mode: ProbeMode::Privileged,
        ping: if down {
            PingSummary {
                sent: 10,
                received: 0,
                loss_pct: 100.0,
                ..PingSummary::default()
            }
        } else {
            PingSummary {
                sent: 10,
                received: 10,
                loss_pct: 0.0,
                rtt_min_ms: Some(rtt * 0.9),
                rtt_avg_ms: Some(rtt),
                rtt_max_ms: Some(rtt * 1.3),
                jitter_ms: Some(rtt * 0.04 + 0.1),
            }
        },
        hops: stats,
        destination_reached: !down,
        failure: down.then(|| ProbeFailure {
            kind: ProbeFailureKind::Timeout,
            message: "No reply from the destination".to_owned(),
        }),
    }
}

fn state_at(index: usize, now: i64) -> (TargetState, u32) {
    if failing(index, now, now) {
        return (TargetState::Down, 4);
    }
    let rtt = ping_rtt(index, now, now);
    match TARGETS[index].latency_threshold {
        Some(limit) if rtt > limit => (TargetState::Degraded, 0),
        _ => (TargetState::Up, 0),
    }
}

fn status(index: usize, now: i64) -> TargetStatus {
    let (state, consecutive_failures) = state_at(index, now);
    TargetStatus {
        target: target_of(&TARGETS[index]),
        state,
        consecutive_failures,
        last_run: Some(run_at(index, now - 20_000, now)),
    }
}

/// Incident records, newest first.
pub fn incidents(now: i64) -> Vec<ReachabilityEvent> {
    let web = &TARGETS[2];
    let branch_hop = SHARED[2].hop_ref(3);
    let path_before: Vec<Option<IpAddr>> = vec![
        Some(SHARED[0].address()),
        Some(SHARED[1].address()),
        Some(SHARED[2].address()),
        Some(TRANSIT[0].address()),
        Some(web.resolved.parse().expect("documentation address")),
    ];
    let mut path_after = path_before.clone();
    path_after[3] = Some(ALTERNATE.address());
    vec![
        ReachabilityEvent::EndpointDown {
            target_id: "branch".to_owned(),
            consecutive_failures: 4,
            blamed_hop: Some(branch_hop.clone()),
            ts_unix_ms: now - 25 * MINUTE_MS,
        },
        ReachabilityEvent::HighLatency {
            target_id: "web".to_owned(),
            rtt_ms: 182.4,
            threshold_ms: 150.0,
            ts_unix_ms: now - 3 * HOUR_MS,
        },
        ReachabilityEvent::PacketLoss {
            target_id: "dns".to_owned(),
            loss_pct: 12.0,
            threshold_pct: 5.0,
            from_hop: Some(SHARED[1].hop_ref(2)),
            ts_unix_ms: now - 9 * HOUR_MS,
        },
        ReachabilityEvent::PathChanged {
            target_id: "web".to_owned(),
            baseline_labels: vec![
                Some(SHARED[0].label()),
                Some(SHARED[1].label()),
                Some(SHARED[2].label()),
                Some(TRANSIT[0].label()),
                None,
            ],
            observed_labels: vec![
                Some(SHARED[0].label()),
                Some(SHARED[1].label()),
                Some(SHARED[2].label()),
                Some(ALTERNATE.label()),
                None,
            ],
            baseline: path_before,
            observed: path_after,
            ts_unix_ms: now - 26 * HOUR_MS,
        },
        ReachabilityEvent::HopFailure {
            target_id: "web".to_owned(),
            hop: TRANSIT[1].hop_ref(5),
            consecutive_failures: 3,
            ts_unix_ms: now - 30 * HOUR_MS,
        },
        ReachabilityEvent::EndpointRecovered {
            target_id: "branch".to_owned(),
            down_for_ms: 14 * MINUTE_MS as u64,
            ts_unix_ms: now - 48 * HOUR_MS + 14 * MINUTE_MS,
        },
        ReachabilityEvent::EndpointDown {
            target_id: "branch".to_owned(),
            consecutive_failures: 3,
            blamed_hop: Some(branch_hop),
            ts_unix_ms: now - 48 * HOUR_MS,
        },
        ReachabilityEvent::HopsSilentDestinationReachable {
            target_id: "web".to_owned(),
            ts_unix_ms: now - 60 * HOUR_MS,
        },
    ]
}

fn record(event: ReachabilityEvent) -> ReachabilityEventRecord {
    let name =
        target_index(event.target_id()).map_or(event.target_id(), |index| TARGETS[index].name);
    ReachabilityEventRecord {
        summary: incident_summary_named(&event, name),
        event,
    }
}

fn analysis_for(event: &ReachabilityEvent) -> Option<IncidentAnalysis> {
    let evidence = |hops: &[(u8, &Hop, HopRole, bool)]| -> Vec<HopEvidence> {
        hops.iter()
            .map(|(ttl, hop, role, answered)| HopEvidence {
                ttl: *ttl,
                address: answered.then(|| hop.address()),
                role: *role,
                answered: *answered,
                sent: 12,
                received: if *answered { 12 } else { 0 },
                loss_pct: if *answered { 0.0 } else { 100.0 },
                rtt_avg_ms: answered.then_some(hop.rtt),
                rtt_healthy_ms: Some(hop.rtt),
            })
            .collect()
    };
    match event {
        ReachabilityEvent::EndpointDown { ts_unix_ms, .. } => {
            let destination = destination_hop(&TARGETS[3]);
            Some(IncidentAnalysis {
                basis: CauseBasis::LastAnsweringHop,
                cause: SHARED[2].hop_ref(3),
                failed_runs: 4,
                streak_started_unix_ms: Some(*ts_unix_ms - 3 * MINUTE_MS),
                destination_loss_pct: Some(100.0),
                persistence_ratio: None,
                hops: evidence(&[
                    (1, &SHARED[0], HopRole::Upstream, true),
                    (2, &SHARED[1], HopRole::Upstream, true),
                    (3, &SHARED[2], HopRole::Cause, true),
                    (4, &TRANSIT[0], HopRole::Downstream, false),
                    (5, &destination, HopRole::Destination, false),
                ]),
                caveats: vec![],
            })
        }
        ReachabilityEvent::PacketLoss { ts_unix_ms, .. } => Some(IncidentAnalysis {
            basis: CauseBasis::LossOnset,
            cause: SHARED[1].hop_ref(2),
            failed_runs: 5,
            streak_started_unix_ms: Some(*ts_unix_ms - 5 * MINUTE_MS),
            destination_loss_pct: Some(12.0),
            persistence_ratio: Some(0.8),
            hops: evidence(&[
                (1, &SHARED[0], HopRole::Upstream, true),
                (2, &SHARED[1], HopRole::Cause, true),
                (3, &SHARED[2], HopRole::Downstream, true),
            ]),
            caveats: vec![],
        }),
        _ => None,
    }
}

fn blame_records(now: i64) -> Vec<HopBlameRecord> {
    incidents(now)
        .into_iter()
        .filter_map(|event| {
            let (hop, basis) = match &event {
                ReachabilityEvent::EndpointDown {
                    blamed_hop: Some(hop),
                    ..
                } => (hop.clone(), CauseBasis::LastAnsweringHop),
                ReachabilityEvent::PacketLoss {
                    from_hop: Some(hop),
                    ..
                } => (hop.clone(), CauseBasis::LossOnset),
                ReachabilityEvent::HopFailure { hop, .. } => {
                    (hop.clone(), CauseBasis::NoHopAnswered)
                }
                _ => return None,
            };
            let name = target_index(event.target_id()).map_or("", |index| TARGETS[index].name);
            Some(HopBlameRecord {
                target_id: event.target_id().to_owned(),
                target_name: name.to_owned(),
                kind: event.kind(),
                ts_unix_ms: event.ts_unix_ms(),
                ttl: hop.ttl,
                address: hop.address,
                basis,
                summary: incident_summary_named(&event, name),
            })
        })
        .collect()
}

fn newest_first<T>(rows: Vec<T>, query: &EventQuery, ts: impl Fn(&T) -> i64) -> Vec<T> {
    rows.into_iter()
        .filter(|row| query.range.contains(ts(row)))
        .take(query.effective_limit() as usize)
        .collect()
}

pub struct DemoReachability {
    clock: DemoClock,
}

impl DemoReachability {
    pub fn new(clock: DemoClock) -> Self {
        Self { clock }
    }

    fn unknown_target(id: &str) -> RemoteError {
        RemoteError::new(ErrorCode::BadRequest, format!("no target '{id}'"))
    }

    fn runs(&self, index: usize, query: &EventQuery) -> Vec<ProbeRun> {
        let now = self.clock.now_ms();
        let limit = (query.effective_limit() as usize).min(MAX_RUNS);
        let end = query.range.end_unix_ms.min(now);
        let step = (query.range.duration_ms() / limit as i64).max(MINUTE_MS);
        let mut runs = Vec::new();
        let mut ts = end / MINUTE_MS * MINUTE_MS;
        while ts >= query.range.start_unix_ms && runs.len() < limit {
            runs.push(run_at(index, ts, now));
            ts -= step;
        }
        runs
    }
}

#[async_trait]
impl PillarBackend for DemoReachability {
    type Command = Command;
    type Topic = Topic;

    async fn handle(
        &self,
        command: Command,
        _ctx: &BackendContext,
    ) -> Result<Response, RemoteError> {
        let now = self.clock.now_ms();
        let index_of = |id: &str| target_index(id).ok_or_else(|| Self::unknown_target(id));
        match command {
            Command::Read(ReadCommand::Targets) => Ok(Response::Targets(
                (0..TARGETS.len()).map(|index| status(index, now)).collect(),
            )),
            Command::Read(ReadCommand::Target { target_id }) => Ok(Response::Target(Box::new(
                status(index_of(&target_id)?, now),
            ))),
            Command::Read(ReadCommand::Runs { target_id, query }) => {
                Ok(Response::Runs(self.runs(index_of(&target_id)?, &query)))
            }
            Command::Read(ReadCommand::LatencyHistory { target_id, query }) => {
                let index = index_of(&target_id)?;
                let points = i64::from(query.effective_max_points()).min(MAX_RUNS as i64);
                let step = (query.range.duration_ms() / points).max(MINUTE_MS);
                let mut out = Vec::new();
                let mut ts = query.range.start_unix_ms;
                while ts < query.range.end_unix_ms.min(now) {
                    if !failing(index, ts, now) {
                        out.push(SeriesPoint {
                            ts_unix_ms: ts,
                            value: ping_rtt(index, ts, now),
                        });
                    }
                    ts += step;
                }
                Ok(Response::LatencyHistory(out))
            }
            Command::Read(ReadCommand::RollingHops { target_id }) => Ok(Response::RollingHops(
                run_at(index_of(&target_id)?, now - 20_000, now).hops,
            )),
            Command::Read(ReadCommand::Capabilities) => {
                Ok(Response::Capabilities(ReachabilityCapabilities {
                    mode: ProbeMode::Privileged,
                    probe_modes_available: ProbeModes::FULL,
                    degraded_reason: None,
                }))
            }
            Command::Read(ReadCommand::Events { target_id, query }) => {
                let rows = incidents(now)
                    .into_iter()
                    .filter(|event| {
                        target_id
                            .as_deref()
                            .is_none_or(|id| event.target_id() == id)
                    })
                    .map(record)
                    .collect();
                Ok(Response::Events(newest_first(rows, &query, |row| {
                    row.event.ts_unix_ms()
                })))
            }
            Command::Read(ReadCommand::IncidentAnalysis {
                target_id,
                kind,
                ts_unix_ms,
            }) => Ok(Response::IncidentAnalysis(
                incidents(now)
                    .iter()
                    .find(|event| {
                        event.target_id() == target_id
                            && event.kind() == kind
                            && event.ts_unix_ms() == ts_unix_ms
                    })
                    .and_then(analysis_for),
            )),
            Command::Read(ReadCommand::HopBlameHistory {
                target_id,
                address,
                ttl,
                query,
            }) => {
                let rows = blame_records(now)
                    .into_iter()
                    .filter(|row| target_id.as_deref().is_none_or(|id| row.target_id == id))
                    .filter(|row| address.is_none_or(|wanted| row.address == Some(wanted)))
                    .filter(|row| ttl.is_none_or(|wanted| row.ttl == wanted))
                    .collect();
                Ok(Response::HopBlameHistory(newest_first(
                    rows,
                    &query,
                    |row| row.ts_unix_ms,
                )))
            }
            Command::Read(ReadCommand::IncidentReport { .. }) => Err(RemoteError::new(
                ErrorCode::Internal,
                "incident reports are rendered by the pillar wrapper",
            )),
            Command::Configure(ConfigureCommand::UpsertTarget(_))
            | Command::Configure(ConfigureCommand::RemoveTarget { .. })
            | Command::Configure(ConfigureCommand::RunNow { .. }) => Ok(Response::Ack),
        }
    }

    async fn subscribe(
        &self,
        topic: Topic,
        _ctx: &BackendContext,
    ) -> Result<mpsc::Receiver<Event>, RemoteError> {
        let clock = self.clock;
        Ok(match topic {
            Topic::Runs { target_id } => {
                let mut next = 0usize;
                periodic(5_000, move || {
                    let now = clock.now_ms();
                    let index = match target_id.as_deref().and_then(target_index) {
                        Some(index) => index,
                        None => {
                            next = (next + 1) % TARGETS.len();
                            next
                        }
                    };
                    Event::Run(Box::new(run_at(index, now, now)))
                })
            }
            Topic::Events => idle(),
        })
    }
}
