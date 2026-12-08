use std::net::Ipv4Addr;

use tokio::runtime::Runtime;
use uplink_proto::reachability::{ReachabilityEvent, Target, TargetState};

use super::model::runs_history::test_support::{hop, run};
use super::*;
fn state() -> (Runtime, AppCtx, State) {
    let runtime = Runtime::new().expect("runtime");
    let ctx = AppCtx::detached(runtime.handle().clone());
    let state = State::new(&ctx);
    (runtime, ctx, state)
}

fn status(id: &str, run: Option<ProbeRun>) -> TargetStatus {
    TargetStatus {
        target: Target::new(id, "1.1.1.1"),
        state: TargetState::Up,
        consecutive_failures: 0,
        last_run: run,
    }
}

fn ip(last: u8) -> Option<IpAddr> {
    Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, last)))
}

fn run_for(id: &str, started: i64, hops: Vec<HopStat>) -> ProbeRun {
    ProbeRun {
        target_id: id.into(),
        ..run(started, 0.0, hops)
    }
}

#[test]
fn the_first_target_is_selected_and_its_last_run_seeds_the_path() {
    let (_rt, mut ctx, mut state) = state();
    let seeded = run_for("a", 1, vec![hop(1, ip(1), 0.0, Some(2.0))]);
    let _ = state.update(
        Message::TargetsLoaded(Ok(vec![status("a", Some(seeded)), status("b", None)])),
        &mut ctx,
    );
    assert_eq!(state.selected.as_deref(), Some("a"));
    assert_eq!(state.hop_rows.len(), 1);
    assert_eq!(state.path_graph.layout().nodes.len(), 2);
    assert_eq!(state.hop_choices.len(), 1);
}

#[test]
fn rolling_hops_replace_the_seed_and_stale_replies_are_dropped() {
    let (_rt, mut ctx, mut state) = state();
    let seeded = run_for("a", 1, vec![hop(1, ip(1), 0.0, Some(2.0))]);
    let _ = state.update(
        Message::TargetsLoaded(Ok(vec![status("a", Some(seeded)), status("b", None)])),
        &mut ctx,
    );
    let rolling = vec![
        hop(1, ip(1), 0.0, Some(2.0)),
        hop(2, ip(2), 60.0, Some(9.0)),
    ];
    let _ = state.update(
        Message::RollingHopsLoaded("b".into(), Ok(rolling.clone())),
        &mut ctx,
    );
    assert_eq!(
        state.hop_rows.len(),
        1,
        "a reply for another target is ignored"
    );
    let _ = state.update(
        Message::RollingHopsLoaded("a".into(), Ok(rolling)),
        &mut ctx,
    );
    assert_eq!(state.hop_rows.len(), 2);
    assert!(state.path_graph.has_danger_edges());
}

#[test]
fn a_lossy_path_holds_app_frames_only_while_its_layout_eases() {
    let (_rt, mut ctx, mut state) = state();
    let _ = state.update(Message::Tab(PATH_TAB), &mut ctx);
    let seeded = run_for("a", 1, vec![hop(1, ip(1), 0.0, Some(2.0))]);
    let _ = state.update(
        Message::TargetsLoaded(Ok(vec![status("a", Some(seeded))])),
        &mut ctx,
    );
    let start = ctx.clock.now();
    for minute in 0..60u64 {
        // A rate-limiting transit hop whose rolling loss wobbles above half.
        let lossy = vec![
            hop(1, ip(1), 0.0, Some(2.0)),
            hop(2, ip(2), 55.0 + (minute % 7) as f64, Some(9.0)),
        ];
        let now = start + std::time::Duration::from_secs(minute * 60);
        ctx.clock.tick(now);
        let _ = state.update(Message::RollingHopsLoaded("a".into(), Ok(lossy)), &mut ctx);
        assert!(state.path_graph.has_danger_edges());
        let settled =
            crate::motion::MotionClock::new(now + std::time::Duration::from_secs(2), false);
        assert!(
            !state.needs_frames(&settled),
            "minute {minute}: a settled danger pulse must not keep app frames running"
        );
    }
}

#[test]
fn a_blamed_hop_from_the_incident_context_is_highlighted() {
    let (_rt, mut ctx, mut state) = state();
    let seeded = run_for("a", 1, vec![hop(1, ip(1), 0.0, Some(2.0))]);
    let _ = state.update(
        Message::TargetsLoaded(Ok(vec![status("a", Some(seeded))])),
        &mut ctx,
    );
    let record = ReachabilityEventRecord {
        event: ReachabilityEvent::HopFailure {
            target_id: "a".into(),
            hop: uplink_proto::reachability::HopRef {
                ttl: 1,
                address: ip(1),
                enrichment: None,
            },
            consecutive_failures: 3,
            ts_unix_ms: 5,
        },
        summary: "hop 1 failing".into(),
    };
    let _ = state.update(
        Message::ContextLoaded("a".into(), Ok(vec![record])),
        &mut ctx,
    );
    assert!(state.hop_rows[0].blamed);
}

