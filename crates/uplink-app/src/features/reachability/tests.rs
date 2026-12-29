use std::net::Ipv4Addr;

use tokio::runtime::Runtime;
use uplink_proto::reachability::{ReachabilityEvent, ReachabilityEventKind, Target, TargetState};

use super::model::incident_list::visible_incidents;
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
fn a_down_target_pulses_on_its_own_timer_only_while_the_screen_is_visible() {
    use iced::advanced::subscription::into_recipes;

    let (_rt, mut ctx, mut state) = state();
    ctx.route = crate::features::Route::Reachability;
    ctx.main_visible = true;
    ctx.clock.set_reduced(false);
    let mut down = status("a", None);
    down.state = TargetState::Down;
    let _ = state.update(Message::TargetsLoaded(Ok(vec![down])), &mut ctx);
    assert_eq!(state.tabs.selected(), STATUS_TAB);
    assert!(state.has_down_target());
    assert!(
        !state.needs_frames(&ctx.clock),
        "the pulse must not hold the shell frame stream"
    );
    let pulsing = into_recipes(state.subscription(&ctx)).len();

    ctx.main_visible = false;
    assert_eq!(
        into_recipes(state.subscription(&ctx)).len(),
        pulsing - 1,
        "a hidden window drops the pulse timer"
    );
    assert!(!state.wants_frames(&ctx));
}

fn hop_failure_record(ts: i64) -> ReachabilityEventRecord {
    ReachabilityEventRecord {
        event: ReachabilityEvent::HopFailure {
            target_id: "a".into(),
            hop: uplink_proto::reachability::HopRef {
                ttl: 1,
                address: ip(1),
                enrichment: None,
            },
            consecutive_failures: 3,
            ts_unix_ms: ts,
        },
        summary: "hop 1 failing".into(),
    }
}

fn down_state(state_of: TargetState) -> Vec<TargetStatus> {
    let seeded = run_for("a", 1, vec![hop(1, ip(1), 0.0, Some(2.0))]);
    vec![TargetStatus {
        state: state_of,
        ..status("a", Some(seeded))
    }]
}

#[test]
fn a_blamed_hop_from_the_incident_context_is_highlighted_while_the_target_is_down() {
    let (_rt, mut ctx, mut state) = state();
    let _ = state.update(
        Message::TargetsLoaded(Ok(down_state(TargetState::Down))),
        &mut ctx,
    );
    let _ = state.update(
        Message::ContextLoaded("a".into(), Ok(vec![hop_failure_record(5)])),
        &mut ctx,
    );
    assert!(state.hop_rows[0].blamed);
    assert!(state.path_graph.layout().nodes.iter().any(|n| n.blamed));
}

#[test]
fn a_blame_is_not_shown_for_a_target_that_is_up() {
    let (_rt, mut ctx, mut state) = state();
    let _ = state.update(
        Message::TargetsLoaded(Ok(down_state(TargetState::Up))),
        &mut ctx,
    );
    let _ = state.update(
        Message::ContextLoaded("a".into(), Ok(vec![hop_failure_record(5)])),
        &mut ctx,
    );
    assert!(!state.hop_rows[0].blamed);
}

#[test]
fn a_live_recovery_clears_the_blame_from_the_table_and_the_graph() {
    let (_rt, mut ctx, mut state) = state();
    let _ = state.update(
        Message::TargetsLoaded(Ok(down_state(TargetState::Down))),
        &mut ctx,
    );
    let _ = state.update(
        Message::ContextLoaded("a".into(), Ok(vec![hop_failure_record(5)])),
        &mut ctx,
    );
    assert!(state.hop_rows[0].blamed);
    let recovered = ReachabilityEventRecord {
        event: ReachabilityEvent::EndpointRecovered {
            target_id: "a".into(),
            down_for_ms: 10,
            ts_unix_ms: 9,
        },
        summary: "recovered".into(),
    };
    let _ = state.on_incident(&recovered, &mut ctx);
    assert!(!state.hop_rows[0].blamed);
    assert!(!state.path_graph.layout().nodes.iter().any(|n| n.blamed));
}

