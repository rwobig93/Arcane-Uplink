//! Fixture-driven tests for drop localisation, ECMP-tolerant path changes and
//! event emission. Every run in a fixture carries its exact
//! expected events, so any change to the analysis logic fails a fixture.
//!
//! Fixtures live in `tests/fixtures/reachability/*.trace`, one directive per
//! line (`#` starts a comment):
//!
//! ```text
//! target <id> <destination ip>
//! thresholds failures=<n> latency=<ms|-> loss=<pct|->
//! enrich <ip> <asn> <org name...>
//! run ping=<received>/<sent> [rtt=<ms>]
//! hop <ttl> <ip|*> <received>/<sent> [rtt]
//! expect none
//! expect state=<Unknown|Up|Degraded|Down>
//! expect summary <text contained in one event's incident summary>
//! expect <EventKind> [hop=<ttl>] [addr=<ip|->] [from=<ttl|->]
//! ```

use std::collections::HashMap;
use std::fs;
use std::net::IpAddr;
use std::path::PathBuf;

use uplink_collectors::reachability::common::analysis::destination_reached;
use uplink_collectors::reachability::common::stats::{hop_stat, summarise};
use uplink_collectors::reachability::common::{
    incident_summary, HopEnrichment, HopPathAnalyzer, HopRef, HopSeries, HopStat, PathAnalyzer,
    PingSeries, ProbeMode, ProbeProtocol, ProbeRun, ReachabilityEvent, Target, TargetState,
};
use uplink_proto::reachability::{
    AnalysisCaveat, CauseBasis, IncidentAnalysis, ReachabilityEventKind,
};

const FIXTURES: &[&str] = &[
    "rate_limited_intermediate_hops",
    "ecmp_flaps",
    "destination_only_failure",
    "total_outage_hop1",
    "firewall_silent_hops",
    "latency_and_loss",
];

#[derive(Debug)]
enum Expect {
    Nothing,
    State(TargetState),
    Summary(String),
    Event {
        kind: ReachabilityEventKind,
        hop: Option<u8>,
        addr: Option<Option<IpAddr>>,
        from: Option<Option<u8>>,
    },
}

struct FixtureHop {
    ttl: u8,
    address: Option<IpAddr>,
    received: u32,
    sent: u32,
    rtt: f64,
}

struct FixtureRun {
    line: usize,
    received: u32,
    sent: u32,
    rtt: f64,
    hops: Vec<FixtureHop>,
    expects: Vec<Expect>,
}

struct Fixture {
    name: String,
    target: Target,
    enrichment: HashMap<IpAddr, HopEnrichment>,
    runs: Vec<FixtureRun>,
}

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/reachability")
}

fn ratio(value: &str, ctx: &str) -> (u32, u32) {
    let (received, sent) = value
        .split_once('/')
        .unwrap_or_else(|| panic!("{ctx}: expected <received>/<sent>, got {value:?}"));
    (received.parse().expect(ctx), sent.parse().expect(ctx))
}

fn optional<T: std::str::FromStr>(value: &str, ctx: &str) -> Option<T> {
    (value != "-").then(|| {
        value
            .parse()
            .unwrap_or_else(|_| panic!("{ctx}: bad value {value:?}"))
    })
}

fn event_kind(name: &str, ctx: &str) -> ReachabilityEventKind {
    match name {
        "EndpointDown" => ReachabilityEventKind::EndpointDown,
        "EndpointRecovered" => ReachabilityEventKind::EndpointRecovered,
        "HighLatency" => ReachabilityEventKind::HighLatency,
        "PacketLoss" => ReachabilityEventKind::PacketLoss,
        "PathChanged" => ReachabilityEventKind::PathChanged,
        "HopFailure" => ReachabilityEventKind::HopFailure,
        "HopsSilentDestinationReachable" => ReachabilityEventKind::HopsSilentDestinationReachable,
        other => panic!("{ctx}: unknown event kind {other:?}"),
    }
}

