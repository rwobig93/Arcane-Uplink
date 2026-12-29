//! Live probes against public resolvers. Ignored by default
//! because they need Internet access:
//!
//! `cargo test -p uplink-collectors --test reachability_live -- --ignored --nocapture`
//!
//! The `privileged_*` tests need an elevated process on Windows (the agent's
//! LocalSystem/Administrator path) and `CAP_NET_RAW` on Linux. On Windows the
//! privileged ICMP path is `IcmpSendEcho2`, not trippy - trippy's raw-socket
//! ICMP receive is dropped by the default firewall.
#![allow(clippy::unwrap_used)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use uplink_collectors::error::PersistError;
use uplink_collectors::reachability::common::{
    incident_summary, resolve_target, HopSeries, PingOptions, PingSeries, ProbeLimits,
    ProbePersistence, ProbeProtocol, ProbeRun, ReachabilityEvent, Target, TargetState,
    TraceOptions,
};
use uplink_collectors::reachability::service::{
    platform_prober, EngineConfig, EngineDeps, ReachabilityEngine,
};
use uplink_collectors::service::{AlertSink, MemorySettingsStore, NoEnrichment};
use uplink_core::collector::PrivilegeMode;
use uplink_proto::query::{EventQuery, HistoryQuery, SeriesPoint, TimeRange};
use uplink_proto::reachability::{ReachabilityEventKind, ReachabilityEventRecord};

async fn live(mode: PrivilegeMode, host: &str) -> Result<(PingSeries, Vec<HopSeries>), String> {
    live_target(mode, Target::new("live", host)).await
}

async fn live_target(
    mode: PrivilegeMode,
    mut target: Target,
) -> Result<(PingSeries, Vec<HopSeries>), String> {
    let prober = platform_prober(mode).map_err(|err| err.to_string())?;
    target.ping_count = 4;
    target.max_hops = 30;
    let resolved = resolve_target(&target)
        .await
        .map_err(|err| err.to_string())?;
    let limits = ProbeLimits::DEFAULT;
    let ping_options =
        PingOptions::for_target(&target, limits).map_err(|err| format!("ping options: {err}"))?;
    let trace_options =
        TraceOptions::for_target(&target, limits).map_err(|err| format!("trace options: {err}"))?;
    let ping = prober
        .ping(&resolved, &ping_options)
        .await
        .map_err(|err| format!("ping: {err}"))?;
    let hops = prober
        .trace(&resolved, &trace_options)
        .await
        .map_err(|err| format!("trace: {err}"))?;
    println!(
        "{mode:?} {:?} {} ping {:?}",
        target.protocol, target.host, ping.rtts_ms
    );
    for hop in &hops {
        println!(
            "  ttl {:>2} {:<40} {:?}{}",
            hop.ttl,
            hop.address
                .map_or("*".to_string(), |address| address.to_string()),
            hop.rtts_ms,
            if hop.is_destination {
                " (destination)"
            } else {
                ""
            }
        );
    }
    Ok((ping, hops))
}

fn assert_trace_completed(host: &str, ping: &PingSeries, hops: &[HopSeries]) {
    assert!(
        ping.rtts_ms.iter().any(Option::is_some),
        "{host}: no echo reply"
    );
    assert!(
        hops.last().is_some_and(|hop| hop.is_destination),
        "{host}: trace did not reach the destination"
    );
    let transit = hops
        .iter()
        .filter(|hop| !hop.is_destination && hop.address.is_some())
        .count();
    if transit == 0 {
        println!("{host}: every transit hop silent - is a firewall dropping ICMP time-exceeded?");
    }
}

