//! Alert state across conditions, restarts and rule changes.

use super::*;
use crate::alerts::notify::desktop::DesktopToastNotifier;
use uplink_proto::network::{ActivityEvent, AppRef, Direction, ThresholdSource};
use uplink_proto::reachability::{HopRef, ReachabilityEvent, ReachabilityEventKind, Target};

/// A store and settings that outlive the hubs loaded over them.
struct Agent {
    temp: TempStore,
    settings: Arc<dyn SettingsStore>,
}

/// One run of the agent with a `desktop` channel.
struct Run {
    hub: Arc<AlertsHub>,
    lifecycle: broadcast::Receiver<Event>,
    toasts: broadcast::Receiver<ToastNotification>,
}

impl Agent {
    /// An agent that checks reachability target `t1`.
    async fn new() -> Self {
        let settings: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        let agent = Self {
            temp: TempStore::open().await,
            settings,
        };
        agent
            .save_targets(vec![Target::new("t1", "10.0.0.1")])
            .await;
        agent
    }

    async fn save_targets(&self, targets: Vec<Target>) {
        self.settings
            .save_typed(&settings_key("reachability", "targets"), &targets)
            .await
            .unwrap();
    }

    async fn start(&self) -> Run {
        let hub = hub(&self.temp, self.settings.clone()).await;
        hub.channels.insert(
            "desktop",
            Arc::new(DesktopToastNotifier::new(hub.toasts.clone())),
        );
        Run {
            lifecycle: hub.lifecycle.subscribe(),
            toasts: hub.toasts.tx.subscribe(),
            hub,
        }
    }

    async fn start_with(&self, rule: Rule) -> Run {
        let run = self.start().await;
        run.configure(ConfigureCommand::UpsertRule(rule)).await;
        run
    }

    async fn record_check(&self, target_id: &'static str, started_unix_ms: i64, answered: bool) {
        self.temp
            .store
            .writer()
            .submit(move |tx| {
                tx.execute(
                    "INSERT INTO probe_runs (target_id, started_unix_ms, success) VALUES (?1, ?2, ?3)",
                    rusqlite::params![target_id, started_unix_ms, answered],
                )
                .map(drop)
            })
            .await
            .unwrap();
    }

    fn states(&self) -> Vec<AlertState> {
        let persistence = StoreAlertsPersistence::new(self.temp.store.alerts());
        let mut alerts = persistence.alerts(all(), None).unwrap();
        alerts.sort_by_key(|alert| alert.id);
        alerts.into_iter().map(|alert| alert.state).collect()
    }
}

impl Run {
    async fn configure(&self, command: ConfigureCommand) {
        self.hub.configure(command, None).await.unwrap();
    }

    async fn input(&self, input: AlertInput) {
        self.hub.handle_input(&input).await;
    }

    fn events(&mut self) -> Vec<Event> {
        std::iter::from_fn(|| self.lifecycle.try_recv().ok()).collect()
    }

    /// Number of notifications sent since the last call.
    async fn notified(&mut self) -> usize {
        self.hub.flush_notifications().await;
        std::iter::from_fn(|| self.toasts.try_recv().ok()).count()
    }
}

fn notifying(rule: Rule) -> Rule {
    Rule {
        channels: vec!["desktop".into()],
        ..rule
    }
}

fn target_rule(cooldown_secs: u64) -> Rule {
    notifying(Rule {
        id: "target".into(),
        name: "Target".into(),
        kind: RuleKind::Reachability {
            target_id: None,
            kinds: vec![
                ReachabilityEventKind::EndpointDown,
                ReachabilityEventKind::EndpointRecovered,
                ReachabilityEventKind::HighLatency,
                ReachabilityEventKind::HopFailure,
            ],
        },
        cooldown_secs,
        ..rule()
    })
}

fn down(ts_unix_ms: i64) -> AlertInput {
    AlertInput::Reachability(ReachabilityEvent::EndpointDown {
        target_id: "t1".into(),
        consecutive_failures: 3,
        blamed_hop: None,
        ts_unix_ms,
    })
}