fn parse_expect(content: &str, args: &[&str], ctx: &str) -> Expect {
    match args.first().copied() {
        Some("none") => Expect::Nothing,
        Some("summary") => {
            let text = content
                .trim_start_matches("expect")
                .trim_start()
                .trim_start_matches("summary")
                .trim();
            Expect::Summary(text.to_string())
        }
        Some(state) if state.starts_with("state=") => {
            Expect::State(match &state["state=".len()..] {
                "Unknown" => TargetState::Unknown,
                "Up" => TargetState::Up,
                "Degraded" => TargetState::Degraded,
                "Down" => TargetState::Down,
                other => panic!("{ctx}: unknown state {other:?}"),
            })
        }
        Some(kind) => {
            let mut expect = (None, None, None);
            for arg in &args[1..] {
                let (key, value) = arg
                    .split_once('=')
                    .unwrap_or_else(|| panic!("{ctx}: expected key=value, got {arg:?}"));
                match key {
                    "hop" => expect.0 = Some(value.parse().expect(ctx)),
                    "addr" => expect.1 = Some(optional(value, ctx)),
                    "from" => expect.2 = Some(optional(value, ctx)),
                    other => panic!("{ctx}: unknown expectation key {other:?}"),
                }
            }
            Expect::Event {
                kind: event_kind(kind, ctx),
                hop: expect.0,
                addr: expect.1,
                from: expect.2,
            }
        }
        None => panic!("{ctx}: empty expectation"),
    }
}

fn parse(name: &str) -> Fixture {
    let path = fixture_dir().join(format!("{name}.trace"));
    let text =
        fs::read_to_string(&path).unwrap_or_else(|err| panic!("reading {}: {err}", path.display()));
    let mut target: Option<Target> = None;
    let mut enrichment = HashMap::new();
    let mut runs: Vec<FixtureRun> = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let line = index + 1;
        let ctx = format!("{name}.trace:{line}");
        let content = raw.split('#').next().unwrap_or_default().trim();
        if content.is_empty() {
            continue;
        }
        let words: Vec<&str> = content.split_whitespace().collect();
        let (directive, args) = (words[0], &words[1..]);
        match directive {
            "target" => target = Some(Target::new(args[0], args[1])),
            "thresholds" => {
                let target = target
                    .as_mut()
                    .unwrap_or_else(|| panic!("{ctx}: no target"));
                for arg in args {
                    let (key, value) = arg.split_once('=').expect(&ctx);
                    match key {
                        "failures" => {
                            target.thresholds.consecutive_failures = value.parse().expect(&ctx)
                        }
                        "latency" => target.thresholds.latency_ms = optional(value, &ctx),
                        "loss" => target.thresholds.loss_pct = optional(value, &ctx),
                        other => panic!("{ctx}: unknown threshold {other:?}"),
                    }
                }
            }
            "enrich" => {
                enrichment.insert(
                    args[0].parse::<IpAddr>().expect(&ctx),
                    HopEnrichment {
                        asn: Some(args[1].parse().expect(&ctx)),
                        as_name: Some(args[2..].join(" ")),
                        ..HopEnrichment::default()
                    },
                );
            }
            "run" => {
                let mut run = FixtureRun {
                    line,
                    received: 0,
                    sent: 0,
                    rtt: 20.0,
                    hops: Vec::new(),
                    expects: Vec::new(),
                };
                for arg in args {
                    match arg.split_once('=').expect(&ctx) {
                        ("ping", value) => (run.received, run.sent) = ratio(value, &ctx),
                        ("rtt", value) => run.rtt = value.parse().expect(&ctx),
                        (other, _) => panic!("{ctx}: unknown run field {other:?}"),
                    }
                }
                runs.push(run);
            }
            "hop" => {
                let run = runs
                    .last_mut()
                    .unwrap_or_else(|| panic!("{ctx}: hop before run"));
                let ttl: u8 = args[0].parse().expect(&ctx);
                let (received, sent) = ratio(args[2], &ctx);
                run.hops.push(FixtureHop {
                    ttl,
                    address: (args[1] != "*").then(|| args[1].parse().expect(&ctx)),
                    received,
                    sent,
                    rtt: args
                        .get(3)
                        .map_or(f64::from(ttl), |value| value.parse().expect(&ctx)),
                });
            }
            "expect" => runs
                .last_mut()
                .unwrap_or_else(|| panic!("{ctx}: expect before run"))
                .expects
                .push(parse_expect(content, args, &ctx)),
            other => panic!("{ctx}: unknown directive {other:?}"),
        }
    }
    for run in &runs {
        assert!(
            !run.expects.is_empty(),
            "{name}.trace:{}: every run needs at least one expectation",
            run.line
        );
    }
    Fixture {
        name: name.to_string(),
        target: target.unwrap_or_else(|| panic!("{name}.trace: missing target")),
        enrichment,
        runs,
    }
}

