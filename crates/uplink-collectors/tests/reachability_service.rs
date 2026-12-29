//! Engine, backend and collector tests for the reachability pillar with a
//! scripted prober.
#![allow(clippy::unwrap_used)]

use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::sync::mpsc;
use uplink_collectors::error::PersistError;
use uplink_collectors::health_window::HEALTH_WINDOW;
use uplink_collectors::reachability::common::scheduler::SchedulerConfig;
use uplink_collectors::reachability::common::{
    incident_summary_named, HopEnrichment, HopSeries, PingOptions, PingSeries, ProbeError,
    ProbeFailureKind, ProbeLimits, ProbeMode, ProbeModes, ProbePersistence, ProbeProtocol,
    ProbeRun, Prober, ReachabilityEvent, ResolvedTarget, Target, TargetState, TraceOptions,
};
use uplink_collectors::reachability::service::{
    build, EngineConfig, EngineDeps, ReachabilityBackend, ReachabilityCollector, ReachabilityEngine,
};
use uplink_collectors::service::{
    AlertSink, BackendContext, Enricher, MemorySettingsStore, PillarBackend, PillarBuildContext,
    SettingsStore,
};
use uplink_core::collector::{Collector, CollectorHealth, PrivilegeMode};
use uplink_proto::alerts::AlertInput;
use uplink_proto::error::ErrorCode;
use uplink_proto::query::{EventQuery, HistoryQuery, SeriesPoint, TimeRange};
use uplink_proto::reachability::{
    Command, ConfigureCommand, Event, HopBlameRecord, IncidentAnalysis, ReachabilityEventKind,
    ReachabilityEventRecord, ReadCommand, Response, Topic,
};
use uplink_proto::transport::{PeerCredentials, WindowsPeer};

const HOP1: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));
const DEST: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10));

#[derive(Clone, Default)]
struct Step {
    ping: Vec<Option<f64>>,
    hops: Vec<HopSeries>,
}

struct ScriptedProber {
    modes: ProbeModes,
    steps: Mutex<VecDeque<Step>>,
    fallback: Step,
    active: Mutex<Step>,
    traces: Mutex<u32>,
}

impl ScriptedProber {
    fn new(modes: ProbeModes, steps: Vec<Step>, fallback: Step) -> Arc<Self> {
        Arc::new(Self {
            modes,
            steps: Mutex::new(steps.into()),
            fallback,
            active: Mutex::new(Step::default()),
            traces: Mutex::new(0),
        })
    }

    fn traces(&self) -> u32 {
        *self.traces.lock().unwrap()
    }
}

#[async_trait]
impl Prober for ScriptedProber {
    fn mode(&self) -> ProbeMode {
        if self.modes.tcp {
            ProbeMode::Privileged
        } else {
            ProbeMode::Degraded
        }
    }

    fn probe_modes(&self) -> ProbeModes {
        self.modes
    }

    fn degraded_reason(&self) -> Option<String> {
        (!self.modes.tcp).then(|| "scripted degraded prober".into())
    }

    async fn ping(
        &self,
        _target: &ResolvedTarget,
        _options: &PingOptions,
    ) -> Result<PingSeries, ProbeError> {
        let step = self
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| self.fallback.clone());
        let rtts_ms = step.ping.clone();
        *self.active.lock().unwrap() = step;
        Ok(PingSeries { rtts_ms })
    }

    async fn trace(
        &self,
        _target: &ResolvedTarget,
        _options: &TraceOptions,
    ) -> Result<Vec<HopSeries>, ProbeError> {
        *self.traces.lock().unwrap() += 1;
        Ok(self.active.lock().unwrap().hops.clone())
    }
}

#[derive(Default)]
struct MemoryStore {
    runs: Mutex<Vec<ProbeRun>>,
    events: Mutex<Vec<ReachabilityEvent>>,
    event_target_names: Mutex<Vec<String>>,
    analyses: Mutex<Vec<(ReachabilityEvent, IncidentAnalysis)>>,
    /// Further `record_run` calls that fail before writes succeed again.
    failing_runs: Mutex<u32>,
}

#[async_trait]
impl ProbePersistence for MemoryStore {
    async fn record_run(&self, run: &ProbeRun) -> Result<(), PersistError> {
        {
            let mut failing = self.failing_runs.lock().unwrap();
            if *failing > 0 {
                *failing -= 1;
                return Err(PersistError("disk full".into()));
            }
        }
        self.runs.lock().unwrap().push(run.clone());
        Ok(())
    }

    async fn query_runs(
        &self,
        target_id: &str,
        _query: EventQuery,
    ) -> Result<Vec<ProbeRun>, PersistError> {
        Ok(self
            .runs
            .lock()
            .unwrap()
            .iter()
            .rev()
            .filter(|run| run.target_id == target_id)
            .cloned()
            .collect())
    }

    async fn latency_history(
        &self,
        target_id: &str,
        _query: HistoryQuery,
    ) -> Result<Vec<SeriesPoint>, PersistError> {
        Ok(self
            .runs
            .lock()
            .unwrap()
            .iter()
            .filter(|run| run.target_id == target_id)
            .filter_map(|run| {
                run.ping.rtt_avg_ms.map(|value| SeriesPoint {
                    ts_unix_ms: run.started_unix_ms,
                    value,
                })
            })
            .collect())
    }

    async fn record_event(
        &self,
        event: &ReachabilityEvent,
        target_name: &str,
    ) -> Result<(), PersistError> {
        self.event_target_names
            .lock()
            .unwrap()
            .push(target_name.to_string());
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
                summary: incident_summary_named(event, event.target_id()),
            })
            .collect())
    }

    async fn record_analysis(
        &self,
        event: &ReachabilityEvent,
        analysis: &IncidentAnalysis,
    ) -> Result<(), PersistError> {
        self.analyses
            .lock()
            .unwrap()
            .push((event.clone(), analysis.clone()));
        Ok(())
    }

    async fn query_analysis(
        &self,
        target_id: &str,
        kind: ReachabilityEventKind,
        ts_unix_ms: i64,
    ) -> Result<Option<IncidentAnalysis>, PersistError> {
        Ok(self
            .analyses
            .lock()
            .unwrap()
            .iter()
            .find(|(event, _)| {
                event.target_id() == target_id
                    && event.kind() == kind
                    && event.ts_unix_ms() == ts_unix_ms
            })
            .map(|(_, analysis)| analysis.clone()))
    }

    async fn query_blame_history(
        &self,
        address: Option<IpAddr>,
        target_id: Option<&str>,
        ttl: Option<u8>,
        _query: EventQuery,
    ) -> Result<Vec<HopBlameRecord>, PersistError> {
        Ok(self
            .analyses
            .lock()
            .unwrap()
            .iter()
            .filter(|(event, analysis)| match address {
                Some(address) => analysis.cause.address == Some(address),
                None => Some(event.target_id()) == target_id && Some(analysis.cause.ttl) == ttl,
            })
            .map(|(event, analysis)| HopBlameRecord {
                target_id: event.target_id().to_string(),
                target_name: event.target_id().to_string(),
                kind: event.kind(),
                ts_unix_ms: event.ts_unix_ms(),
                ttl: analysis.cause.ttl,
                address: analysis.cause.address,
                basis: analysis.basis,
                summary: incident_summary_named(event, event.target_id()),
            })
            .collect())
    }
}