fn recovered(ts_unix_ms: i64) -> AlertInput {
    AlertInput::Reachability(ReachabilityEvent::EndpointRecovered {
        target_id: "t1".into(),
        down_for_ms: 1_000,
        ts_unix_ms,
    })
}

fn slow(ts_unix_ms: i64) -> AlertInput {
    AlertInput::Reachability(ReachabilityEvent::HighLatency {
        target_id: "t1".into(),
        rtt_ms: 90.0,
        threshold_ms: 50.0,
        ts_unix_ms,
    })
}

fn hop_failure(ts_unix_ms: i64) -> AlertInput {
    AlertInput::Reachability(ReachabilityEvent::HopFailure {
        target_id: "t1".into(),
        hop: HopRef {
            ttl: 4,
            address: None,
            enrichment: None,
        },
        consecutive_failures: 3,
        ts_unix_ms,
    })
}

#[tokio::test]
async fn latency_then_an_outage_inside_the_cooldown_notifies_twice() {
    let agent = Agent::new().await;
    let mut run = agent.start_with(target_rule(300)).await;
    run.input(slow(1_000)).await;
    run.input(down(61_000)).await;
    assert_eq!(run.notified().await, 2);
    run.input(slow(62_000)).await;
    assert_eq!(run.notified().await, 0, "each condition keeps its cooldown");
}

#[tokio::test]
async fn an_outage_followed_by_a_hop_failure_still_clears() {
    let agent = Agent::new().await;
    let mut run = agent.start_with(target_rule(0)).await;
    run.input(down(1_000)).await;
    run.input(hop_failure(2_000)).await;
    run.input(slow(3_000)).await;
    run.input(recovered(4_000)).await;
    assert_eq!(run.notified().await, 4);
    let events = run.events();
    let outage = match &events[0] {
        Event::Fired(record) => record.id,
        other => panic!("unexpected {other:?}"),
    };
    assert!(matches!(&events[3], Event::Resolved(record) if record.id == outage));
}

#[tokio::test]
async fn acknowledging_a_package_alert_does_not_mute_the_next_even_after_a_restart() {
    let agent = Agent::new().await;
    let mut run = agent.start_with(notifying(installs_rule())).await;
    run.input(install("git", 1_000)).await;
    assert_eq!(run.notified().await, 1);
    let alert_id = fired(run.events().remove(0)).id;
    run.configure(ConfigureCommand::AcknowledgeAlert { alert_id })
        .await;
    run.input(install("git", 2_000)).await;
    assert_eq!(run.notified().await, 1);

    let mut run = agent.start().await;
    run.input(install("git", 3_000)).await;
    assert_eq!(run.notified().await, 1);
    assert_eq!(
        agent.states(),
        [AlertState::Firing; 3],
        "a restart leaves one-off alerts as they were"
    );
}

#[tokio::test]
async fn a_problem_that_continues_over_a_restart_is_one_alert() {
    let agent = Agent::new().await;
    let mut run = agent.start_with(target_rule(0)).await;
    run.configure(ConfigureCommand::UpsertRule(notifying(rule())))
        .await;
    run.input(down(1_000)).await;
    run.input(cpu(95.0, 1_000)).await;
    assert_eq!(run.notified().await, 2);
    for n in 0..3 {
        agent.record_check("t1", n, false).await;
    }

    let mut run = agent.start().await;
    run.input(down(5_000)).await;
    run.input(cpu(96.0, 5_000)).await;
    assert_eq!(run.notified().await, 0, "it was already notified");
    assert_eq!(agent.states(), [AlertState::Firing; 2]);

    run.input(recovered(6_000)).await;
    run.input(cpu(10.0, 6_000)).await;
    assert_eq!(run.notified().await, 2, "its end is notified");
    assert_eq!(agent.states(), [AlertState::Resolved; 2]);
}

