//! The demo `network` pillar: long-lived flows between the catalog's apps and
//! its documentation-range endpoints, with rates from deterministic signals.

use std::collections::BTreeSet;
use std::net::IpAddr;
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use tokio::sync::mpsc;
use uplink_collectors::service::{BackendContext, PillarBackend};
use uplink_proto::error::RemoteError;
use uplink_proto::network::{
    ActivityEvent, ActivityPoint, AppRef, AppTraffic, CollectionMode, Command, ConfigureCommand,
    Direction, EndpointAsn, EndpointGeo, Event, FlowRollup, FlowStat, FlowTable, GeoIpStatus,
    HostSource, LiveView, MapActivity, MapSnapshot, NetworkCapabilities, NetworkSettings,
    ReadCommand, RemoteEndpoint, Response, ThresholdSource, Topic, TrafficHistory, Transport,
    ROLLUP_BUCKET_MS,
};
use uplink_proto::query::{SeriesPoint, TimeRange};

use super::catalog::{DemoFlow, DemoRemote, APPS, FLOWS, REMOTES};
use super::signal::Signal;
use super::stream::{idle, periodic};
use super::DemoClock;

const HOUR_MS: i64 = 3_600_000;
const MAX_POINTS: i64 = 400;

fn flow_signal(index: usize, rate: f64) -> Signal {
    Signal::new(
        1_000 + index as u64,
        rate,
        rate * 0.45,
        41.0 + index as f64 * 5.0,
    )
}

/// Upload and download rates of one flow, in bytes per second.
pub fn flow_rates(index: usize, ts: i64) -> (f64, f64) {
    let flow = &FLOWS[index];
    (
        flow_signal(index * 2, flow.tx_bps).at(ts),
        flow_signal(index * 2 + 1, flow.rx_bps).at(ts),
    )
}

/// Upload and download of every flow together.
pub fn total_rates(ts: i64) -> (f64, f64) {
    (0..FLOWS.len())
        .map(|index| flow_rates(index, ts))
        .fold((0.0, 0.0), |(tx, rx), (t, r)| (tx + t, rx + r))
}

fn endpoint(remote: &DemoRemote, port: u16) -> RemoteEndpoint {
    let ip: IpAddr = remote.ip.parse().expect("documentation address");
    let mut endpoint = RemoteEndpoint::new(
        ip,
        port,
        Some(remote.host.to_owned()),
        HostSource::ReverseDns,
    );
    endpoint.geo = Some(EndpointGeo {
        lat: Some(remote.lat),
        lon: Some(remote.lon),
        country_code: Some(remote.country.to_owned()),
        city: Some(remote.city.to_owned()),
    });
    endpoint.asn = Some(EndpointAsn {
        number: remote.asn,
        org: Some(remote.org.to_owned()),
    });
    endpoint
}

fn transport(flow: &DemoFlow) -> Transport {
    if flow.udp {
        Transport::Udp
    } else {
        Transport::Tcp
    }
}

fn flow_stat(index: usize, ts: i64, window_secs: f64) -> FlowStat {
    let flow = &FLOWS[index];
    let (tx, rx) = flow_rates(index, ts);
    FlowStat {
        app: APPS[flow.app].app_ref(),
        transport: transport(flow),
        direction: if flow.inbound {
            Direction::Inbound
        } else {
            Direction::Outbound
        },
        remote: endpoint(&REMOTES[flow.remote], flow.port),
        bytes_sent: Some((tx * window_secs) as u64),
        bytes_recv: Some((rx * window_secs) as u64),
        tx_bps: Some(tx),
        rx_bps: Some(rx),
        connection_count: flow.connections,
        first_seen_unix_ms: ts - flow.first_seen_hours_ago * HOUR_MS,
        last_seen_unix_ms: ts,
        idle_secs: None,
    }
}

fn flows_of(app: Option<&str>) -> impl Iterator<Item = usize> + '_ {
    (0..FLOWS.len()).filter(move |index| app.is_none_or(|id| APPS[FLOWS[*index].app].id == id))
}

fn live_view(ts: i64) -> LiveView {
    let flows: Vec<FlowStat> = (0..FLOWS.len()).map(|i| flow_stat(i, ts, 60.0)).collect();
    let mut apps: Vec<AppTraffic> = Vec::new();
    for flow in &flows {
        match apps
            .iter_mut()
            .find(|traffic| traffic.app.app_identity_id == flow.app.app_identity_id)
        {
            Some(traffic) => {
                traffic.tx_bps = traffic.tx_bps.zip(flow.tx_bps).map(|(a, b)| a + b);
                traffic.rx_bps = traffic.rx_bps.zip(flow.rx_bps).map(|(a, b)| a + b);
                traffic.bytes_sent = traffic.bytes_sent.zip(flow.bytes_sent).map(|(a, b)| a + b);
                traffic.bytes_recv = traffic.bytes_recv.zip(flow.bytes_recv).map(|(a, b)| a + b);
                traffic.active_flows += 1;
            }
            None => apps.push(AppTraffic {
                app: flow.app.clone(),
                tx_bps: flow.tx_bps,
                rx_bps: flow.rx_bps,
                bytes_sent: flow.bytes_sent,
                bytes_recv: flow.bytes_recv,
                active_flows: 1,
            }),
        }
    }
    LiveView {
        ts_unix_ms: ts,
        window_ms: 1_000,
        apps,
        flows,
        capabilities: capabilities(),
    }
}