struct TransitEnricher;

#[async_trait]
impl Enricher for TransitEnricher {
    async fn enrich(&self, ips: &[IpAddr]) -> Vec<HopEnrichment> {
        ips.iter()
            .map(|ip| HopEnrichment {
                asn: (*ip == HOP1).then_some(64500),
                as_name: (*ip == HOP1).then(|| "Example Transit".into()),
                ..HopEnrichment::default()
            })
            .collect()
    }
}

struct Harness {
    engine: Arc<ReachabilityEngine>,
    store: Arc<MemoryStore>,
    settings: Arc<MemorySettingsStore>,
}

fn harness(prober: Arc<ScriptedProber>, alerts: AlertSink) -> Harness {
    harness_with(prober, alerts, ProbeLimits::DEFAULT)
}

/// [`harness`] with the interval floor relaxed, so a test can schedule runs
/// faster than the shipped minimum without weakening what every other test
/// holds the engine to.
fn fast_harness(prober: Arc<ScriptedProber>, alerts: AlertSink) -> Harness {
    harness_with(
        prober,
        alerts,
        ProbeLimits {
            min_interval_secs: 1,
            ..ProbeLimits::DEFAULT
        },
    )
}

fn harness_with(prober: Arc<ScriptedProber>, alerts: AlertSink, limits: ProbeLimits) -> Harness {
    let store = Arc::new(MemoryStore::default());
    let settings = Arc::new(MemorySettingsStore::default());
    let engine = ReachabilityEngine::new(
        EngineDeps {
            prober,
            store: store.clone(),
            enricher: Arc::new(TransitEnricher),
            alerts,
            settings: settings.clone(),
            proxy: uplink_core::net_guard::ProxyRouter::default(),
        },
        EngineConfig {
            scheduler: SchedulerConfig {
                start_window: Duration::ZERO,
                ..SchedulerConfig::default()
            },
            limits,
            ..EngineConfig::default()
        },
    );
    Harness {
        engine,
        store,
        settings,
    }
}

/// An interactive Windows caller; `elevated` is the token's elevation. Any
/// interactive caller may make the agent probe, so this only
/// matters for `Privileged`-class commands. Deterministic on every platform -
/// the gate reads the peer's own credentials, not the host OS.
fn windows_caller(elevated: bool) -> BackendContext {
    windows_token(elevated, true)
}

fn windows_token(elevated: bool, interactive: bool) -> BackendContext {
    BackendContext {
        peer: Some(PeerCredentials::Windows(WindowsPeer {
            pid: 42,
            user_sid: "S-1-5-21-1-2-3-1001".into(),
            is_local_system: false,
            is_elevated_admin: elevated,
            is_interactive: interactive,
        })),
        protocol_version: 1,
    }
}

/// A caller the consent gate accepts for sending commands.
fn consented() -> BackendContext {
    windows_caller(true)
}

fn hop(ttl: u8, address: Option<IpAddr>) -> HopSeries {
    HopSeries {
        ttl,
        address,
        rtts_ms: vec![address.map(|_| 1.0); 3],
        is_destination: address == Some(DEST),
    }
}

fn reachable() -> Step {
    Step {
        ping: vec![Some(10.0); 3],
        hops: vec![hop(1, Some(HOP1)), hop(2, Some(DEST))],
    }
}

fn kinds(events: &[ReachabilityEvent]) -> Vec<ReachabilityEventKind> {
    events.iter().map(ReachabilityEvent::kind).collect()
}

#[tokio::test]
async fn engine_localises_an_outage_and_recovers() {
    let down = Step {
        ping: vec![None; 3],
        hops: vec![hop(1, Some(HOP1)), hop(2, None), hop(3, None)],
    };
    let prober = ScriptedProber::new(
        ProbeModes::ICMP_ONLY,
        vec![down.clone(), down, reachable()],
        reachable(),
    );
    let (tx, mut rx) = mpsc::channel(16);
    let h = harness(prober.clone(), AlertSink::new(tx));
    let mut target = Target::new("t", DEST.to_string());
    target.thresholds.consecutive_failures = 2;
    h.engine.upsert_target(target).await.unwrap();

    let (first, events) = h.engine.run_target("t", false).await.unwrap();
    assert!(events.is_empty());
    assert!(!first.destination_reached);
    assert_eq!(first.hops.len(), 3, "lost pings force a trace");
    let enrichment = first.hops[0].enrichment.as_ref().unwrap();
    assert_eq!(enrichment.asn, Some(64500));
    assert_eq!(first.hops[1].enrichment, None);

    let (_, events) = h.engine.run_target("t", false).await.unwrap();
    assert_eq!(
        kinds(&events),
        [
            ReachabilityEventKind::EndpointDown,
            ReachabilityEventKind::HopFailure
        ]
    );
    match &events[0] {
        ReachabilityEvent::EndpointDown { blamed_hop, .. } => {
            assert_eq!(blamed_hop.as_ref().map(|hop| hop.ttl), Some(2));
        }
        other => panic!("unexpected {other:?}"),
    }
    let status = h.engine.status("t").unwrap();
    assert_eq!(
        (status.state, status.consecutive_failures),
        (TargetState::Down, 2)
    );

    let (recovered, events) = h.engine.run_target("t", false).await.unwrap();
    assert_eq!(kinds(&events), [ReachabilityEventKind::EndpointRecovered]);
    assert!(recovered.destination_reached);
    assert!(
        recovered.hops.is_empty(),
        "no trace when pings answer and none is due"
    );
    assert_eq!(
        prober.traces(),
        1,
        "the second lost series reuses the trace the first forced"
    );

    let mut alerts = Vec::new();
    while let Ok(input) = rx.try_recv() {
        alerts.push(input);
    }
    assert_eq!(alerts.len(), 3);
    assert!(alerts
        .iter()
        .all(|input| matches!(input, AlertInput::Reachability(_))));
    assert_eq!(h.store.runs.lock().unwrap().len(), 3);
    assert_eq!(h.engine.rolling_hops("t").len(), 3);
    assert_eq!(
        kinds(&h.store.events.lock().unwrap()),
        [
            ReachabilityEventKind::EndpointDown,
            ReachabilityEventKind::HopFailure,
            ReachabilityEventKind::EndpointRecovered
        ],
        "every emitted event is persisted"
    );

    let backend = ReachabilityBackend::new(h.engine.clone());
    let query = EventQuery::new(TimeRange::new(0, i64::MAX), 10);
    match backend
        .handle(
            Command::Read(ReadCommand::Events {
                target_id: Some("t".into()),
                query,
            }),
            &BackendContext::in_process(),
        )
        .await
        .unwrap()
    {
        Response::Events(records) => {
            assert_eq!(records.len(), 3);
            assert_eq!(
                records[0].event.kind(),
                ReachabilityEventKind::EndpointRecovered
            );
            assert!(records.iter().all(|record| !record.summary.is_empty()));
        }
        other => panic!("unexpected {other:?}"),
    }
}