#[test]
fn a_new_target_editor_saves_and_closes() {
    let (_rt, mut ctx, mut state) = state();
    let _ = state.update(Message::AddTarget, &mut ctx);
    let _ = state.update(Message::Editor(TargetEdit::Name("CF".into())), &mut ctx);
    let _ = state.update(
        Message::Editor(TargetEdit::Host("1.1.1.1".into())),
        &mut ctx,
    );
    let _ = state.update(Message::SaveTarget, &mut ctx);
    assert!(state.editor.as_ref().unwrap().is_saving());
    let _ = state.update(Message::Escape, &mut ctx);
    assert!(state.editor.is_some(), "a saving editor ignores Escape");
    let _ = state.update(Message::TargetSaved(Ok(())), &mut ctx);
    assert!(state.editor.is_none());
}

#[test]
fn a_refused_save_keeps_the_editor_with_the_agent_message() {
    let (_rt, mut ctx, mut state) = state();
    let _ = state.update(Message::AddTarget, &mut ctx);
    let _ = state.update(
        Message::TargetSaved(Err(Failure::rejected(
            "BadRequest",
            "ping_count 500 is out of range 1..=60",
        ))),
        &mut ctx,
    );
    let editor = state.editor.as_ref().expect("stays open");
    assert!(editor.error().is_some());
    assert!(!editor.is_saving());
    let toast = ctx.toasts.options().last().expect("error toast queued");
    assert_eq!(toast.kind, crate::kit::toast::ToastKind::Error);
    assert_eq!(toast.duration, Some(std::time::Duration::from_secs(10)));
}

#[test]
fn saving_an_invalid_form_keeps_the_editor_open_and_idle() {
    let (_rt, mut ctx, mut state) = state();
    let _ = state.update(Message::AddTarget, &mut ctx);
    let _ = state.update(Message::SaveTarget, &mut ctx);
    let editor = state.editor.as_ref().expect("stays open");
    assert!(!editor.is_saving());
    assert!(editor
        .footer_message(state.probe_modes(), state.configured_count())
        .is_some());
}

#[test]
fn a_live_run_updates_the_status_card_and_the_selected_path() {
    let (_rt, mut ctx, mut state) = state();
    let _ = state.update(
        Message::TargetsLoaded(Ok(vec![status("a", None)])),
        &mut ctx,
    );
    assert!(state.hop_rows.is_empty());
    let live = run_for("a", 10, vec![hop(1, ip(1), 0.0, Some(2.0))]);
    let _ = state.on_run(live, &mut ctx);
    assert_eq!(state.hop_rows.len(), 1);
    assert!(state.target("a").unwrap().last_run.is_some());
}

#[test]
fn stale_history_replies_are_dropped() {
    let (_rt, mut ctx, mut state) = state();
    let _ = state.update(
        Message::TargetsLoaded(Ok(vec![status("a", None)])),
        &mut ctx,
    );
    let stale = HistoryQueryKey {
        target_id: "a".into(),
        range: TimeRangePreset::SevenDays,
    };
    let _ = state.update(Message::LatencyLoaded(stale, Ok(vec![])), &mut ctx);
    assert!(matches!(state.latency, Loadable::Idle));
    let current = state.history_key().unwrap();
    let _ = state.update(Message::LatencyLoaded(current, Ok(vec![])), &mut ctx);
    assert!(matches!(state.latency, Loadable::Ready(_)));
}

#[test]
fn a_report_failure_is_shown_next_to_its_row() {
    let (_rt, mut ctx, mut state) = state();
    let key = EventKey {
        kind: uplink_proto::reachability::ReachabilityEventKind::EndpointDown,
        target_id: "a".into(),
        ts_unix_ms: 1,
    };
    state.report_busy = Some((key.clone(), ReportFormat::Pdf));
    let _ = state.update(
        Message::ReportSaved(key.clone(), Err(Failure::NotConnected)),
        &mut ctx,
    );
    assert!(state.report_busy.is_none());
    assert_eq!(
        state.report_errors.get(&key).map(String::as_str),
        Some(Failure::NotConnected.message().as_str())
    );
}

#[test]
fn the_filter_narrows_targets_by_name_or_host_and_resets_on_tab_change() {
    let (_rt, mut ctx, mut state) = state();
    let mut web = status("web", None);
    web.target.name = "Web server".into();
    web.target.host = "10.0.0.5".into();
    let mut dns = status("dns", None);
    dns.target.name = "Resolver".into();
    dns.target.host = "1.1.1.1".into();
    let _ = state.update(Message::TargetsLoaded(Ok(vec![web, dns])), &mut ctx);
    assert_eq!(state.filtered_targets().len(), 2);

    let _ = state.update(Message::Filter("web 10.0".into()), &mut ctx);
    let shown = state.filtered_targets();
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].target.id, "web");

    let _ = state.update(Message::Filter("nothing".into()), &mut ctx);
    assert!(state.filtered_targets().is_empty());

    let _ = state.update(Message::Tab(1), &mut ctx);
    assert!(state.filter.is_empty());
    assert_eq!(state.filtered_targets().len(), 2);
}

