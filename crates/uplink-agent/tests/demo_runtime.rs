//! The demo data mode end to end: every pillar answers over the real
//! in-process IPC transport, and two runs at the same instant are identical.
#![allow(clippy::unwrap_used)]
#![cfg(feature = "demo-data")]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tempfile::TempDir;
use uplink_agent::alerts::secrets::FileSecretStore;
use uplink_agent::authz::{Authorizer, AuthzDecision};
use uplink_agent::host::AgentHost;
use uplink_agent::runtime::demo::{DemoClock, DemoMode, DemoSeed, MARKER_FILE};
use uplink_agent::runtime::{Runtime, RuntimeConfig};
use uplink_core::collector::PrivilegeMode;
use uplink_core::tier::PermissionTier;
use uplink_proto::client::{Connection, ConnectionConfig};
use uplink_proto::events::{self, EventListQuery};
use uplink_proto::query::{EventQuery, TimeRange};
use uplink_proto::transport::{
    Endpoint, PeerCredentials, PlatformTransport, ServerTrust, Transport, TransportOptions,
};
use uplink_proto::{alerts, host_changes, installs, network, reachability, resources};
use uplink_store::StoreConfig;

const DAY_MS: i64 = 86_400_000;
const TIMEOUT: Duration = Duration::from_secs(20);

/// Reference time captured once per process and rounded to the day; it must follow the wall clock because the agent's startup retention pass prunes events older than 90 days against real time.
fn now() -> i64 {
    static NOW: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *NOW.get_or_init(|| uplink_core::time::now_unix_ms() / DAY_MS * DAY_MS)
}

struct ReadTier;

#[async_trait]
impl Authorizer for ReadTier {
    async fn admit(&self, _peer: &PeerCredentials) -> AuthzDecision {
        AuthzDecision::Allow
    }

    async fn authorize(&self, _peer: &PeerCredentials, required: PermissionTier) -> AuthzDecision {
        if PermissionTier::Read.satisfies(required) {
            AuthzDecision::Allow
        } else {
            AuthzDecision::deny("read tier only")
        }
    }
}

fn transport() -> PlatformTransport {
    PlatformTransport::new(TransportOptions {
        server_trust: ServerTrust::PrivilegedOrCurrentUser,
        unix_socket_group: None,
    })
}

/// What a demo agent answers for one representative request per pillar.
#[derive(Debug, PartialEq)]
struct Answers {
    snapshot: resources::Response,
    inventory: installs::Response,
    live: network::Response,
    targets: reachability::Response,
    devices: host_changes::Response,
    rules: alerts::Response,
}

async fn ask<C: uplink_proto::pillar::PillarCommand>(conn: &Connection, command: C) -> C::Response {
    tokio::time::timeout(TIMEOUT, conn.request(&command))
        .await
        .expect("answered in time")
        .expect("request succeeds")
}

struct DemoAgent {
    running: uplink_agent::runtime::RunningRuntime,
    conn: Connection,
    dir: TempDir,
}

impl DemoAgent {
    async fn start() -> Self {
        let dir: TempDir = tempfile::tempdir().unwrap();
        DemoMode::claim_data_dir(dir.path()).unwrap();
        let mut store = StoreConfig::at_path(dir.path().join("store.db"));
        store.writer_batch.flush_interval = Duration::from_millis(20);
        let config = RuntimeConfig::at_store(PrivilegeMode::Degraded, store).with_demo();
        let secrets = Arc::new(FileSecretStore::new(dir.path().join("secrets.json")));
        let runtime = Runtime::open(config, secrets).await.unwrap();
        let endpoint = Endpoint::unique("demo");
        let builder = AgentHost::builder().authorizer(Arc::new(ReadTier));
        let running = runtime
            .start(
                builder,
                DemoMode::factories(DemoClock::fixed(now())),
                &transport(),
                &endpoint,
            )
            .await
            .unwrap();
        let sink = running.event_sink();
        for draft in DemoSeed::event_drafts(now()) {
            assert!(sink.emit(draft));
        }
        let stream = transport().connect(&endpoint).await.unwrap();
        let conn = Connection::establish(stream, &ConnectionConfig::default())
            .await
            .unwrap();
        Self { running, conn, dir }
    }