#[test]
fn reloading_the_target_as_up_clears_the_blame() {
    let (_rt, mut ctx, mut state) = state();
    let _ = state.update(
        Message::TargetsLoaded(Ok(down_state(TargetState::Down))),
        &mut ctx,
    );
    let _ = state.update(
        Message::ContextLoaded("a".into(), Ok(vec![hop_failure_record(5)])),
        &mut ctx,
    );
    assert!(state.hop_rows[0].blamed);
    let _ = state.update(
        Message::TargetsLoaded(Ok(down_state(TargetState::Up))),
        &mut ctx,
    );
    assert!(!state.hop_rows[0].blamed);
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

fn endpoint_down_record(target: &str, ts: i64) -> ReachabilityEventRecord {
    ReachabilityEventRecord {
        event: ReachabilityEvent::EndpointDown {
            target_id: target.into(),
            consecutive_failures: 3,
            blamed_hop: None,
            ts_unix_ms: ts,
        },
        summary: "went down".into(),
    }
}

#[test]
fn an_incident_in_the_loaded_feed_opens_without_a_fetch() {
    let (_rt, mut ctx, mut state) = state();
    state
        .incidents
        .set_history(vec![endpoint_down_record("a", 5)]);
    let key = EventKey::of(&endpoint_down_record("a", 5));
    let _ = state.update(Message::OpenIncident(key), &mut ctx);
    assert_eq!(state.tabs.selected(), INCIDENTS_TAB);
    let detail = state.incident_detail.as_ref().expect("dialog open");
    assert!(detail.found_record().is_some());
    assert!(
        detail.analysis().is_loading(),
        "evidence is requested for an outage"
    );
}

#[test]
fn an_incident_missing_from_the_feed_is_fetched_and_a_stale_reply_dropped() {
    let (_rt, mut ctx, mut state) = state();
    let key = EventKey::of(&endpoint_down_record("a", 5));
    let _ = state.update(Message::OpenIncident(key.clone()), &mut ctx);
    assert_eq!(state.tabs.selected(), INCIDENTS_TAB);
    assert!(state
        .incident_detail
        .as_ref()
        .unwrap()
        .record()
        .is_loading());

    let other = EventKey::of(&endpoint_down_record("a", 9));
    let _ = state.update(
        Message::IncidentLoaded(other, Ok(vec![endpoint_down_record("a", 9)])),
        &mut ctx,
    );
    assert!(state
        .incident_detail
        .as_ref()
        .unwrap()
        .record()
        .is_loading());

    let _ = state.update(
        Message::IncidentLoaded(key, Ok(vec![endpoint_down_record("a", 5)])),
        &mut ctx,
    );
    assert!(state
        .incident_detail
        .as_ref()
        .unwrap()
        .found_record()
        .is_some());
}

#[test]
fn an_incident_the_agent_no_longer_stores_says_so_instead_of_staying_empty() {
    let (_rt, mut ctx, mut state) = state();
    let key = EventKey::of(&endpoint_down_record("a", 5));
    let _ = state.update(Message::OpenIncident(key.clone()), &mut ctx);
    let _ = state.update(Message::IncidentLoaded(key, Ok(Vec::new())), &mut ctx);
    let detail = state.incident_detail.as_ref().unwrap();
    assert_eq!(detail.record(), &Loadable::Ready(None));
    let _ = state.update(Message::ShowIncidentList, &mut ctx);
    assert!(state.incident_detail.is_none());
}

#[test]
fn escape_closes_the_incident_and_hop_dialogs() {
    let (_rt, mut ctx, mut state) = state();
    let _ = state.update(
        Message::TargetsLoaded(Ok(vec![status("a", None)])),
        &mut ctx,
    );
    let key = EventKey::of(&endpoint_down_record("a", 5));
    let _ = state.update(Message::OpenIncident(key), &mut ctx);
    let _ = state.update(Message::Escape, &mut ctx);
    assert!(state.incident_detail.is_none());

    let _ = state.update(Message::OpenHop(1, ip(1)), &mut ctx);
    assert!(state.hop_detail.is_some());
    let _ = state.update(Message::Escape, &mut ctx);
    assert!(state.hop_detail.is_none());
}

#[test]
fn escape_is_listened_for_while_any_dialog_is_open() {
    let (_rt, mut ctx, mut state) = state();
    let _ = state.update(
        Message::TargetsLoaded(Ok(vec![status("a", None)])),
        &mut ctx,
    );
    assert!(!state.listens_for_escape());
    let _ = state.update(Message::OpenHop(1, ip(1)), &mut ctx);
    assert!(state.listens_for_escape());
    let _ = state.update(Message::Escape, &mut ctx);
    let key = EventKey::of(&endpoint_down_record("a", 5));
    let _ = state.update(Message::OpenIncident(key), &mut ctx);
    assert!(state.listens_for_escape());
    let _ = state.update(Message::Escape, &mut ctx);
    assert!(!state.listens_for_escape());
}

#[test]
fn the_hop_dialog_opens_for_the_selected_target_and_drops_stale_replies() {
    let (_rt, mut ctx, mut state) = state();
    let seeded = run_for("a", 1, vec![hop(1, ip(1), 0.0, Some(2.0))]);
    let _ = state.update(
        Message::TargetsLoaded(Ok(vec![status("a", Some(seeded)), status("b", None)])),
        &mut ctx,
    );
    let _ = state.update(Message::OpenHop(1, ip(1)), &mut ctx);
    let detail = state.hop_detail.as_ref().expect("dialog open");
    assert!(detail.stats().is_some());
    assert!(detail.history().is_loading());

    let stale = model::hop_detail::HopKey {
        target_id: "b".into(),
        ttl: 1,
        address: ip(1),
    };
    let _ = state.update(Message::HopHistoryLoaded(stale, Ok(Vec::new())), &mut ctx);
    assert!(state.hop_detail.as_ref().unwrap().history().is_loading());
    let own = state.hop_detail.as_ref().unwrap().key().clone();
    let _ = state.update(
        Message::HopHistoryLoaded(own, Err(Failure::Denied)),
        &mut ctx,
    );
    assert!(
        state
            .hop_detail
            .as_ref()
            .unwrap()
            .history()
            .problem()
            .is_some(),
        "a refused read is shown, not hidden"
    );
}

#[test]
fn switching_target_closes_the_hop_dialog() {
    let (_rt, mut ctx, mut state) = state();
    let _ = state.update(
        Message::TargetsLoaded(Ok(vec![status("a", None), status("b", None)])),
        &mut ctx,
    );
    let _ = state.update(Message::OpenHop(1, ip(1)), &mut ctx);
    assert!(state.hop_detail.is_some());
    let _ = state.update(Message::Select("b".into()), &mut ctx);
    assert!(state.hop_detail.is_none());
}

#[test]
fn opening_an_incident_from_the_hop_history_replaces_the_hop_dialog() {
    let (_rt, mut ctx, mut state) = state();
    let _ = state.update(
        Message::TargetsLoaded(Ok(vec![status("a", None)])),
        &mut ctx,
    );
    let _ = state.update(Message::OpenHop(1, ip(1)), &mut ctx);
    let key = EventKey::of(&endpoint_down_record("a", 5));
    let _ = state.update(Message::OpenIncident(key), &mut ctx);
    assert!(state.hop_detail.is_none());
    assert!(state.incident_detail.is_some());
}

#[test]
fn a_hop_dialog_opened_before_the_incident_records_arrive_adopts_the_incident() {
    let (_rt, mut ctx, mut state) = state();
    let _ = state.update(
        Message::TargetsLoaded(Ok(down_state(TargetState::Down))),
        &mut ctx,
    );
    let _ = state.update(Message::OpenHop(1, ip(1)), &mut ctx);
    assert!(state.hop_detail.as_ref().unwrap().incident().is_none());
    let _ = state.update(
        Message::ContextLoaded("a".into(), Ok(vec![hop_failure_record(10)])),
        &mut ctx,
    );
    let detail = state.hop_detail.as_ref().unwrap();
    assert!(detail.incident().is_some());
    assert!(detail.analysis().is_loading());
}

fn two_hop_state() -> (Runtime, AppCtx, State) {
    let (rt, mut ctx, mut state) = state();
    let seeded = run_for(
        "a",
        1,
        vec![hop(2, ip(2), 0.0, Some(4.0)), hop(1, ip(1), 0.0, Some(2.0))],
    );
    let _ = state.update(
        Message::TargetsLoaded(Ok(vec![status("a", Some(seeded))])),
        &mut ctx,
    );
    (rt, ctx, state)
}

#[test]
fn activating_a_hop_row_opens_the_hop_dialog() {
    let (_rt, mut ctx, mut state) = two_hop_state();
    let _ = state.update(Message::HopTable(TableMessage::Activate(1)), &mut ctx);
    let detail = state.hop_detail.as_ref().expect("dialog open");
    assert_eq!(detail.key().ttl, 2);
    assert_eq!(detail.key().address, ip(2));
    assert_eq!(state.selected_hop_ttl(), Some(2));
}

#[test]
fn enter_on_the_selected_row_opens_the_hop_dialog_and_arrows_only_select() {
    let (_rt, mut ctx, mut state) = two_hop_state();
    let _ = state.update(Message::HopTableKey(TableKey::Down), &mut ctx);
    assert_eq!(state.selected_hop_ttl(), Some(1));
    assert!(state.hop_detail.is_none());
    let _ = state.update(Message::HopTableKey(TableKey::Enter), &mut ctx);
    assert_eq!(state.hop_detail.as_ref().unwrap().key().ttl, 1);
}

#[test]
fn a_graph_click_selects_the_matching_table_row() {
    let (_rt, mut ctx, mut state) = two_hop_state();
    let _ = state.update(Message::OpenHop(2, ip(2)), &mut ctx);
    assert_eq!(state.selected_hop_ttl(), Some(2));
    assert_eq!(state.hop_table.selected(), Some(1));
}

#[test]
fn a_graph_menu_request_selects_the_hop_and_queues_an_entity_menu() {
    let (_rt, mut ctx, mut state) = two_hop_state();
    let _ = state.update(
        Message::HopMenu(2, ip(2), iced::Point::new(10.0, 20.0)),
        &mut ctx,
    );
    assert_eq!(state.selected_hop_ttl(), Some(2));
    let request = ctx.take_entity_menu_request().expect("menu requested");
    assert!(matches!(
        request.entity,
        Some(crate::shell::entity_menu::EntityRef::Hop { ttl: 2, .. })
    ));
}

#[test]
fn a_table_context_request_queues_the_menu_of_that_row() {
    let (_rt, mut ctx, mut state) = two_hop_state();
    let trigger = crate::kit::context_area::ContextTrigger::Pointer(iced::Point::new(1.0, 2.0));
    let _ = state.update(
        Message::HopTable(TableMessage::Context { row: 0, trigger }),
        &mut ctx,
    );
    let request = ctx.take_entity_menu_request().expect("menu requested");
    assert!(matches!(
        request.entity,
        Some(crate::shell::entity_menu::EntityRef::Hop { ttl: 1, .. })
    ));
    assert_eq!(state.selected_hop_ttl(), Some(1));
}

#[test]
fn the_hop_history_shortcut_narrows_the_history_charts_to_that_hop() {
    let (_rt, mut ctx, mut state) = two_hop_state();
    let _ = state.update(Message::ShowHopHistory(2, ip(2)), &mut ctx);
    assert_eq!(state.tabs.selected(), HISTORY_TAB);
    assert_eq!(
        state.history_hop,
        Some(HopChoice {
            ttl: 2,
            address: ip(2)
        })
    );
}

#[test]
fn the_hop_table_takes_keys_only_on_the_path_tab_without_a_dialog() {
    let (_rt, mut ctx, mut state) = two_hop_state();
    assert!(!state.hop_table_has_keyboard());
    let _ = state.update(Message::Tab(PATH_TAB), &mut ctx);
    assert!(state.hop_table_has_keyboard());
    let _ = state.update(Message::OpenHop(1, ip(1)), &mut ctx);
    assert!(!state.hop_table_has_keyboard());
}

fn incident_records() -> Vec<ReachabilityEventRecord> {
    vec![
        ReachabilityEventRecord {
            event: ReachabilityEvent::EndpointRecovered {
                target_id: "a".into(),
                down_for_ms: 60_000,
                ts_unix_ms: 9_000,
            },
            summary: "a recovered".into(),
        },
        endpoint_down_record("a", 5_000),
    ]
}

#[test]
fn the_incident_filters_narrow_the_list_and_a_target_change_reloads_the_feed() {
    let (_rt, mut ctx, mut state) = state();
    let range = state.incidents_range;
    let _ = state.update(
        Message::IncidentsLoaded(range, Ok(incident_records())),
        &mut ctx,
    );
    let shown =
        |state: &State| visible_incidents(state.incidents.records(), &state.incident_filter).len();
    assert_eq!(shown(&state), 1, "recoveries start hidden");
    let _ = state.update(
        Message::IncidentScopeChanged(IncidentScope::WithRecoveries),
        &mut ctx,
    );
    assert_eq!(shown(&state), 2);
    let _ = state.update(
        Message::ToggleIncidentKind(ReachabilityEventKind::EndpointRecovered),
        &mut ctx,
    );
    assert_eq!(shown(&state), 1);

    let _ = state.update(Message::IncidentTarget(Some("a".into())), &mut ctx);
    assert_eq!(state.incidents.target(), Some("a"));
    assert!(
        state.incidents.records().is_empty(),
        "a new query starts empty"
    );
    let _ = state.update(Message::Tab(STATUS_TAB), &mut ctx);
    assert_eq!(state.incident_target, None);
    assert_eq!(state.incident_filter, IncidentFilter::default());
}

#[test]
fn a_failed_report_save_offers_a_retry_in_the_same_format() {
    let (_rt, mut ctx, mut state) = state();
    let key = EventKey::of(&endpoint_down_record("a", 5));
    state.report_busy = Some((key.clone(), ReportFormat::Pdf));
    let _ = state.update(
        Message::ReportSaved(key.clone(), Ok(ExportOutcome::Failed("disk full".into()))),
        &mut ctx,
    );
    assert_eq!(state.report_retry.get(&key), Some(&ReportFormat::Pdf));
    assert!(state.report_errors.contains_key(&key));

    state.report_busy = Some((key.clone(), ReportFormat::Pdf));
    let _ = state.update(
        Message::ReportSaved(key.clone(), Ok(ExportOutcome::Saved("/tmp/r.pdf".into()))),
        &mut ctx,
    );
    assert!(state.report_retry.is_empty());
    assert!(state.saved_reports.contains_key(&key));
}

#[test]
fn an_incident_menu_request_carries_the_summary_and_target_name() {
    let (_rt, mut ctx, mut state) = state();
    let range = state.incidents_range;
    let _ = state.update(
        Message::IncidentsLoaded(range, Ok(incident_records())),
        &mut ctx,
    );
    let key = EventKey::of(&endpoint_down_record("a", 5_000));
    let trigger = crate::kit::context_area::ContextTrigger::Pointer(iced::Point::new(1.0, 2.0));
    let _ = state.update(Message::IncidentMenu(key.clone(), trigger), &mut ctx);
    let request = ctx.take_entity_menu_request().expect("menu requested");
    match request.entity {
        Some(crate::shell::entity_menu::EntityRef::Incident { link, summary, .. }) => {
            assert_eq!(link, key);
            assert!(!summary.is_empty());
        }
        other => panic!("unexpected entity {other:?}"),
    }
}

#[test]
fn showing_a_target_path_selects_it_and_opens_the_path_tab() {
    let (_rt, mut ctx, mut state) = state();
    let _ = state.update(
        Message::TargetsLoaded(Ok(vec![status("a", None), status("b", None)])),
        &mut ctx,
    );
    let _ = state.update(Message::ShowTargetPath("b".into()), &mut ctx);
    assert_eq!(state.selected.as_deref(), Some("b"));
    assert_eq!(state.tabs.selected(), PATH_TAB);
}

#[test]
fn a_deep_link_waits_for_the_incidents_then_opens_the_first_one() {
    use crate::shell::selection::Selection;
    let (_rt, mut ctx, mut state) = state();
    let _ = state.update(Message::Tab(INCIDENTS_TAB), &mut ctx);
    let selection = Selection::parse("open=first");
    assert!(!state.apply_selection(&selection, &mut ctx).done);
    assert!(state.incident_detail.is_none());

    let range = state.incidents_range;
    let _ = state.update(
        Message::IncidentsLoaded(range, Ok(incident_records())),
        &mut ctx,
    );
    assert!(state.apply_selection(&selection, &mut ctx).done);
    let detail = state.incident_detail.as_ref().expect("incident dialog");
    assert_eq!(detail.key().target_id, "a");
    assert_eq!(detail.key().ts_unix_ms, 5_000);
}

#[test]
fn a_deep_link_picks_the_named_target_and_opens_its_hop_once_the_path_loaded() {
    use crate::shell::selection::Selection;
    let (_rt, mut ctx, mut state) = state();
    let named = |id: &str, name: &str| {
        let mut status = status(id, None);
        status.target.name = name.into();
        status
    };
    let _ = state.update(Message::Tab(PATH_TAB), &mut ctx);
    let selection = Selection::parse("target=Branch office VPN&hop=2");
    assert!(!state.apply_selection(&selection, &mut ctx).done);

    let _ = state.update(
        Message::TargetsLoaded(Ok(vec![
            named("a", "Home"),
            named("b", "Branch office VPN"),
        ])),
        &mut ctx,
    );
    let waiting = state.apply_selection(&selection, &mut ctx);
    assert!(!waiting.done, "the hops of the target have not arrived");
    assert_eq!(state.selected.as_deref(), Some("b"));
    assert!(state.hop_detail.is_none());

    let rolling = vec![
        hop(1, ip(1), 0.0, Some(2.0)),
        hop(2, ip(2), 60.0, Some(9.0)),
    ];
    let _ = state.update(
        Message::RollingHopsLoaded("b".into(), Ok(rolling)),
        &mut ctx,
    );
    assert!(state.apply_selection(&selection, &mut ctx).done);
    let detail = state.hop_detail.as_ref().expect("hop dialog");
    assert_eq!(detail.key().ttl, 2);
    assert_eq!(detail.key().target_id, "b");
}

#[test]
fn a_lagged_subscription_reloads_the_shown_screen_and_not_a_hidden_one() {
    let (_rt, mut ctx, mut state) = state();
    ctx.route = crate::features::Route::Reachability;
    state.visible = true;
    ctx.main_visible = false;
    assert_eq!(state.on_pillar(PillarEvent::resync(), &mut ctx).units(), 0);
    ctx.main_visible = true;
    assert!(state.on_pillar(PillarEvent::resync(), &mut ctx).units() > 0);
}

#[test]
fn the_shown_screen_is_read_again_when_it_is_told_twice_that_it_is_shown() {
    let (_rt, mut ctx, mut state) = state();
    let first = state.on_activity(true, true, &mut ctx).units();
    assert!(first > 0);
    let _ = state.update(Message::TargetsLoaded(Ok(Vec::new())), &mut ctx);
    assert_eq!(state.on_activity(true, true, &mut ctx).units(), first);
}