/// The regression symptom was 100% loss to 1.1.1.1 while `ping.exe` answered;
/// a healthy path loses at most one echo in four.
fn assert_low_loss(host: &str, ping: &PingSeries) {
    let lost = ping.rtts_ms.iter().filter(|rtt| rtt.is_none()).count();
    assert!(
        lost <= 1,
        "{host}: {lost} of {} echoes lost",
        ping.rtts_ms.len()
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "live network: degraded ICMP ping + trace to 1.1.1.1"]
async fn degraded_trace_reaches_ipv4_target() {
    let (ping, hops) = live(PrivilegeMode::Degraded, "1.1.1.1").await.unwrap();
    assert_low_loss("1.1.1.1", &ping);
    assert_trace_completed("1.1.1.1", &ping, &hops);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "live network: degraded ICMPv6 ping + trace (skips without IPv6 connectivity)"]
async fn degraded_trace_reaches_ipv6_target() {
    let host = "2606:4700:4700::1111";
    match live(PrivilegeMode::Degraded, host).await {
        Ok((ping, hops)) if ping.rtts_ms.iter().any(Option::is_some) => {
            assert_trace_completed(host, &ping, &hops);
        }
        Ok(_) => println!("{host}: no ICMPv6 echo reply - IPv6 unavailable, skipping"),
        Err(err) => println!("{host}: {err} - IPv6 unavailable, skipping"),
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "privileged ICMP ping + trace to 1.1.1.1 (Windows: IcmpSendEcho2, run elevated; Linux: trippy, CAP_NET_RAW)"]
async fn privileged_trace_reaches_ipv4_target() {
    let (ping, hops) = live(PrivilegeMode::Privileged, "1.1.1.1").await.unwrap();
    assert_low_loss("1.1.1.1", &ping);
    assert_trace_completed("1.1.1.1", &ping, &hops);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "privileged trippy TCP ping to 1.1.1.1:443; UNVERIFIED on Windows (elevated; transit hops also need an inbound ICMP firewall rule)"]
async fn privileged_tcp_ping_reaches_ipv4_target() {
    let mut target = Target::new("live-tcp", "1.1.1.1");
    target.protocol = ProbeProtocol::Tcp { port: 443 };
    let (ping, _hops) = live_target(PrivilegeMode::Privileged, target)
        .await
        .unwrap();
    assert_low_loss("1.1.1.1:443", &ping);
}

/// Just enough persistence for the live incident check.
#[derive(Default)]
struct EventLog {
    events: Mutex<Vec<ReachabilityEvent>>,
}

#[async_trait]
impl ProbePersistence for EventLog {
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

    async fn record_event(
        &self,
        event: &ReachabilityEvent,
        _target_name: &str,
    ) -> Result<(), PersistError> {
        self.events.lock().unwrap().push(event.clone());
        Ok(())
    }

    async fn query_events(
        &self,
        target_id: Option<&str>,
        _query: EventQuery,
    ) -> Result<Vec<ReachabilityEventRecord>, PersistError> {
        Ok(self
            .events
            .lock()
            .unwrap()
            .iter()
            .rev()
            .filter(|event| target_id.is_none_or(|id| event.target_id() == id))
            .map(|event| ReachabilityEventRecord {
                event: event.clone(),
                summary: incident_summary(event),
            })
            .collect())
    }
}

/// Real probes through the engine: 192.0.2.1 (TEST-NET-1, never routed)
/// fails the configured number of runs and opens `EndpointDown`; pointing the
/// same target at loopback recovers it and closes the incident.
async fn incident_opens_and_closes(mode: PrivilegeMode) {
    let store = Arc::new(EventLog::default());
    let engine = ReachabilityEngine::new(
        EngineDeps {
            prober: platform_prober(mode).unwrap(),
            store: store.clone(),
            enricher: Arc::new(NoEnrichment),
            alerts: AlertSink::disconnected(),
            settings: Arc::new(MemorySettingsStore::default()),
            proxy: uplink_core::net_guard::ProxyRouter::default(),
        },
        EngineConfig::default(),
    );
    let mut target = Target::new("incident", "192.0.2.1");
    target.ping_count = 2;
    target.timeout_ms = 500;
    target.max_hops = 3;
    engine.upsert_target(target.clone()).await.unwrap();

    let mut opened = HashMap::new();
    for _ in 0..target.thresholds.consecutive_failures {
        let (run, events) = engine.run_target("incident", false).await.unwrap();
        println!(
            "{mode:?} 192.0.2.1 run: loss {}% failure {:?} events {:?}",
            run.ping.loss_pct,
            run.failure,
            events
                .iter()
                .map(ReachabilityEvent::kind)
                .collect::<Vec<_>>()
        );
        assert!(!run.destination_reached);
        for event in events {
            opened.insert(event.kind(), event);
        }
    }
    assert!(
        opened.contains_key(&ReachabilityEventKind::EndpointDown),
        "no incident after the configured consecutive failures"
    );
    assert_eq!(engine.status("incident").unwrap().state, TargetState::Down);

    target.host = "127.0.0.1".into();
    engine.upsert_target(target).await.unwrap();
    let (run, events) = engine.run_target("incident", false).await.unwrap();
    println!("{mode:?} 127.0.0.1 run: loss {}%", run.ping.loss_pct);
    assert!(
        events
            .iter()
            .any(|event| event.kind() == ReachabilityEventKind::EndpointRecovered),
        "recovery did not close the incident: {events:?}"
    );
    assert_eq!(engine.status("incident").unwrap().state, TargetState::Up);
    let persisted: Vec<ReachabilityEventKind> = store
        .query_events(
            Some("incident"),
            EventQuery::new(TimeRange::new(0, i64::MAX), 50),
        )
        .await
        .unwrap()
        .into_iter()
        .map(|record| {
            println!("  {}", record.summary);
            record.event.kind()
        })
        .collect();
    assert_eq!(persisted[0], ReachabilityEventKind::EndpointRecovered);
    assert!(persisted.contains(&ReachabilityEventKind::EndpointDown));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "live network: degraded incident open/close against 192.0.2.1 then loopback"]
async fn degraded_unreachable_target_opens_and_closes_an_incident() {
    incident_opens_and_closes(PrivilegeMode::Degraded).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "privileged incident open/close against 192.0.2.1 then loopback (Windows: run elevated)"]
async fn privileged_unreachable_target_opens_and_closes_an_incident() {
    incident_opens_and_closes(PrivilegeMode::Privileged).await;
}