/// After a restart a continuing outage is not reported again, its end is, and
/// a target that had already recovered starts with a clean slate.
#[tokio::test]
async fn an_outage_continues_over_a_restart_and_still_reports_its_end() {
    let down = Step {
        ping: vec![None; 3],
        hops: vec![hop(1, Some(HOP1)), hop(2, None), hop(3, None)],
    };
    let script = |failures: usize| {
        ScriptedProber::new(
            ProbeModes::ICMP_ONLY,
            vec![down.clone(); failures],
            reachable(),
        )
    };
    let before = harness(script(2), AlertSink::disconnected());
    let mut target = Target::new("t", DEST.to_string());
    target.thresholds.consecutive_failures = 2;
    before.engine.upsert_target(target).await.unwrap();
    for _ in 0..2 {
        before.engine.run_target("t", false).await.unwrap();
    }
    assert_eq!(before.store.events.lock().unwrap().len(), 2);

    let restart = |failures: usize| {
        ReachabilityEngine::new(
            EngineDeps {
                prober: script(failures),
                store: before.store.clone(),
                enricher: Arc::new(TransitEnricher),
                alerts: AlertSink::disconnected(),
                settings: before.settings.clone(),
                proxy: uplink_core::net_guard::ProxyRouter::default(),
            },
            EngineConfig::default(),
        )
    };
    let after = restart(3);
    after.load_targets().await.unwrap();
    for _ in 0..3 {
        let (_, events) = after.run_target("t", false).await.unwrap();
        assert!(events.is_empty(), "already reported: {events:?}");
    }
    let (_, events) = after.run_target("t", false).await.unwrap();
    assert_eq!(kinds(&events), [ReachabilityEventKind::EndpointRecovered]);

    let after = restart(2);
    after.load_targets().await.unwrap();
    let (_, events) = after.run_target("t", false).await.unwrap();
    assert!(events.is_empty());
    let (_, events) = after.run_target("t", false).await.unwrap();
    assert_eq!(events[0].kind(), ReachabilityEventKind::EndpointDown);
}

/// Its alert closed when the target was turned off, so an outage that is
/// still there afterwards has to be reported again.
#[tokio::test]
async fn a_target_turned_off_and_on_again_reports_a_continuing_outage() {
    let down = Step {
        ping: vec![None; 3],
        hops: vec![hop(1, Some(HOP1)), hop(2, None), hop(3, None)],
    };
    let prober = ScriptedProber::new(ProbeModes::ICMP_ONLY, vec![down; 4], reachable());
    let h = harness(prober, AlertSink::disconnected());
    let mut target = Target::new("t", DEST.to_string());
    target.thresholds.consecutive_failures = 2;
    for _ in 0..2 {
        for enabled in [false, true] {
            target.enabled = enabled;
            h.engine.upsert_target(target.clone()).await.unwrap();
        }
        let (_, events) = h.engine.run_target("t", false).await.unwrap();
        assert!(events.is_empty());
        let (_, events) = h.engine.run_target("t", false).await.unwrap();
        assert_eq!(events[0].kind(), ReachabilityEventKind::EndpointDown);
    }
}