fn series(received: u32, sent: u32, rtt: f64) -> Vec<Option<f64>> {
    (0..sent)
        .map(|index| (index < received).then_some(rtt))
        .collect()
}

fn build_run(fixture: &Fixture, index: usize, run: &FixtureRun) -> ProbeRun {
    let destination: IpAddr = fixture
        .target
        .host
        .parse()
        .expect("fixture target is an IP");
    let ping = summarise(&PingSeries {
        rtts_ms: series(run.received, run.sent, run.rtt),
    });
    let hops: Vec<HopStat> = run
        .hops
        .iter()
        .map(|hop| {
            let mut stat = hop_stat(&HopSeries {
                ttl: hop.ttl,
                address: hop.address,
                rtts_ms: series(hop.received, hop.sent, hop.rtt),
                is_destination: hop.address == Some(destination),
            });
            stat.enrichment = hop
                .address
                .and_then(|address| fixture.enrichment.get(&address).cloned());
            stat
        })
        .collect();
    let started = i64::try_from(index).expect("run index") * 60_000;
    ProbeRun {
        target_id: fixture.target.id.clone(),
        started_unix_ms: started,
        finished_unix_ms: started + 1_000,
        resolved_address: Some(destination),
        protocol: ProbeProtocol::Icmp,
        mode: ProbeMode::Degraded,
        destination_reached: destination_reached(&ping, &hops, Some(destination)),
        ping,
        hops,
        failure: None,
    }
}

fn event_hop(event: &ReachabilityEvent) -> Option<&HopRef> {
    match event {
        ReachabilityEvent::EndpointDown { blamed_hop, .. } => blamed_hop.as_ref(),
        ReachabilityEvent::HopFailure { hop, .. } => Some(hop),
        ReachabilityEvent::PacketLoss { from_hop, .. } => from_hop.as_ref(),
        _ => None,
    }
}