pub fn capabilities() -> NetworkCapabilities {
    NetworkCapabilities {
        mode: CollectionMode::Full,
        byte_counts_available: true,
        all_processes_visible: true,
        dns_names_available: true,
        service_attribution_available: true,
        events_lost: 0,
        degraded_reason: None,
        geoip: GeoIpStatus::Present {
            city_age_secs: Some(86_400),
            asn_age_secs: Some(86_400),
            city_present: true,
            asn_present: true,
        },
    }
}

fn evenly(range: TimeRange, max_points: u32) -> impl Iterator<Item = i64> {
    let points = i64::from(max_points).clamp(2, MAX_POINTS);
    let step = (range.duration_ms() / points).max(1_000);
    (0..points)
        .map(move |i| range.start_unix_ms + i * step)
        .take_while(move |ts| *ts < range.end_unix_ms)
}

fn busiest(mut flows: Vec<FlowStat>, limit: usize) -> Vec<FlowStat> {
    let load = |flow: &FlowStat| flow.tx_bps.unwrap_or_default() + flow.rx_bps.unwrap_or_default();
    flows.sort_by(|a, b| load(b).total_cmp(&load(a)));
    flows.truncate(limit);
    flows
}

pub struct DemoNetwork {
    clock: DemoClock,
    settings: Mutex<NetworkSettings>,
}

impl DemoNetwork {
    pub fn new(clock: DemoClock) -> Self {
        Self {
            clock,
            settings: Mutex::new(NetworkSettings::default()),
        }
    }

    fn rollups(&self, range: TimeRange, app: Option<&str>, limit: usize) -> Vec<FlowRollup> {
        let span = range.duration_ms().max(ROLLUP_BUCKET_MS);
        let bucket = (span / 48).max(ROLLUP_BUCKET_MS) / ROLLUP_BUCKET_MS * ROLLUP_BUCKET_MS;
        let mut out = Vec::new();
        let mut start = range.start_unix_ms / bucket * bucket;
        while start < range.end_unix_ms {
            for index in flows_of(app) {
                let flow = &FLOWS[index];
                if start < self.clock.now_ms() - flow.first_seen_hours_ago * HOUR_MS {
                    continue;
                }
                let (tx, rx) = flow_rates(index, start + bucket / 2);
                let secs = bucket as f64 / 1_000.0;
                out.push(FlowRollup {
                    bucket_start_unix_ms: start,
                    app_identity_id: APPS[flow.app].id.to_owned(),
                    transport: transport(flow),
                    remote: endpoint(&REMOTES[flow.remote], flow.port),
                    bytes_sent: Some((tx * secs) as u64),
                    bytes_recv: Some((rx * secs) as u64),
                    connection_count: flow.connections,
                });
            }
            start += bucket;
        }
        out.sort_by_key(|rollup| std::cmp::Reverse(rollup.bucket_start_unix_ms));
        out.truncate(limit);
        out
    }

    fn flow_table(&self, range: TimeRange, app: Option<&str>, limit: usize) -> FlowTable {
        let window_secs = range.duration_ms() as f64 / 1_000.0;
        let ts = range.end_unix_ms.min(self.clock.now_ms());
        let flows: Vec<FlowStat> = flows_of(app)
            .map(|i| flow_stat(i, ts, window_secs))
            .collect();
        let total_endpoints = distinct_endpoints(&flows);
        FlowTable {
            range,
            flows: busiest(flows, limit),
            total_endpoints,
            truncated: false,
            oldest_unix_ms: Some(self.clock.now_ms() - 1_200 * HOUR_MS),
        }
    }
}

fn distinct_endpoints(flows: &[FlowStat]) -> u32 {
    flows
        .iter()
        .map(|flow| flow.remote.ip)
        .collect::<BTreeSet<_>>()
        .len() as u32
}

#[async_trait]
impl PillarBackend for DemoNetwork {
    type Command = Command;
    type Topic = Topic;