    async fn stop(self) {
        drop(self.conn);
        tokio::time::timeout(TIMEOUT, self.running.shutdown())
            .await
            .expect("shutdown completes")
            .expect("shutdown is clean");
        assert!(self.dir.path().join(MARKER_FILE).is_file());
    }

    /// The event log once the hub has written every seeded draft.
    async fn event_log(&self) -> Vec<events::EventRecord> {
        let list = EventListQuery::new(TimeRange::new(now() - 90 * DAY_MS, now() + DAY_MS), 500);
        let expected = DemoSeed::event_drafts(now()).len();
        let mut records = Vec::new();
        for _ in 0..100 {
            let events::Response::Events(found) = ask(
                &self.conn,
                events::Command::Read(events::ReadCommand::List(list.clone())),
            )
            .await
            else {
                panic!("expected events");
            };
            records = found;
            if records.len() >= expected {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        records
    }
}

async fn run_demo_agent() -> (Answers, Vec<events::EventRecord>) {
    let agent = DemoAgent::start().await;
    let conn = &agent.conn;
    let answers = Answers {
        snapshot: ask(
            conn,
            resources::Command::Read(resources::ReadCommand::Snapshot),
        )
        .await,
        inventory: ask(
            conn,
            installs::Command::Read(installs::ReadCommand::Inventory { source: None }),
        )
        .await,
        live: ask(conn, network::Command::Read(network::ReadCommand::Live)).await,
        targets: ask(
            conn,
            reachability::Command::Read(reachability::ReadCommand::Targets),
        )
        .await,
        devices: ask(
            conn,
            host_changes::Command::Read(host_changes::ReadCommand::Inventory),
        )
        .await,
        rules: ask(conn, alerts::Command::Read(alerts::ReadCommand::Rules)).await,
    };
    let records = agent.event_log().await;
    agent.stop().await;
    (answers, records)
}

#[tokio::test]
async fn history_and_incident_detail_are_populated() {
    let agent = DemoAgent::start().await;
    let conn = &agent.conn;
    let range = TimeRange::new(now() - DAY_MS, now());

    let resources::Response::History(history) = ask(
        conn,
        resources::Command::Read(resources::ReadCommand::History {
            series: resources::SeriesKey::new(resources::ResourceMetric::CpuTotalPct, None),
            query: uplink_proto::query::HistoryQuery::new(range, 200),
        }),
    )
    .await
    else {
        panic!("expected history");
    };
    assert!(history.points.len() >= 100);

    let resources::Response::ProcessHistory(usage) = ask(
        conn,
        resources::Command::Read(resources::ReadCommand::ProcessHistory(
            resources::ProcessHistoryQuery {
                metric: resources::UsageMetric::Cpu,
                range,
                max_buckets: 48,
                top: 5,
            },
        )),
    )
    .await
    else {
        panic!("expected process history");
    };
    assert_eq!(usage.apps.len(), 5);
    assert!(usage.recording && usage.other.iter().any(Option::is_some));

    let installs::Response::Reliability(reliability) = ask(
        conn,
        installs::Command::Read(installs::ReadCommand::Reliability {
            query: EventQuery::new(TimeRange::new(now() - 30 * DAY_MS, now()), 100),
        }),
    )
    .await
    else {
        panic!("expected reliability");
    };
    assert!(reliability.len() >= 8);

    let installs::Response::Events(changes) = ask(
        conn,
        installs::Command::Read(installs::ReadCommand::Events {
            query: EventQuery::new(TimeRange::new(now() - 90 * DAY_MS, now()), 100),
            source: None,
        }),
    )
    .await
    else {
        panic!("expected install events");
    };
    let updates = changes
        .iter()
        .filter(|event| matches!(event.kind, installs::InstallEventKind::Updated { .. }))
        .count();
    assert!(updates >= 3);

    let reachability::Response::Events(incidents) = ask(
        conn,
        reachability::Command::Read(reachability::ReadCommand::Events {
            target_id: None,
            query: EventQuery::new(TimeRange::new(now() - 7 * DAY_MS, now()), 100),
        }),
    )
    .await
    else {
        panic!("expected incidents");
    };
    let down = incidents
        .iter()
        .find(|record| record.event.kind() == reachability::ReachabilityEventKind::EndpointDown)
        .expect("an outage");
    let reachability::Response::IncidentAnalysis(analysis) = ask(
        conn,
        reachability::Command::Read(reachability::ReadCommand::IncidentAnalysis {
            target_id: down.event.target_id().to_owned(),
            kind: down.event.kind(),
            ts_unix_ms: down.event.ts_unix_ms(),
        }),
    )
    .await
    else {
        panic!("expected analysis");
    };
    assert!(analysis.is_some_and(|analysis| analysis.hops.len() >= 4));

    let reachability::Response::IncidentReport(report) = ask(
        conn,
        reachability::Command::Read(reachability::ReadCommand::IncidentReport {
            target_id: down.event.target_id().to_owned(),
            kind: down.event.kind(),
            ts_unix_ms: down.event.ts_unix_ms(),
            format: reachability::ReportFormat::Html,
            theme: None,
        }),
    )
    .await
    else {
        panic!("expected a report");
    };
    assert!(!report.bytes.is_empty());

    agent.stop().await;
}

#[tokio::test]
async fn every_pillar_answers_and_two_runs_are_identical() {
    let (first, events) = run_demo_agent().await;
    let (second, _) = run_demo_agent().await;
    assert_eq!(first, second);

    let resources::Response::Snapshot(snapshot) = &first.snapshot else {
        panic!("expected a snapshot");
    };
    assert_eq!(snapshot.ts_unix_ms, now());
    assert!(snapshot.top_processes.len() >= 5 && snapshot.pressure.is_some());
    assert!(!snapshot.gpus.is_empty() && !snapshot.temperatures.is_empty());

    let installs::Response::Inventory(packages) = &first.inventory else {
        panic!("expected an inventory");
    };
    assert!(packages.len() >= 10);

    let network::Response::Live(live) = &first.live else {
        panic!("expected a live view");
    };
    assert!(live.flows.len() >= 10);
    for flow in &live.flows {
        assert!(
            is_documentation_address(flow.remote.ip),
            "{} is not a documentation address",
            flow.remote.ip
        );
    }

    let reachability::Response::Targets(targets) = &first.targets else {
        panic!("expected targets");
    };
    assert_eq!(targets.len(), 4);

    let host_changes::Response::Inventory(devices) = &first.devices;
    assert!(!devices.is_empty());

    let alerts::Response::Rules(rules) = &first.rules else {
        panic!("expected rules");
    };
    assert!(rules.len() >= 4);

    assert!(events.len() >= 20, "event log has {} rows", events.len());
}

#[test]
fn a_real_data_directory_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("store.db"), b"real").unwrap();
    assert!(DemoMode::claim_data_dir(dir.path()).is_err());
    assert!(!dir.path().join(MARKER_FILE).exists());
}

#[test]
fn a_claimed_or_missing_data_directory_is_accepted() {
    let dir = tempfile::tempdir().unwrap();
    let fresh = dir.path().join("fresh");
    DemoMode::claim_data_dir(&fresh).unwrap();
    assert!(fresh.join(MARKER_FILE).is_file());
    std::fs::write(fresh.join("store.db"), b"demo").unwrap();
    DemoMode::claim_data_dir(&fresh).unwrap();
}

fn is_documentation_address(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            matches!((a, b, c), (192, 0, 2) | (198, 51, 100) | (203, 0, 113))
        }
        std::net::IpAddr::V6(v6) => v6.segments()[0] == 0x2001 && v6.segments()[1] == 0x0db8,
    }
}