#[tokio::test]
async fn a_problem_that_ended_during_a_restart_clears() {
    let agent = Agent::new().await;
    let mut run = agent.start_with(notifying(rule())).await;
    run.input(cpu(95.0, 1_000)).await;
    assert_eq!(run.notified().await, 1);

    let mut run = agent.start().await;
    run.input(cpu(10.0, 5_000)).await;
    assert_eq!(run.notified().await, 1);
    assert!(matches!(run.events()[..], [Event::Resolved(_)]));
    run.input(cpu(95.0, 6_000)).await;
    assert_eq!(run.notified().await, 1, "a new problem is a new alert");
}

/// The last check before the stop answered, so no recovery will be reported.
#[tokio::test]
async fn an_outage_that_can_no_longer_report_its_end_is_closed_quietly_at_start() {
    for target_still_checked in [true, false] {
        let agent = Agent::new().await;
        let run = agent.start_with(target_rule(0)).await;
        run.input(down(1_000)).await;
        agent.record_check("t1", 2_000, target_still_checked).await;
        if !target_still_checked {
            agent.save_targets(Vec::new()).await;
        }

        let mut run = agent.start().await;
        assert_eq!(agent.states(), [AlertState::Resolved]);
        assert_eq!(run.notified().await, 0);
        run.input(down(5_000)).await;
        assert_eq!(run.notified().await, 1);
    }
}

#[tokio::test]
async fn a_restart_keeps_the_cooldown_of_a_repeating_alert() {
    let agent = Agent::new().await;
    let now = uplink_core::time::now_unix_ms();
    let mut run = agent.start_with(target_rule(300)).await;
    run.input(slow(now - 10_000)).await;
    assert_eq!(run.notified().await, 1);

    let mut run = agent.start().await;
    run.input(slow(now)).await;
    assert_eq!(run.notified().await, 0);
    run.input(slow(now + 300_000)).await;
    assert_eq!(run.notified().await, 1);
}

#[tokio::test]
async fn an_alert_marked_for_a_quiet_end_clears_without_a_notification() {
    let agent = Agent::new().await;
    let mut run = agent.start_with(notifying(rule())).await;
    run.input(cpu(95.0, 1_000)).await;
    assert_eq!(run.notified().await, 1);
    agent
        .temp
        .store
        .writer()
        .submit(|tx| {
            tx.execute("UPDATE alerts SET clear_quietly = 1", [])
                .map(drop)
        })
        .await
        .unwrap();

    let mut run = agent.start().await;
    run.input(cpu(10.0, 5_000)).await;
    assert_eq!(run.notified().await, 0);
    assert_eq!(agent.states(), [AlertState::Resolved]);
}

#[tokio::test]
async fn deleting_disabling_or_retargeting_a_firing_rule_closes_its_alert() {
    let disabled = || Rule {
        enabled: false,
        ..notifying(rule())
    };
    let other_reading = || {
        let mut rule = notifying(rule());
        if let RuleKind::MetricThreshold { series, .. } = &mut rule.kind {
            *series = "resources.memory.used_bytes".into();
        }
        rule
    };
    for command in [
        ConfigureCommand::DeleteRule {
            rule_id: "cpu".into(),
        },
        ConfigureCommand::UpsertRule(disabled()),
        ConfigureCommand::UpsertRule(other_reading()),
    ] {
        let agent = Agent::new().await;
        let mut run = agent.start_with(notifying(rule())).await;
        run.input(cpu(95.0, 1_000)).await;
        assert_eq!(run.notified().await, 1);
        run.events();

        run.configure(command).await;
        assert_eq!(agent.states(), [AlertState::Resolved]);
        assert!(matches!(run.events()[..], [Event::Resolved(_)]));
        assert_eq!(run.notified().await, 0, "the user did this themselves");

        run.configure(ConfigureCommand::UpsertRule(notifying(rule())))
            .await;
        run.input(cpu(95.0, 2_000)).await;
        assert_eq!(run.notified().await, 1, "the restored rule alerts again");
    }

    let agent = Agent::new().await;
    let mut run = agent.start_with(target_rule(0)).await;
    run.input(down(1_000)).await;
    let mut narrowed = target_rule(0);
    if let RuleKind::Reachability { target_id, .. } = &mut narrowed.kind {
        *target_id = Some("t2".into());
    }
    let mut same_target = target_rule(0);
    if let RuleKind::Reachability { target_id, .. } = &mut same_target.kind {
        *target_id = Some("t1".into());
    }
    run.configure(ConfigureCommand::UpsertRule(same_target))
        .await;
    assert_eq!(agent.states(), [AlertState::Firing]);
    run.configure(ConfigureCommand::UpsertRule(narrowed)).await;
    assert_eq!(agent.states(), [AlertState::Resolved]);
    assert_eq!(run.notified().await, 1);
}

