//! Network-namespace lab scenario. Driven by
//! `scripts/test-reachability-netns.{sh,ps1}`, which runs
//! `docker/reachability-lab/lab.sh` in a privileged Linux container with a
//! `client - r1 - r2 - r3 - target` topology and injects the fault before
//! each invocation. Ignored by default.
//!
//! Environment:
//! - `REACHABILITY_LAB_MODE` - `privileged` (trippy-core) or `degraded`
//!   (ICMP datagram sockets, run without capabilities).
//! - `REACHABILITY_LAB_EXPECT` - `healthy`, `down:<ttl>`, `silent-hop:<ttl>`
//!   or `silent-all`.
//! - `REACHABILITY_LAB_TARGET` - destination (default `10.0.4.2`).
//! - `REACHABILITY_LAB_HOPS` - comma-separated transit hops for `healthy`.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::mpsc;
use uplink_collectors::error::PersistError;
use uplink_collectors::reachability::common::{
    incident_summary, ProbePersistence, ProbeRun, ReachabilityEvent, Target,
};
use uplink_collectors::reachability::service::{
    platform_prober, EngineConfig, EngineDeps, ReachabilityEngine,
};
use uplink_collectors::service::{AlertSink, MemorySettingsStore, NoEnrichment};
use uplink_core::collector::PrivilegeMode;
use uplink_proto::query::{EventQuery, HistoryQuery, SeriesPoint};
use uplink_proto::reachability::ReachabilityEventKind;

const ROUNDS: usize = 3;

struct NullStore;

#[async_trait]
impl ProbePersistence for NullStore {
    async fn record_run(&self, _run: &ProbeRun) -> Result<(), PersistError> {
        Ok(())
    }

    async fn query_runs(
        &self,
        _target_id: &str,
        _query: EventQuery,
    ) -> Result<Vec<ProbeRun>, PersistError> {
        Ok(Vec::new())
    }

    async fn latency_history(
        &self,
        _target_id: &str,
        _query: HistoryQuery,
    ) -> Result<Vec<SeriesPoint>, PersistError> {
        Ok(Vec::new())
    }
}

fn describe(run: &ProbeRun) -> String {
    run.hops
        .iter()
        .map(|hop| {
            format!(
                "{}={}({}/{})",
                hop.ttl,
                hop.address
                    .map_or("*".to_string(), |address| address.to_string()),
                hop.received,
                hop.sent
            )
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the docker/reachability-lab network namespaces"]
async fn lab_scenario() {
    let expect = std::env::var("REACHABILITY_LAB_EXPECT").expect("REACHABILITY_LAB_EXPECT");
    let mode = match std::env::var("REACHABILITY_LAB_MODE").as_deref() {
        Ok("privileged") => PrivilegeMode::Privileged,
        Ok("degraded") => PrivilegeMode::Degraded,
        other => panic!("REACHABILITY_LAB_MODE must be privileged|degraded, got {other:?}"),
    };
    let host = std::env::var("REACHABILITY_LAB_TARGET").unwrap_or_else(|_| "10.0.4.2".into());
    let (scenario, ttl) = match expect.split_once(':') {
        Some((scenario, ttl)) => (scenario, Some(ttl.parse::<u8>().expect("scenario ttl"))),
        None => (expect.as_str(), None),
    };

    let (tx, mut alerts) = mpsc::channel(64);
    let engine = ReachabilityEngine::new(
        EngineDeps {
            prober: platform_prober(mode).expect("prober"),
            store: Arc::new(NullStore),
            enricher: Arc::new(NoEnrichment),
            alerts: AlertSink::new(tx),
            settings: Arc::new(MemorySettingsStore::default()),
            proxy: uplink_core::net_guard::ProxyRouter::default(),
        },
        EngineConfig::default(),
    );
    let mut target = Target::new("lab", host);
    target.ping_count = 4;
    target.timeout_ms = 700;
    target.max_hops = 8;
    target.thresholds.consecutive_failures = ROUNDS as u32;
    engine.upsert_target(target).await.expect("upsert");

    let mut events: Vec<ReachabilityEvent> = Vec::new();
    let mut last = None;
    for round in 1..=ROUNDS {
        let (run, round_events) =
            tokio::time::timeout(Duration::from_secs(60), engine.run_target("lab", true))
                .await
                .expect("run timed out")
                .expect("run");
        println!(
            "LAB {mode:?} {expect} round {round}: reached={} ping={}/{} failure={:?} hops: {}",
            run.destination_reached,
            run.ping.received,
            run.ping.sent,
            run.failure,
            describe(&run)
        );
        for event in &round_events {
            println!("LAB {mode:?} {expect} event: {}", incident_summary(event));
        }
        events.extend(round_events);
        last = Some(run);
    }
    let run = last.expect("at least one round");
    assert!(run.failure.is_none(), "probe failed: {:?}", run.failure);
    let kinds: Vec<ReachabilityEventKind> = events.iter().map(ReachabilityEvent::kind).collect();
    let has = |kind| kinds.contains(&kind);

    match scenario {
        "healthy" => {
            assert!(run.destination_reached);
            assert!(!has(ReachabilityEventKind::EndpointDown), "{kinds:?}");
            let expected: Vec<IpAddr> = std::env::var("REACHABILITY_LAB_HOPS")
                .unwrap_or_default()
                .split(',')
                .filter(|hop| !hop.is_empty())
                .map(|hop| hop.parse().expect("REACHABILITY_LAB_HOPS entry"))
                .collect();
            for (index, address) in expected.iter().enumerate() {
                assert_eq!(run.hops[index].address, Some(*address), "hop {}", index + 1);
            }
        }
        "down" => {
            assert!(!run.destination_reached);
            let blamed = events
                .iter()
                .find_map(|event| match event {
                    ReachabilityEvent::EndpointDown { blamed_hop, .. } => Some(blamed_hop.clone()),
                    _ => None,
                })
                .expect("no EndpointDown")
                .expect("EndpointDown without a blamed hop");
            assert_eq!(Some(blamed.ttl), ttl, "wrong hop blamed");
        }
        "silent-hop" => {
            let ttl = ttl.expect("silent-hop:<ttl>");
            assert!(run.destination_reached);
            for kind in [
                ReachabilityEventKind::EndpointDown,
                ReachabilityEventKind::HopFailure,
                ReachabilityEventKind::PathChanged,
            ] {
                assert!(!has(kind), "rate-limited hop produced {kind:?}");
            }
            let silent = run
                .hops
                .iter()
                .find(|hop| hop.ttl == ttl)
                .expect("hop traced");
            assert_eq!(silent.received, 0, "hop {ttl} should be silent");
            assert!(run.hops.iter().any(|hop| hop.ttl > ttl && hop.received > 0));
        }
        "silent-all" => {
            assert!(run.destination_reached);
            assert!(
                has(ReachabilityEventKind::HopsSilentDestinationReachable),
                "{kinds:?}"
            );
            assert!(!has(ReachabilityEventKind::EndpointDown), "{kinds:?}");
        }
        other => panic!("unknown scenario {other:?}"),
    }

    let mut forwarded = 0;
    while alerts.try_recv().is_ok() {
        forwarded += 1;
    }
    assert_eq!(
        forwarded,
        events.len(),
        "every event reaches the alert sink"
    );
    println!("LAB PASS {mode:?} {expect}");
}