    async fn handle(
        &self,
        command: Command,
        _ctx: &BackendContext,
    ) -> Result<Response, RemoteError> {
        let now = self.clock.now_ms();
        match command {
            Command::Read(ReadCommand::Live) => Ok(Response::Live(live_view(now))),
            Command::Read(ReadCommand::Flows {
                query,
                app_identity_id,
            }) => Ok(Response::Flows(self.rollups(
                query.range,
                app_identity_id.as_deref(),
                query.effective_limit() as usize,
            ))),
            Command::Read(ReadCommand::TrafficHistory {
                app_identity_id,
                query,
            }) => {
                let (mut tx_bps, mut rx_bps) = (Vec::new(), Vec::new());
                for ts in evenly(query.range, query.effective_max_points()) {
                    let (tx, rx) = flows_of(app_identity_id.as_deref())
                        .map(|index| flow_rates(index, ts))
                        .fold((0.0, 0.0), |(a, b), (t, r)| (a + t, b + r));
                    tx_bps.push(SeriesPoint {
                        ts_unix_ms: ts,
                        value: tx,
                    });
                    rx_bps.push(SeriesPoint {
                        ts_unix_ms: ts,
                        value: rx,
                    });
                }
                Ok(Response::TrafficHistory(TrafficHistory {
                    app_identity_id,
                    tx_bps,
                    rx_bps,
                }))
            }
            Command::Read(ReadCommand::Capabilities) => Ok(Response::Capabilities(capabilities())),
            Command::Read(ReadCommand::Settings) => {
                Ok(Response::Settings(self.settings.lock().clone()))
            }
            Command::Read(ReadCommand::Apps { .. }) => {
                let mut apps: Vec<AppRef> = APPS
                    .iter()
                    .filter(|app| FLOWS.iter().any(|flow| APPS[flow.app].id == app.id))
                    .map(|app| app.app_ref())
                    .collect();
                apps.sort_by(|a, b| a.display_name.cmp(&b.display_name));
                Ok(Response::Apps(apps))
            }
            Command::Read(ReadCommand::MapSnapshot { query }) => {
                let query = query.clamped();
                let ts = query.at_unix_ms.min(now);
                let flows: Vec<FlowStat> = (0..FLOWS.len())
                    .map(|i| flow_stat(i, ts, f64::from(query.window_ms) / 1_000.0))
                    .collect();
                let total_endpoints = distinct_endpoints(&flows);
                Ok(Response::MapSnapshot(MapSnapshot {
                    at_unix_ms: query.at_unix_ms,
                    window_ms: query.window_ms,
                    flows: busiest(flows, query.limit as usize),
                    total_endpoints,
                    truncated: false,
                    oldest_unix_ms: Some(now - 1_200 * HOUR_MS),
                }))
            }
            Command::Read(ReadCommand::MapActivity { query }) => {
                let bucket_ms = query.bucket_ms();
                let bucket = i64::from(bucket_ms);
                let mut points = Vec::new();
                let mut start = query.range.start_unix_ms / bucket * bucket;
                let activity = Signal::new(2_000, 9.0, 3.0, 5_400.0);
                while start < query.range.end_unix_ms {
                    let mid = start + bucket / 2;
                    let (tx, rx) = total_rates(mid);
                    points.push(ActivityPoint {
                        bucket_start_unix_ms: start,
                        bytes: Some(((tx + rx) * bucket as f64 / 1_000.0) as u64),
                        entries: (activity.at(mid).round() as u32).clamp(1, REMOTES.len() as u32),
                    });
                    start += bucket;
                }
                Ok(Response::MapActivity(MapActivity {
                    bucket_ms,
                    points,
                    oldest_unix_ms: Some(now - 1_200 * HOUR_MS),
                }))
            }
            Command::Read(ReadCommand::FlowTable { query }) => {
                let query = query.clamped();
                Ok(Response::FlowTable(self.flow_table(
                    query.range,
                    query.app_identity_id.as_deref(),
                    query.limit as usize,
                )))
            }
            Command::Configure(ConfigureCommand::SetSettings(settings)) => {
                *self.settings.lock() = settings;
                Ok(Response::Ack)
            }
        }
    }

    async fn subscribe(
        &self,
        topic: Topic,
        _ctx: &BackendContext,
    ) -> Result<mpsc::Receiver<Event>, RemoteError> {
        let clock = self.clock;
        Ok(match topic {
            Topic::Live { interval_ms } => periodic(interval_ms, move || {
                Event::Live(Arc::new(live_view(clock.now_ms())))
            }),
            Topic::Activity => idle(),
        })
    }
}

/// First-connection activity for every app with traffic, plus one throughput
/// crossing, oldest history first.
pub fn activity_events(now: i64) -> Vec<ActivityEvent> {
    let mut seen = BTreeSet::new();
    let mut events: Vec<ActivityEvent> = FLOWS
        .iter()
        .filter(|flow| seen.insert(flow.app))
        .map(|flow| ActivityEvent::NewAppConnection {
            app: APPS[flow.app].app_ref(),
            remote: endpoint(&REMOTES[flow.remote], flow.port),
            transport: transport(flow),
            ts_unix_ms: now - flow.first_seen_hours_ago * HOUR_MS,
        })
        .collect();
    events.push(ActivityEvent::BandwidthThresholdCrossed {
        app: APPS[1].app_ref(),
        direction: Direction::Inbound,
        observed_bps: 3_000_000.0,
        threshold_bps: 2_000_000,
        above: true,
        ts_unix_ms: now - 5 * HOUR_MS,
        source: ThresholdSource::EventWatch,
    });
    events
}