/// Runs a fixture and returns the explanation of every incident that named a hop.
fn run_fixture(name: &str) -> Vec<IncidentAnalysis> {
    let fixture = parse(name);
    let mut analyzer = HopPathAnalyzer::default();
    let mut explained = Vec::new();
    for (index, run) in fixture.runs.iter().enumerate() {
        let ctx = format!("{}.trace:{}", fixture.name, run.line);
        let probe = build_run(&fixture, index, run);
        let analysed = analyzer.ingest_analysed(&fixture.target, &probe);
        let events: Vec<ReachabilityEvent> = analysed.iter().map(|a| a.event.clone()).collect();
        for incident in &analysed {
            let named = event_hop(&incident.event);
            match (named, &incident.analysis) {
                (Some(hop), Some(analysis)) => {
                    assert_eq!(
                        &analysis.cause, hop,
                        "{ctx}: the explanation names the blamed hop"
                    );
                    explained.push(analysis.clone());
                }
                (None, None) => {}
                (named, analysis) => {
                    panic!("{ctx}: blame {named:?} and analysis {analysis:?} disagree")
                }
            }
        }

        let mut expected: Vec<String> = run
            .expects
            .iter()
            .filter_map(|expect| match expect {
                Expect::Event { kind, .. } => Some(format!("{kind:?}")),
                _ => None,
            })
            .collect();
        let mut actual: Vec<String> = events
            .iter()
            .map(|event| format!("{:?}", event.kind()))
            .collect();
        expected.sort();
        actual.sort();
        assert_eq!(
            actual, expected,
            "{ctx}: event kinds differ; events: {events:#?}"
        );

        for expect in &run.expects {
            match expect {
                Expect::Nothing => assert!(events.is_empty(), "{ctx}: expected no events"),
                Expect::State(state) => assert_eq!(
                    analyzer.state(&fixture.target.id),
                    *state,
                    "{ctx}: target state"
                ),
                Expect::Summary(text) => {
                    let summaries: Vec<String> = events.iter().map(incident_summary).collect();
                    assert!(
                        summaries
                            .iter()
                            .any(|summary| summary.contains(text.as_str())),
                        "{ctx}: no summary contains {text:?}: {summaries:#?}"
                    );
                }
                Expect::Event {
                    kind,
                    hop,
                    addr,
                    from,
                } => {
                    let event = events
                        .iter()
                        .find(|event| event.kind() == *kind)
                        .expect("kind checked above");
                    let named = event_hop(event);
                    if let Some(ttl) = hop {
                        assert_eq!(named.map(|hop| hop.ttl), Some(*ttl), "{ctx}: {kind:?} hop");
                    }
                    if let Some(address) = addr {
                        assert_eq!(
                            named.and_then(|hop| hop.address),
                            *address,
                            "{ctx}: {kind:?} address"
                        );
                    }
                    if let Some(ttl) = from {
                        assert_eq!(named.map(|hop| hop.ttl), *ttl, "{ctx}: {kind:?} from hop");
                    }
                }
            }
        }
    }
    explained
}

#[test]
fn rate_limited_intermediate_hops() {
    run_fixture("rate_limited_intermediate_hops");
}

#[test]
fn ecmp_flaps() {
    run_fixture("ecmp_flaps");
}

#[test]
fn destination_only_failure() {
    run_fixture("destination_only_failure");
}

#[test]
fn total_outage_hop1() {
    run_fixture("total_outage_hop1");
}

#[test]
fn firewall_silent_hops() {
    run_fixture("firewall_silent_hops");
}

#[test]
fn latency_and_loss() {
    run_fixture("latency_and_loss");
}

#[test]
fn every_fixture_file_has_a_test() {
    let mut files: Vec<String> = fs::read_dir(fixture_dir())
        .expect("fixture dir")
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            let stem = path.file_stem()?.to_string_lossy().into_owned();
            (path.extension()? == "trace").then_some(stem)
        })
        .collect();
    files.sort();
    let mut known: Vec<String> = FIXTURES.iter().map(|name| name.to_string()).collect();
    known.sort();
    assert_eq!(files, known);
}

fn bases(name: &str) -> Vec<CauseBasis> {
    run_fixture(name).iter().map(|a| a.basis).collect()
}

#[test]
fn fixtures_explain_the_hop_each_incident_blames() {
    assert_eq!(
        bases("destination_only_failure"),
        [CauseBasis::LastAnsweringHop]
    );
    assert_eq!(
        bases("total_outage_hop1"),
        [CauseBasis::NoHopAnswered, CauseBasis::NoHopAnswered],
        "the outage and its failing hop are both explained"
    );
    assert!(bases("firewall_silent_hops").is_empty());
}

#[test]
fn a_rate_limited_transit_hop_is_reported_as_skipped() {
    let analyses = run_fixture("rate_limited_intermediate_hops");
    assert!(!analyses.is_empty());
    assert!(analyses.iter().any(|analysis| analysis
        .caveats
        .iter()
        .any(|caveat| matches!(caveat, AnalysisCaveat::RateLimitedHopsSkipped { .. }))));
}