#[test]
fn a_press_selects_and_a_double_click_opens_the_editor_for_that_target() {
    let (_rt, mut ctx, mut state) = state();
    let _ = state.update(
        Message::TargetsLoaded(Ok(vec![status("a", None), status("b", None)])),
        &mut ctx,
    );
    let _ = state.update(view::status::press_message("b"), &mut ctx);
    assert_eq!(state.selected.as_deref(), Some("b"));
    assert!(state.editor.is_none());

    let _ = state.update(view::status::double_click_message("b"), &mut ctx);
    assert!(state.editor.is_some());
}

mod status_detail_tests {
    use time::UtcOffset;
    use uplink_proto::reachability::{ProbeFailure, ProbeRun, TargetState};

    use super::super::model::runs_history::test_support::run;
    use super::super::model::status_detail::status_detail;
    use super::status;

    fn degraded(run: Option<ProbeRun>) -> uplink_proto::reachability::TargetStatus {
        let mut s = status("a", run);
        s.state = TargetState::Degraded;
        s
    }

    #[test]
    fn no_runs_yet() {
        assert_eq!(
            status_detail(&status("a", None), UtcOffset::UTC),
            "No runs yet"
        );
    }

    #[test]
    fn loss_over_threshold_is_named_with_the_limit() {
        let mut s = degraded(Some(run(0, 12.0, vec![])));
        s.target.thresholds.loss_pct = Some(5.0);
        let text = status_detail(&s, UtcOffset::UTC);
        assert!(
            text.starts_with("Degraded: packet loss 12% (threshold 5%)"),
            "{text}"
        );
        s.target.thresholds.loss_pct = Some(20.0);
        assert!(!status_detail(&s, UtcOffset::UTC).contains("packet loss"));
    }

    #[test]
    fn latency_over_threshold_is_named_with_the_limit() {
        let mut r = run(0, 0.0, vec![]);
        r.ping.rtt_avg_ms = Some(240.0);
        let mut s = degraded(Some(r));
        s.target.thresholds.latency_ms = Some(150.0);
        let text = status_detail(&s, UtcOffset::UTC);
        assert!(text.contains("latency 240 ms (threshold 150 ms)"), "{text}");
        s.target.thresholds.latency_ms = Some(300.0);
        assert!(!status_detail(&s, UtcOffset::UTC).contains("latency 240"));
    }

    #[test]
    fn consecutive_failures_and_the_failed_run_message() {
        let mut r = run(0, 100.0, vec![]);
        r.failure = Some(ProbeFailure {
            kind: uplink_proto::reachability::ProbeFailureKind::Timeout,
            message: "timed out".into(),
        });
        let mut s = status("a", Some(r));
        s.state = TargetState::Down;
        s.consecutive_failures = 3;
        let text = status_detail(&s, UtcOffset::UTC);
        assert!(
            text.contains("3 consecutive failures (down at 3)"),
            "{text}"
        );
        assert!(text.contains("last check failed: timed out"), "{text}");
    }
}

#[test]
fn opening_the_route_history_starts_loading_and_a_stale_reply_is_ignored() {
    let (_rt, mut ctx, mut state) = state();
    let _ = state.update(
        Message::TargetsLoaded(Ok(vec![status("a", None), status("b", None)])),
        &mut ctx,
    );
    let _ = state.update(Message::OpenPathHistory, &mut ctx);
    assert!(state.path_history.is_open());
    assert!(state.path_history.changes().is_loading());

    let _ = state.update(
        Message::PathHistoryLoaded("b".into(), Ok(Vec::new())),
        &mut ctx,
    );
    assert!(
        state.path_history.changes().is_loading(),
        "a reply for another target is ignored"
    );
    let _ = state.update(
        Message::PathHistoryLoaded("a".into(), Ok(Vec::new())),
        &mut ctx,
    );
    assert_eq!(state.path_history.changes().ready().map(Vec::len), Some(0));
}

#[test]
fn escape_and_switching_target_close_the_route_history() {
    let (_rt, mut ctx, mut state) = state();
    let _ = state.update(
        Message::TargetsLoaded(Ok(vec![status("a", None), status("b", None)])),
        &mut ctx,
    );
    let _ = state.update(Message::OpenPathHistory, &mut ctx);
    let _ = state.update(Message::Escape, &mut ctx);
    assert!(!state.path_history.is_open());

    let _ = state.update(Message::OpenPathHistory, &mut ctx);
    let _ = state.update(Message::Select("b".into()), &mut ctx);
    assert!(!state.path_history.is_open());
}
