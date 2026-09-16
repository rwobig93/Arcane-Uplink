//! Engine, backend and collector tests for the reachability pillar with a
//! scripted prober (item 2-6).

use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::mpsc;
use uplink_collectors::error::PersistError;
use uplink_collectors::reachability::common::scheduler::SchedulerConfig;
use uplink_collectors::reachability::common::{
    incident_summary, HopEnrichment, HopSeries, PingOptions, PingSeries, ProbeError,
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
    Command, ConfigureCommand, Event, ReachabilityEventKind, ReachabilityEventRecord, ReadCommand,
    Response, Topic,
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
}

#[async_trait]
impl ProbePersistence for MemoryStore {
    async fn record_run(&self, run: &ProbeRun) -> Result<(), PersistError> {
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

    async fn record_event(&self, event: &ReachabilityEvent) -> Result<(), PersistError> {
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

/// An interactive Windows caller; `elevated` decides whether the consent gate
/// (findings F3/F4) lets a sending command through. Deterministic on every
/// platform - the gate reads the peer's own credentials, not the host OS.
fn windows_caller(elevated: bool) -> BackendContext {
    BackendContext {
        peer: Some(PeerCredentials::Windows(WindowsPeer {
            pid: 42,
            user_sid: "S-1-5-21-1-2-3-1001".into(),
            is_local_system: false,
            is_elevated_admin: elevated,
            is_interactive: true,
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
    assert_eq!(prober.traces(), 2);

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
            assert_eq!(record.summary, incident_summary(first));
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

/// Findings F3/F4: the commands that make the privileged agent probe need a
/// consented caller on Windows, while the ones that send nothing stay
/// unprompted. Linux is unchanged - `Configure` already required polkit
/// `auth_admin` - and an unidentified in-process caller fails closed.
#[tokio::test]
async fn sending_commands_need_consent_and_local_settings_do_not() {
    let prober = ScriptedProber::new(ProbeModes::ICMP_ONLY, Vec::new(), reachable());
    let h = harness(prober.clone(), AlertSink::disconnected());
    let backend = ReachabilityBackend::new(h.engine.clone());
    let unelevated = windows_caller(false);

    for command in [
        ConfigureCommand::UpsertTarget(Target::new("t", DEST.to_string())),
        ConfigureCommand::RunNow {
            target_id: "t".into(),
        },
    ] {
        let err = backend
            .handle(Command::Configure(command.clone()), &unelevated)
            .await
            .expect_err("an unelevated interactive user must not make the agent probe");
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
                &consented(),
            )
            .await
            .unwrap(),
        Response::Ack,
        "an elevated caller reaches the engine"
    );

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