#[tokio::test]
async fn an_outage_stores_its_analysis_and_serves_it_with_the_hop_blame_history() {
    let down = Step {
        ping: vec![None; 3],
        hops: vec![hop(1, Some(HOP1)), hop(2, None), hop(3, None)],
    };
    let prober = ScriptedProber::new(ProbeModes::ICMP_ONLY, vec![down.clone(), down], reachable());
    let (tx, _rx) = mpsc::channel(16);
    let h = harness(prober, AlertSink::new(tx));
    let mut target = Target::new("t", DEST.to_string());
    target.name = "Office".into();
    target.thresholds.consecutive_failures = 2;
    h.engine.upsert_target(target).await.unwrap();
    h.engine.run_target("t", false).await.unwrap();
    let (_, events) = h.engine.run_target("t", false).await.unwrap();
    let down_ts = events[0].ts_unix_ms();

    let backend = ReachabilityBackend::new(h.engine.clone());
    let ctx = BackendContext::in_process();
    let query = EventQuery::new(TimeRange::new(0, i64::MAX), 10);
    let analysis = match backend
        .handle(
            Command::Read(ReadCommand::IncidentAnalysis {
                target_id: "t".into(),
                kind: ReachabilityEventKind::EndpointDown,
                ts_unix_ms: down_ts,
            }),
            &ctx,
        )
        .await
        .unwrap()
    {
        Response::IncidentAnalysis(Some(analysis)) => analysis,
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(analysis.cause.ttl, 2);
    assert_eq!(analysis.failed_runs, 2);

    match backend
        .handle(
            Command::Read(ReadCommand::IncidentAnalysis {
                target_id: "t".into(),
                kind: ReachabilityEventKind::EndpointDown,
                ts_unix_ms: down_ts + 1,
            }),
            &ctx,
        )
        .await
        .unwrap()
    {
        Response::IncidentAnalysis(None) => {}
        other => panic!("an incident without analysis must answer None, got {other:?}"),
    }

    match backend
        .handle(
            Command::Read(ReadCommand::HopBlameHistory {
                target_id: Some("t".into()),
                address: None,
                ttl: Some(2),
                query,
            }),
            &ctx,
        )
        .await
        .unwrap()
    {
        Response::HopBlameHistory(records) => {
            assert_eq!(records.len(), 2, "end point down and hop failure");
            assert!(records.iter().all(|r| r.target_name == "Office"));
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test]
async fn a_blame_history_that_names_no_hop_is_refused() {
    let prober = ScriptedProber::new(ProbeModes::ICMP_ONLY, vec![], reachable());
    let (tx, _rx) = mpsc::channel(16);
    let h = harness(prober, AlertSink::new(tx));
    let backend = ReachabilityBackend::new(h.engine.clone());
    let query = EventQuery::new(TimeRange::new(0, i64::MAX), 10);
    for (target_id, ttl) in [(None, None), (Some("t".to_string()), None), (None, Some(2))] {
        let error = backend
            .handle(
                Command::Read(ReadCommand::HopBlameHistory {
                    target_id,
                    address: None,
                    ttl,
                    query,
                }),
                &BackendContext::in_process(),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::BadRequest);
    }
}

/// The hop table and path graph read rolling per-hop stats over
/// `ReadCommand::RollingHops` rather than only the latest run, so a noisy
/// single run does not dominate the display.
#[tokio::test]
async fn rolling_hops_read_command_returns_the_analyzer_window() {
    let prober = ScriptedProber::new(ProbeModes::ICMP_ONLY, vec![reachable(); 3], reachable());
    let (tx, _rx) = mpsc::channel(16);
    let h = harness(prober, AlertSink::new(tx));
    let target = Target::new("t", DEST.to_string());
    h.engine.upsert_target(target).await.unwrap();

    for _ in 0..3 {
        h.engine.run_target("t", true).await.unwrap();
    }

    let backend = ReachabilityBackend::new(h.engine.clone());
    match backend
        .handle(
            Command::Read(ReadCommand::RollingHops {
                target_id: "t".into(),
            }),
            &BackendContext::in_process(),
        )
        .await
        .unwrap()
    {
        Response::RollingHops(hops) => {
            assert_eq!(hops.len(), 2, "one entry per traced TTL");
            assert_eq!(hops, h.engine.rolling_hops("t"));
            let hop1 = hops.iter().find(|h| h.ttl == 1).unwrap();
            assert_eq!(hop1.address, Some(HOP1));
            assert_eq!(hop1.loss_pct, 0.0);
        }
        other => panic!("unexpected {other:?}"),
    }

    match backend
        .handle(
            Command::Read(ReadCommand::RollingHops {
                target_id: "unknown".into(),
            }),
            &BackendContext::in_process(),
        )
        .await
        .unwrap()
    {
        Response::RollingHops(hops) => assert!(hops.is_empty(), "no window for an unknown target"),
        other => panic!("unexpected {other:?}"),
    }
}

/// The incident log appends live entries straight from this topic, so each
/// streamed event has to carry the same server-built summary the persisted
/// record does - otherwise the UI is back to refetching history for its text.
#[tokio::test]
async fn the_events_topic_streams_each_incident_with_its_summary() {
    let down = Step {
        ping: vec![None; 3],
        hops: vec![hop(1, Some(HOP1)), hop(2, None)],
    };
    let prober = ScriptedProber::new(ProbeModes::ICMP_ONLY, vec![down.clone(), down], reachable());
    let h = harness(prober, AlertSink::disconnected());
    let mut target = Target::new("t", DEST.to_string());
    target.name = "Home router".into();
    target.thresholds.consecutive_failures = 1;
    h.engine.upsert_target(target).await.unwrap();

    let backend = ReachabilityBackend::new(h.engine.clone());
    let mut stream = backend
        .subscribe(Topic::Events, &BackendContext::in_process())
        .await
        .unwrap();

    let (_, emitted) = h.engine.run_target("t", false).await.unwrap();
    let first = emitted.first().expect("a failed run emits an incident");

    let streamed = tokio::time::timeout(Duration::from_secs(5), stream.recv())
        .await
        .expect("an event reaches the subscriber")
        .expect("the topic stays open");

    match streamed {
        Event::Incident(record) => {
            assert_eq!(&record.event, first);
            assert_eq!(record.summary, incident_summary_named(first, "Home router"));
            assert!(record.summary.contains("Home router"));
            let stored = h.store.event_target_names.lock().unwrap();
            assert!(!stored.is_empty());
            assert!(stored.iter().all(|name| name == "Home router"));
            assert!(!record.summary.is_empty(), "the summary is the log's text");
        }
        other => panic!("expected a summarised incident, got {other:?}"),
    }
}

#[tokio::test]
async fn degraded_prober_refuses_tcp_without_counting_a_failure() {
    let prober = ScriptedProber::new(ProbeModes::ICMP_ONLY, Vec::new(), reachable());
    let h = harness(prober.clone(), AlertSink::disconnected());
    let mut target = Target::new("tcp", DEST.to_string());
    target.protocol = ProbeProtocol::Tcp { port: 443 };
    h.engine.upsert_target(target).await.unwrap();
    for _ in 0..4 {
        let (run, events) = h.engine.run_target("tcp", true).await.unwrap();
        assert_eq!(
            run.failure.map(|failure| failure.kind),
            Some(ProbeFailureKind::UnsupportedProtocol)
        );
        assert!(events.is_empty());
    }
    let status = h.engine.status("tcp").unwrap();
    assert_eq!(
        (status.state, status.consecutive_failures),
        (TargetState::Unknown, 0)
    );
    assert_eq!(prober.traces(), 0);
}

#[tokio::test]
async fn backend_configures_targets_and_streams_runs() {
    let prober = ScriptedProber::new(ProbeModes::ICMP_ONLY, Vec::new(), reachable());
    let h = harness(prober, AlertSink::disconnected());
    let backend = ReachabilityBackend::new(h.engine.clone());
    // Configuring a probe destination is a sending command, so it needs a
    // consented caller (findings F3/F4); reads do not care.
    let ctx = consented();
    let configure = |command| Command::Configure(command);

    let response = backend
        .handle(
            configure(ConfigureCommand::UpsertTarget(Target::new(
                "t",
                DEST.to_string(),
            ))),
            &ctx,
        )
        .await
        .unwrap();
    assert_eq!(response, Response::Ack);
    let settings: Arc<dyn SettingsStore> = h.settings.clone();
    let stored: Vec<Target> = settings
        .load_or_default(&ReachabilityEngine::targets_key())
        .await
        .unwrap();
    assert_eq!(stored.len(), 1);

    let err = backend
        .handle(
            configure(ConfigureCommand::UpsertTarget(Target::new("bad", " "))),
            &ctx,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::BadRequest);

    match backend
        .handle(Command::Read(ReadCommand::Capabilities), &ctx)
        .await
        .unwrap()
    {
        Response::Capabilities(capabilities) => {
            assert_eq!(capabilities.mode, ProbeMode::Degraded);
            assert_eq!(capabilities.probe_modes_available, ProbeModes::ICMP_ONLY);
        }
        other => panic!("unexpected {other:?}"),
    }

    let mut runs = backend
        .subscribe(
            Topic::Runs {
                target_id: Some("t".into()),
            },
            &ctx,
        )
        .await
        .unwrap();
    let _events = backend.subscribe(Topic::Events, &ctx).await.unwrap();
    backend
        .handle(
            configure(ConfigureCommand::RunNow {
                target_id: "t".into(),
            }),
            &ctx,
        )
        .await
        .unwrap();
    let event = tokio::time::timeout(Duration::from_secs(5), runs.recv())
        .await
        .expect("run event")
        .expect("channel open");
    match event {
        Event::Run(run) => assert!(!run.hops.is_empty(), "RunNow traces"),
        other => panic!("unexpected {other:?}"),
    }

    let query = EventQuery::new(TimeRange::new(0, i64::MAX), 10);
    match backend
        .handle(
            Command::Read(ReadCommand::Runs {
                target_id: "t".into(),
                query,
            }),
            &ctx,
        )
        .await
        .unwrap()
    {
        Response::Runs(runs) => assert_eq!(runs.len(), 1),
        other => panic!("unexpected {other:?}"),
    }
    match backend
        .handle(Command::Read(ReadCommand::Targets), &ctx)
        .await
        .unwrap()
    {
        Response::Targets(statuses) => {
            assert_eq!(statuses.len(), 1);
            assert_eq!(statuses[0].state, TargetState::Up);
            assert!(statuses[0].last_run.is_some());
        }
        other => panic!("unexpected {other:?}"),
    }

    let remove = || {
        configure(ConfigureCommand::RemoveTarget {
            target_id: "t".into(),
        })
    };
    assert_eq!(backend.handle(remove(), &ctx).await.unwrap(), Response::Ack);
    assert_eq!(
        backend.handle(remove(), &ctx).await.unwrap_err().code,
        ErrorCode::BadRequest
    );
    let err = backend
        .handle(
            Command::Read(ReadCommand::Target {
                target_id: "t".into(),
            }),
            &ctx,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::BadRequest);
}

#[tokio::test(flavor = "multi_thread")]
async fn collector_schedules_runs_until_stopped() {
    let prober = ScriptedProber::new(ProbeModes::ICMP_ONLY, Vec::new(), reachable());
    let h = fast_harness(prober, AlertSink::disconnected());
    let mut target = Target::new("sched", DEST.to_string());
    target.ping_interval_secs = 1;
    h.engine.upsert_target(target).await.unwrap();
    let collector = ReachabilityCollector::new(h.engine.clone(), PrivilegeMode::Degraded);
    assert!(matches!(
        collector.health(),
        CollectorHealth::Unavailable { .. }
    ));

    let mut runs = h.engine.subscribe_runs();
    collector.start().await.unwrap();
    assert!(collector.start().await.is_err(), "double start is rejected");
    assert!(matches!(
        collector.health(),
        CollectorHealth::Degraded { .. }
    ));
    for _ in 0..2 {
        let run = tokio::time::timeout(Duration::from_secs(5), runs.recv())
            .await
            .expect("scheduled run")
            .unwrap();
        assert_eq!(run.target_id, "sched");
    }
    collector.stop().await.unwrap();
    assert!(matches!(
        collector.health(),
        CollectorHealth::Unavailable { .. }
    ));
}

#[tokio::test]
async fn health_recovers_once_a_transient_persist_failure_leaves_the_window() {
    let prober = ScriptedProber::new(ProbeModes::FULL, Vec::new(), reachable());
    let h = harness(prober, AlertSink::disconnected());
    h.engine
        .upsert_target(Target::new("t", DEST.to_string()))
        .await
        .unwrap();
    let collector = ReachabilityCollector::new(h.engine.clone(), PrivilegeMode::Privileged);
    collector.start().await.unwrap();
    assert_eq!(collector.health(), CollectorHealth::Healthy);

    *h.store.failing_runs.lock().unwrap() = 1;
    h.engine.run_target("t", false).await.unwrap();
    h.engine.run_target("t", false).await.unwrap();
    assert_eq!(h.engine.persist_failures(), 1);

    let now = Instant::now();
    for _poller in 0..2 {
        let CollectorHealth::Degraded { reason } = collector.health_at(now) else {
            panic!("a failure in the window degrades health for every poller");
        };
        assert!(
            reason.contains("1 probe runs or events failed to persist"),
            "{reason}"
        );
    }
    assert_eq!(
        collector.health_at(now + HEALTH_WINDOW),
        CollectorHealth::Healthy
    );
    assert_eq!(h.engine.persist_failures(), 1, "the lifetime total is kept");
    collector.stop().await.unwrap();
}

#[tokio::test]
async fn every_health_poller_sees_dropped_alert_inputs_until_the_window_passes() {
    let prober = ScriptedProber::new(ProbeModes::FULL, Vec::new(), reachable());
    let (tx, _rx) = mpsc::channel(1);
    let alerts = AlertSink::new(tx).for_source();
    assert!(alerts.emit(AlertInput::Metric {
        series: "filler".into(),
        value: 0.0,
        ts_unix_ms: 0,
    }));
    let h = harness(prober, alerts.clone());
    let collector = ReachabilityCollector::new(h.engine.clone(), PrivilegeMode::Privileged);
    collector.start().await.unwrap();
    assert!(!alerts.emit(AlertInput::Metric {
        series: "dropped".into(),
        value: 0.0,
        ts_unix_ms: 0,
    }));

    let now = Instant::now();
    for _poller in 0..2 {
        let CollectorHealth::Degraded { reason } = collector.health_at(now) else {
            panic!("a drop in the window degrades health for every poller");
        };
        assert!(reason.contains("1 reachability events dropped"), "{reason}");
    }
    assert_eq!(
        collector.health_at(now + HEALTH_WINDOW),
        CollectorHealth::Healthy
    );
    collector.stop().await.unwrap();
}

#[tokio::test]
async fn build_wires_the_platform_prober() {
    let ctx = PillarBuildContext::in_memory(PrivilegeMode::Degraded);
    let parts = build(&ctx, Arc::new(MemoryStore::default())).unwrap();
    assert_eq!(parts.collectors.len(), 1);
    assert_eq!(
        parts.collectors[0].privilege_mode(),
        PrivilegeMode::Degraded
    );
    match parts
        .backend
        .handle(
            Command::Read(ReadCommand::Capabilities),
            &BackendContext::in_process(),
        )
        .await
        .unwrap()
    {
        Response::Capabilities(capabilities) => {
            assert_eq!(capabilities.mode, ProbeMode::Degraded);
            assert_eq!(capabilities.probe_modes_available, ProbeModes::ICMP_ONLY);
            assert!(capabilities.degraded_reason.is_some());
        }
        other => panic!("unexpected {other:?}"),
    }
}

type Tune = Box<dyn Fn(&mut Target)>;

/// Finding F3: every field that decides probe volume is bounded at the
/// configure boundary, for a plain ping/trace target too. Just inside the
/// range is accepted *and stored unchanged*; just outside is refused with
/// `BadRequest` naming the field - never silently clamped.
#[tokio::test]
async fn probe_volume_bounds_are_refused_not_clamped() {
    let l = ProbeLimits::DEFAULT;
    // (case, field named in the refusal, mutation, accepted)
    let cases: Vec<(&str, &str, Tune, bool)> = vec![
        (
            "ping_count at the cap",
            "ping_count",
            Box::new(move |t: &mut Target| t.ping_count = l.max_ping_count),
            true,
        ),
        (
            "ping_count over the cap",
            "ping_count",
            Box::new(move |t: &mut Target| t.ping_count = l.max_ping_count + 1),
            false,
        ),
        (
            "a single echo",
            "ping_count",
            Box::new(|t: &mut Target| t.ping_count = 1),
            true,
        ),
        (
            "no echo at all",
            "ping_count",
            Box::new(|t: &mut Target| t.ping_count = 0),
            false,
        ),
        (
            "ping interval at the floor",
            "ping_interval_secs",
            Box::new(move |t: &mut Target| t.ping_interval_secs = l.min_interval_secs),
            true,
        ),
        (
            "ping interval below the floor",
            "ping_interval_secs",
            Box::new(move |t: &mut Target| t.ping_interval_secs = l.min_interval_secs - 1),
            false,
        ),
        (
            "ping interval at the ceiling",
            "ping_interval_secs",
            Box::new(move |t: &mut Target| t.ping_interval_secs = l.max_interval_secs),
            true,
        ),
        (
            "ping interval above the ceiling",
            "ping_interval_secs",
            Box::new(move |t: &mut Target| t.ping_interval_secs = l.max_interval_secs + 1),
            false,
        ),
        (
            "trace interval at the floor",
            "trace_interval_secs",
            Box::new(move |t: &mut Target| t.trace_interval_secs = l.min_interval_secs),
            true,
        ),
        (
            "trace interval below the floor",
            "trace_interval_secs",
            Box::new(move |t: &mut Target| t.trace_interval_secs = l.min_interval_secs - 1),
            false,
        ),
        (
            "timeout at the floor",
            "timeout_ms",
            Box::new(move |t: &mut Target| t.timeout_ms = l.min_timeout_ms),
            true,
        ),
        (
            "timeout below the floor",
            "timeout_ms",
            Box::new(move |t: &mut Target| t.timeout_ms = l.min_timeout_ms - 1),
            false,
        ),
        (
            "timeout at the ceiling",
            "timeout_ms",
            Box::new(move |t: &mut Target| t.timeout_ms = l.max_timeout_ms),
            true,
        ),
        (
            "timeout above the ceiling",
            "timeout_ms",
            Box::new(move |t: &mut Target| t.timeout_ms = l.max_timeout_ms + 1),
            false,
        ),
        (
            "hops at the cap",
            "max_hops",
            Box::new(move |t: &mut Target| t.max_hops = l.max_hops),
            true,
        ),
        (
            "hops over the cap",
            "max_hops",
            Box::new(move |t: &mut Target| t.max_hops = l.max_hops + 1),
            false,
        ),
        (
            "no hops at all",
            "max_hops",
            Box::new(|t: &mut Target| t.max_hops = 0),
            false,
        ),
    ];

    let prober = ScriptedProber::new(ProbeModes::ICMP_ONLY, Vec::new(), reachable());
    let h = harness(prober, AlertSink::disconnected());
    for (index, (case, field, tune, accepted)) in cases.into_iter().enumerate() {
        let id = format!("t{index}");
        let mut target = Target::new(&id, DEST.to_string());
        tune(&mut target);
        match (accepted, h.engine.upsert_target(target.clone()).await) {
            (true, Ok(())) => assert_eq!(
                h.engine.target(&id).as_ref(),
                Some(&target),
                "{case}: an accepted value is stored exactly as chosen"
            ),
            (true, Err(err)) => panic!("{case}: should be accepted, got {}", err.message),
            (false, Ok(())) => panic!("{case}: should be refused"),
            (false, Err(err)) => {
                assert_eq!(err.code, ErrorCode::BadRequest, "{case}");
                assert!(
                    err.message.contains(field),
                    "{case}: the refusal must name '{field}', got {}",
                    err.message
                );
                assert!(
                    h.engine.target(&id).is_none(),
                    "{case}: a refused target must not be scheduled"
                );
            }
        }
    }
}

/// F3's "no cap on the number of targets". A *new* target is refused once the
/// pillar is full; replacing one is not, so a user sitting at the cap can
/// still correct or disable a target.
#[tokio::test]
async fn the_number_of_targets_is_capped() {
    let limits = ProbeLimits {
        max_targets: 3,
        ..ProbeLimits::DEFAULT
    };
    let prober = ScriptedProber::new(ProbeModes::ICMP_ONLY, Vec::new(), reachable());
    let h = harness_with(prober, AlertSink::disconnected(), limits);
    for index in 0..limits.max_targets {
        h.engine
            .upsert_target(Target::new(format!("t{index}"), DEST.to_string()))
            .await
            .expect("targets up to the cap are accepted");
    }

    let err = h
        .engine
        .upsert_target(Target::new("one-too-many", DEST.to_string()))
        .await
        .expect_err("the target after the cap is refused");
    assert_eq!(err.code, ErrorCode::BadRequest);
    assert!(err.message.contains("targets"), "{}", err.message);
    assert_eq!(h.engine.statuses().len(), limits.max_targets);

    let mut replacement = Target::new("t0", DEST.to_string());
    replacement.enabled = false;
    h.engine
        .upsert_target(replacement)
        .await
        .expect("an existing target can still be corrected at the cap");
}

/// The probe path is the last gate before packets leave: a target that never
/// passed the configure boundary - persisted by an older build, or written
/// straight into the settings store - is refused there too, so the flood
/// never starts.
#[tokio::test]
async fn an_out_of_range_persisted_target_never_reaches_the_prober() {
    let prober = ScriptedProber::new(ProbeModes::ICMP_ONLY, Vec::new(), reachable());
    let h = harness(prober.clone(), AlertSink::disconnected());
    let mut flood = Target::new("flood", DEST.to_string());
    flood.ping_count = ProbeLimits::DEFAULT.max_ping_count + 1;
    let settings: Arc<dyn SettingsStore> = h.settings.clone();
    settings
        .save_typed(&ReachabilityEngine::targets_key(), &vec![flood])
        .await
        .unwrap();
    h.engine.load_targets().await.unwrap();

    let (run, _events) = h.engine.run_target("flood", true).await.unwrap();
    assert_eq!(
        run.failure.map(|failure| failure.kind),
        Some(ProbeFailureKind::Io),
        "the run fails instead of sending"
    );
    assert_eq!(run.ping.sent, 0, "no echo was sent");
    assert_eq!(prober.traces(), 0, "no trace was sent");
}

/// The commands that make the
/// privileged agent probe are admitted for any interactive Windows user, with
/// no elevation. A non-interactive token (service, network or batch logon)
/// and an unidentified in-process caller are still refused. Linux is
/// unchanged - `Configure` already required polkit `auth_admin`.
#[tokio::test]
async fn an_interactive_user_may_probe_but_a_non_interactive_token_may_not() {
    let prober = ScriptedProber::new(ProbeModes::ICMP_ONLY, Vec::new(), reachable());
    let h = harness(prober.clone(), AlertSink::disconnected());
    let backend = ReachabilityBackend::new(h.engine.clone());
    let unelevated = windows_caller(false);
    let non_interactive = windows_token(false, false);

    for command in [
        ConfigureCommand::UpsertTarget(Target::new("t", DEST.to_string())),
        ConfigureCommand::RunNow {
            target_id: "t".into(),
        },
    ] {
        let err = backend
            .handle(Command::Configure(command.clone()), &non_interactive)
            .await
            .expect_err("a non-interactive token must not make the agent probe");
        assert_eq!(err.code, ErrorCode::PermissionDenied, "{command:?}");
        let err = backend
            .handle(
                Command::Configure(command.clone()),
                &BackendContext::in_process(),
            )
            .await
            .expect_err("an unidentified caller cannot have consented");
        assert_eq!(err.code, ErrorCode::PermissionDenied, "{command:?}");
    }
    assert!(
        h.engine.statuses().is_empty(),
        "a refused command changes nothing"
    );
    assert!(
        h.store.runs.lock().unwrap().is_empty(),
        "and probes nothing"
    );

    assert_eq!(
        backend
            .handle(
                Command::Configure(ConfigureCommand::UpsertTarget(Target::new(
                    "t",
                    DEST.to_string()
                ))),
                &unelevated,
            )
            .await
            .expect("an unelevated interactive user may add a target"),
        Response::Ack,
    );
    assert_eq!(
        backend
            .handle(
                Command::Configure(ConfigureCommand::RunNow {
                    target_id: "t".into()
                }),
                &unelevated,
            )
            .await
            .expect("an unelevated interactive user may run it now"),
        Response::Ack,
    );
    assert_eq!(h.engine.statuses().len(), 1);

    // Forgetting a target sends nothing, so it is not gated: this fails on
    // the unknown id, not on consent.
    let err = backend
        .handle(
            Command::Configure(ConfigureCommand::RemoveTarget {
                target_id: "gone".into(),
            }),
            &unelevated,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::BadRequest);
    // Nor is reading.
    assert!(matches!(
        backend
            .handle(Command::Read(ReadCommand::Targets), &unelevated)
            .await
            .unwrap(),
        Response::Targets(_)
    ));
}

/// Target creation needs no elevation, so `ProbeLimits` is
/// the only bound on what an interactive user can make the agent send.
/// It must hold for that caller exactly as it does for an elevated one:
/// refused with `BadRequest`, never clamped, and nothing persisted.
#[tokio::test]
async fn probe_limits_still_bound_an_admitted_interactive_caller() {
    let limits = ProbeLimits {
        max_targets: 2,
        ..ProbeLimits::DEFAULT
    };
    let prober = ScriptedProber::new(ProbeModes::ICMP_ONLY, Vec::new(), reachable());
    let h = harness_with(prober, AlertSink::disconnected(), limits);
    let backend = ReachabilityBackend::new(h.engine.clone());
    let unelevated = windows_caller(false);
    let upsert = |target: Target| Command::Configure(ConfigureCommand::UpsertTarget(target));

    let mut flood = Target::new("flood", DEST.to_string());
    flood.ping_count = limits.max_ping_count + 1;
    let err = backend
        .handle(upsert(flood), &unelevated)
        .await
        .expect_err("an out-of-range ping count is refused for an interactive caller");
    assert_eq!(err.code, ErrorCode::BadRequest);
    assert!(err.message.contains("ping_count"), "{}", err.message);

    let mut fast = Target::new("fast", DEST.to_string());
    fast.ping_interval_secs = limits.min_interval_secs.saturating_sub(1);
    let err = backend
        .handle(upsert(fast), &unelevated)
        .await
        .expect_err("an interval below the floor is refused for an interactive caller");
    assert_eq!(err.code, ErrorCode::BadRequest);
    assert!(h.engine.statuses().is_empty(), "nothing refused was stored");

    for index in 0..limits.max_targets {
        backend
            .handle(
                upsert(Target::new(format!("t{index}"), DEST.to_string())),
                &unelevated,
            )
            .await
            .expect("targets up to the cap are accepted");
    }
    let err = backend
        .handle(
            upsert(Target::new("one-too-many", DEST.to_string())),
            &unelevated,
        )
        .await
        .expect_err("the target count cap applies to an interactive caller");
    assert_eq!(err.code, ErrorCode::BadRequest);
    assert_eq!(h.engine.statuses().len(), limits.max_targets);
}

fn events_read(target_id: &str) -> Command {
    Command::Read(ReadCommand::Events {
        target_id: Some(target_id.into()),
        query: EventQuery::new(TimeRange::new(0, i64::MAX), 50),
    })
}

async fn read_events(
    backend: &ReachabilityBackend,
    target_id: &str,
) -> Vec<ReachabilityEventRecord> {
    match backend
        .handle(events_read(target_id), &BackendContext::in_process())
        .await
        .unwrap()
    {
        Response::Events(records) => records,
        other => panic!("unexpected {other:?}"),
    }
}

async fn next_event_of(
    events: &mut tokio::sync::broadcast::Receiver<ReachabilityEvent>,
    kind: ReachabilityEventKind,
) -> ReachabilityEvent {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let event = events.recv().await.expect("events stay open");
            if event.kind() == kind {
                return event;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {kind:?} event"))
}

/// The incident path end to end through the *scheduler*, as the
/// agent runs it - an unroutable target (every echo and every hop silent, as
/// 192.0.2.1 behaves) opens `EndpointDown` after the default three
/// consecutive failures, the incident is persisted and returned by the
/// `Events` read the Incidents view uses, and recovery closes it.
#[tokio::test(flavor = "multi_thread")]
async fn scheduled_unreachable_target_opens_and_closes_an_incident() {
    let unreachable = Step {
        ping: vec![None; 3],
        hops: vec![hop(1, None), hop(2, None), hop(3, None)],
    };
    let prober = ScriptedProber::new(ProbeModes::FULL, vec![unreachable; 3], reachable());
    let h = fast_harness(prober, AlertSink::disconnected());
    let mut target = Target::new("down", DEST.to_string());
    target.ping_interval_secs = 1;
    assert_eq!(target.thresholds.consecutive_failures, 3, "shipped default");
    h.engine.upsert_target(target).await.unwrap();
    let backend = ReachabilityBackend::new(h.engine.clone());
    let collector = ReachabilityCollector::new(h.engine.clone(), PrivilegeMode::Privileged);
    let mut events = h.engine.subscribe_events();
    collector.start().await.unwrap();

    let down = next_event_of(&mut events, ReachabilityEventKind::EndpointDown).await;
    match &down {
        ReachabilityEvent::EndpointDown {
            consecutive_failures,
            blamed_hop,
            ..
        } => {
            assert_eq!(*consecutive_failures, 3);
            assert_eq!(blamed_hop.as_ref().map(|hop| hop.ttl), Some(1));
        }
        other => panic!("unexpected {other:?}"),
    }
    let status = h.engine.status("down").unwrap();
    assert_eq!(
        (status.state, status.consecutive_failures),
        (TargetState::Down, 3)
    );
    let records = read_events(&backend, "down").await;
    let opened = records
        .iter()
        .find(|record| record.event.kind() == ReachabilityEventKind::EndpointDown)
        .expect("the open incident is persisted and readable");
    assert_eq!(opened.event, down);
    assert!(opened
        .summary
        .contains("did not respond for 3 checks in a row"));

    next_event_of(&mut events, ReachabilityEventKind::EndpointRecovered).await;
    collector.stop().await.unwrap();
    assert_eq!(h.engine.status("down").unwrap().state, TargetState::Up);
    let records = read_events(&backend, "down").await;
    assert_eq!(
        records[0].event.kind(),
        ReachabilityEventKind::EndpointRecovered,
        "newest first: recovery closes the incident"
    );
    let open_close: Vec<_> = records
        .iter()
        .rev()
        .map(|record| record.event.kind())
        .filter(|kind| {
            matches!(
                kind,
                ReachabilityEventKind::EndpointDown | ReachabilityEventKind::EndpointRecovered
            )
        })
        .collect();
    assert_eq!(
        open_close,
        [
            ReachabilityEventKind::EndpointDown,
            ReachabilityEventKind::EndpointRecovered
        ]
    );
}

/// A prober that fails outright (the shape a broken raw-socket path takes)
/// on an unreachable target still counts as a failed run: only a local
/// capability problem - permission denied, unsupported protocol - is kept out
/// of the incident log.
struct ErroringProber(ProbeError);

#[async_trait]
impl Prober for ErroringProber {
    fn mode(&self) -> ProbeMode {
        ProbeMode::Privileged
    }

    fn probe_modes(&self) -> ProbeModes {
        ProbeModes::FULL
    }

    async fn ping(
        &self,
        _target: &ResolvedTarget,
        _options: &PingOptions,
    ) -> Result<PingSeries, ProbeError> {
        Err(self.0.clone())
    }

    async fn trace(
        &self,
        _target: &ResolvedTarget,
        _options: &TraceOptions,
    ) -> Result<Vec<HopSeries>, ProbeError> {
        Err(self.0.clone())
    }
}

#[tokio::test]
async fn probe_errors_open_incidents_but_permission_problems_do_not() {
    for (error, opens) in [
        (ProbeError::Io("no route to host".into()), true),
        (ProbeError::Timeout, true),
        (
            ProbeError::PermissionDenied("access is denied".into()),
            false,
        ),
    ] {
        let store = Arc::new(MemoryStore::default());
        let engine = ReachabilityEngine::new(
            EngineDeps {
                prober: Arc::new(ErroringProber(error.clone())),
                store: store.clone(),
                enricher: Arc::new(TransitEnricher),
                alerts: AlertSink::disconnected(),
                settings: Arc::new(MemorySettingsStore::default()),
                proxy: uplink_core::net_guard::ProxyRouter::default(),
            },
            EngineConfig::default(),
        );
        engine
            .upsert_target(Target::new("t", DEST.to_string()))
            .await
            .unwrap();
        let mut emitted = Vec::new();
        for _ in 0..3 {
            emitted.extend(engine.run_target("t", false).await.unwrap().1);
        }
        let backend = ReachabilityBackend::new(engine.clone());
        let persisted = read_events(&backend, "t").await;
        if opens {
            assert_eq!(
                kinds(&emitted)[0],
                ReachabilityEventKind::EndpointDown,
                "{error}"
            );
            assert_eq!(engine.status("t").unwrap().state, TargetState::Down);
            assert!(persisted
                .iter()
                .any(|record| record.event.kind() == ReachabilityEventKind::EndpointDown));
        } else {
            assert!(emitted.is_empty(), "{error}");
            assert!(persisted.is_empty(), "{error}");
        }
    }
}

/// Routers answer up to the hop limit, and the target lies beyond it.
struct BeyondHopLimit;

#[async_trait]
impl Prober for BeyondHopLimit {
    fn mode(&self) -> ProbeMode {
        ProbeMode::Privileged
    }

    fn probe_modes(&self) -> ProbeModes {
        ProbeModes::FULL
    }

    async fn ping(
        &self,
        target: &ResolvedTarget,
        _options: &PingOptions,
    ) -> Result<PingSeries, ProbeError> {
        Err(ProbeError::HopLimit(target.target.max_hops))
    }

    async fn trace(
        &self,
        _target: &ResolvedTarget,
        options: &TraceOptions,
    ) -> Result<Vec<HopSeries>, ProbeError> {
        Ok((1..=options.max_hops)
            .map(|ttl| HopSeries {
                ttl,
                address: Some(IpAddr::from([192, 0, 2, ttl])),
                rtts_ms: vec![Some(1.0)],
                is_destination: false,
            })
            .collect())
    }
}

/// The reason names the limit, and the route up to it is kept: it shows
/// whether the target is far away or the packets go round in a loop.
#[tokio::test]
async fn a_target_beyond_the_hop_limit_says_so_and_keeps_the_route() {
    let engine = ReachabilityEngine::new(
        EngineDeps {
            prober: Arc::new(BeyondHopLimit),
            store: Arc::new(MemoryStore::default()),
            enricher: Arc::new(TransitEnricher),
            alerts: AlertSink::disconnected(),
            settings: Arc::new(MemorySettingsStore::default()),
            proxy: uplink_core::net_guard::ProxyRouter::default(),
        },
        EngineConfig::default(),
    );
    let mut target = Target::new("t", DEST.to_string());
    target.max_hops = 4;
    engine.upsert_target(target.clone()).await.unwrap();

    let run = engine.run_target("t", true).await.unwrap().0;
    let failure = run.failure.expect("the reason");
    assert!(
        failure.message.contains("within 4 hops"),
        "{}",
        failure.message
    );
    assert!(!run.destination_reached);
    assert_eq!(run.hops.len(), 4);
    assert_eq!((run.ping.sent, run.ping.received), (target.ping_count, 0));
}
