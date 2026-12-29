//! End-to-end tests for condition-based service checks: a failing
//! check must drive the *existing* reachability event and alert path, with no
//! new event types and no change to the alert engine.
#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use uplink_collectors::error::PersistError;
use uplink_collectors::reachability::common::{
    HopSeries, PingOptions, PingSeries, ProbeError, ProbeFailureKind, ProbeMode, ProbeModes,
    ProbePersistence, ProbeRun, Prober, ReachabilityEvent, ResolvedTarget, Target, TargetState,
    TraceOptions,
};
use uplink_collectors::reachability::service::{EngineConfig, EngineDeps, ReachabilityEngine};
use uplink_collectors::service::{AlertSink, Enricher, MemorySettingsStore, NoEnrichment};
use uplink_proto::alerts::AlertInput;
use uplink_proto::error::ErrorCode;
use uplink_proto::query::{EventQuery, HistoryQuery, SeriesPoint};
use uplink_proto::reachability::{CheckKind, HttpMethod, ReachabilityEventKind, ServiceCheck};

/// Check targets never reach the prober, so it only has to exist.
struct UnusedProber;

#[async_trait]
impl Prober for UnusedProber {
    fn mode(&self) -> ProbeMode {
        ProbeMode::Degraded
    }

    fn probe_modes(&self) -> ProbeModes {
        ProbeModes::ICMP_ONLY
    }

    async fn ping(
        &self,
        _target: &ResolvedTarget,
        _options: &PingOptions,
    ) -> Result<PingSeries, ProbeError> {
        panic!("a service check must never fall back to the prober")
    }

    async fn trace(
        &self,
        _target: &ResolvedTarget,
        _options: &TraceOptions,
    ) -> Result<Vec<HopSeries>, ProbeError> {
        panic!("a service check must never trace")
    }
}

#[derive(Default)]
struct MemoryStore {
    events: Mutex<Vec<ReachabilityEvent>>,
}

#[async_trait]
impl ProbePersistence for MemoryStore {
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
}

struct Harness {
    engine: Arc<ReachabilityEngine>,
    store: Arc<MemoryStore>,
    alerts: mpsc::Receiver<AlertInput>,
}

fn harness() -> Harness {
    let store = Arc::new(MemoryStore::default());
    let (tx, alerts) = mpsc::channel(16);
    let engine = ReachabilityEngine::new(
        EngineDeps {
            prober: Arc::new(UnusedProber),
            store: store.clone(),
            enricher: Arc::new(NoEnrichment) as Arc<dyn Enricher>,
            alerts: AlertSink::new(tx),
            settings: Arc::new(MemorySettingsStore::default()),
            proxy: uplink_core::net_guard::ProxyRouter::default(),
        },
        EngineConfig::default(),
    );
    Harness {
        engine,
        store,
        alerts,
    }
}

fn tcp_check(port: u16) -> ServiceCheck {
    let mut check = ServiceCheck::new(CheckKind::TcpPort { port }, ["[CONNECTED] == true"]);
    // The fixture is on loopback, which needs the explicit LAN opt-in.
    check.allow_private_networks = true;
    check
}

fn kinds(events: &[ReachabilityEvent]) -> Vec<ReachabilityEventKind> {
    events.iter().map(ReachabilityEvent::kind).collect()
}

/// A listening port, kept open for the test's lifetime.
async fn open_port() -> (TcpListener, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    (listener, port)
}

async fn closed_port() -> u16 {
    let (listener, port) = open_port().await;
    drop(listener);
    port
}

#[tokio::test]
async fn a_failing_check_raises_endpoint_down_and_recovers_through_the_existing_alert_path() {
    let mut h = harness();
    let (listener, reachable) = open_port().await;
    tokio::spawn(async move { while listener.accept().await.is_ok() {} });
    let unreachable = closed_port().await;

    let mut target = Target::new("svc", "127.0.0.1");
    target.thresholds.consecutive_failures = 2;
    target.check = Some(tcp_check(unreachable));
    h.engine
        .upsert_target(target.clone())
        .await
        .expect("upsert");

    // First failure is below the threshold: no event yet.
    let (run, events) = h.engine.run_target("svc", false).await.expect("run");
    assert!(events.is_empty());
    assert!(!run.destination_reached);
    let failure = run.failure.expect("a failed condition is reported");
    assert_eq!(failure.kind, ProbeFailureKind::Io);
    assert!(
        failure.message.contains("[CONNECTED] == true"),
        "the failing condition is named: {}",
        failure.message
    );

    // Second consecutive failure crosses the threshold.
    let (_, events) = h.engine.run_target("svc", false).await.expect("run");
    assert_eq!(kinds(&events), [ReachabilityEventKind::EndpointDown]);
    assert_eq!(h.engine.status("svc").unwrap().state, TargetState::Down);

    // Point the same target at a listening port: it recovers.
    target.check = Some(tcp_check(reachable));
    h.engine.upsert_target(target).await.expect("upsert");
    let (run, events) = h.engine.run_target("svc", false).await.expect("run");
    assert!(run.destination_reached);
    assert!(run.failure.is_none());
    assert_eq!(kinds(&events), [ReachabilityEventKind::EndpointRecovered]);
    assert_eq!(h.engine.status("svc").unwrap().state, TargetState::Up);

    // Both events reached the alert engine as ordinary reachability inputs,
    // so existing rules match them unmodified.
    let mut emitted = Vec::new();
    while let Ok(input) = h.alerts.try_recv() {
        emitted.push(input);
    }
    assert_eq!(emitted.len(), 2);
    assert!(emitted
        .iter()
        .all(|input| matches!(input, AlertInput::Reachability(_))));
    assert_eq!(
        kinds(&h.store.events.lock().unwrap()),
        [
            ReachabilityEventKind::EndpointDown,
            ReachabilityEventKind::EndpointRecovered
        ],
        "check events are persisted like any other reachability event"
    );
}

#[tokio::test]
async fn an_unsafe_or_malformed_check_is_refused_at_configuration_time() {
    let h = harness();

    let ssrf = Target::new("meta", "example.com").with_check(ServiceCheck::new(
        CheckKind::Http {
            url: "https://169.254.169.254/latest/meta-data".into(),
            method: HttpMethod::Get,
        },
        ["[STATUS] == 200"],
    ));
    let err = h
        .engine
        .upsert_target(ssrf)
        .await
        .expect_err("SSRF refused");
    assert_eq!(err.code, ErrorCode::BadRequest);

    let malformed = Target::new("bad", "example.com").with_check(ServiceCheck::new(
        CheckKind::TcpPort { port: 443 },
        ["[STATUS] =! 200"],
    ));
    let err = h
        .engine
        .upsert_target(malformed)
        .await
        .expect_err("malformed condition refused");
    assert_eq!(err.code, ErrorCode::BadRequest);
    assert!(
        err.message.contains("=!"),
        "names the token: {}",
        err.message
    );

    let mut too_fast = Target::new("fast", "example.com").with_check(tcp_check(443));
    too_fast.ping_interval_secs = 1;
    let err = h
        .engine
        .upsert_target(too_fast)
        .await
        .expect_err("interval refused");
    assert_eq!(err.code, ErrorCode::BadRequest);

    // None of the refused targets were scheduled.
    assert!(h.engine.statuses().is_empty());
}