#[tokio::test]
async fn a_rule_removed_while_the_agent_was_stopped_leaves_no_open_alert() {
    let agent = Agent::new().await;
    let run = agent.start_with(notifying(rule())).await;
    run.input(cpu(95.0, 1_000)).await;
    agent
        .settings
        .save_typed(&AlertsHub::key(RULES), &Vec::<Rule>::new())
        .await
        .unwrap();
    let mut run = agent.start().await;
    assert_eq!(agent.states(), [AlertState::Resolved]);
    assert_eq!(run.notified().await, 0);
}

fn bandwidth(above: bool, ts_unix_ms: i64) -> AlertInput {
    AlertInput::Network(ActivityEvent::BandwidthThresholdCrossed {
        app: AppRef {
            app_identity_id: "app-1".into(),
            display_name: "Firefox".into(),
            exe_path: None,
            pid: None,
            services: vec![],
            systemd_unit: None,
            system_process: false,
        },
        direction: Direction::Outbound,
        observed_bps: 9.0,
        threshold_bps: 5,
        above,
        ts_unix_ms,
        source: ThresholdSource::Rule,
    })
}

#[tokio::test]
async fn a_restored_bandwidth_alert_clears_unless_its_app_is_reported_again() {
    let rule = || {
        notifying(Rule {
            kind: RuleKind::NetworkActivity {
                app_identity_id: Some("app-1".into()),
                kinds: vec![ActivityKind::BandwidthThresholdCrossed],
                exclude: vec![],
            },
            ..network_rule(vec![])
        })
    };
    for reported_again in [true, false] {
        let agent = Agent::new().await;
        let mut run = agent.start_with(rule()).await;
        run.input(bandwidth(true, 1_000)).await;
        assert_eq!(run.notified().await, 1);

        let mut run = agent.start().await;
        if reported_again {
            run.input(bandwidth(true, 2_000)).await;
        }
        run.hub.resolve_unconfirmed().await;
        assert_eq!(run.notified().await, usize::from(!reported_again));
        run.input(bandwidth(false, 3_000)).await;
        assert_eq!(run.notified().await, usize::from(reported_again));
        assert_eq!(agent.states(), [AlertState::Resolved]);
    }
}

#[tokio::test]
async fn a_burst_of_300_alerts_does_not_wait_for_the_flush_interval() {
    let dir = tempfile::tempdir().unwrap();
    let (store, hub) = production_batch_hub(&dir).await;
    hub.configure(ConfigureCommand::UpsertRule(installs_rule()), None)
        .await
        .unwrap();
    let burst = async {
        for n in 0..300 {
            hub.handle_input(&install(&format!("package-{n}"), 1_000 + n))
                .await;
        }
    };
    let started = std::time::Instant::now();
    let finished = tokio::time::timeout(Duration::from_secs(30), burst).await;
    let every = StoreBridge::rows(EventQuery::new(TimeRange::new(0, i64::MAX), 1_000));
    let saved = store.alerts().query_alerts(every, None).unwrap().len();
    let took = started.elapsed();
    println!("{saved} alerts saved in {took:?}");
    assert!(finished.is_ok(), "only {saved} of 300 alerts in {took:?}");
    assert_eq!(saved, 300);
}
