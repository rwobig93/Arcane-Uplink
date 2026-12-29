use super::*;
use tokio::runtime::Runtime;

fn state() -> (Runtime, AppCtx, State) {
    let runtime = Runtime::new().expect("runtime");
    let ctx = AppCtx::detached(runtime.handle().clone());
    let state = State::new(&ctx);
    (runtime, ctx, state)
}

#[test]
fn the_screen_starts_loading_on_the_active_tab() {
    let (_runtime, _ctx, state) = state();
    assert_eq!(state.availability, Availability::Loading);
    assert_eq!(state.tabs.selected(), ACTIVE_TAB);
    assert_eq!(state.alert_list(), Some(AlertList::Active));
    assert_eq!(state.tab_items.len(), 5);
}

#[test]
fn the_active_label_carries_the_count_and_each_tab_maps_to_its_list() {
    let (_runtime, mut ctx, mut state) = state();
    load_both(&mut state, &mut ctx);
    assert_eq!(state.tab_items[ACTIVE_TAB], TabItem::new("Active (3)"));
    assert_eq!(state.tab_items[HISTORY_TAB], TabItem::new("History"));
    let _ = state.update(Message::Tab(HISTORY_TAB), &mut ctx);
    assert_eq!(state.alert_list(), Some(AlertList::History));
    let _ = state.update(Message::Tab(CHANNELS_TAB), &mut ctx);
    assert_eq!(state.alert_list(), None);
}

#[test]
fn show_primary_returns_to_the_active_tab() {
    let (_runtime, mut ctx, mut state) = state();
    load_both(&mut state, &mut ctx);
    let _ = state.update(Message::Tab(HISTORY_TAB), &mut ctx);
    let _ = state.update(Message::ShowPrimary, &mut ctx);
    assert_eq!(state.tabs.selected(), ACTIVE_TAB);
    assert_eq!(state.alert_list(), Some(AlertList::Active));
}

#[test]
fn opening_the_rules_tab_reloads_rule_activity_and_others_do_not() {
    let (_runtime, mut ctx, mut state) = state();
    assert_eq!(state.update(Message::Tab(RULES_TAB), &mut ctx).units(), 1);
    assert_eq!(state.update(Message::Tab(HISTORY_TAB), &mut ctx).units(), 0);
}

#[test]
fn only_metric_rules_that_never_matched_get_the_no_data_badge() {
    use uplink_proto::alerts::{Comparison, Severity};

    let (_runtime, mut ctx, mut state) = state();
    let metric = Rule {
        id: "m".into(),
        name: "CPU".into(),
        enabled: true,
        severity: Severity::Warning,
        kind: uplink_proto::alerts::RuleKind::MetricThreshold {
            series: "resources.cpu.total_pct".into(),
            comparison: Comparison::Above,
            threshold: 90.0,
            hysteresis: 0.0,
            for_ms: 0,
        },
        channels: vec![],
        cooldown_secs: 0,
    };
    let other = Rule {
        id: "r".into(),
        kind: uplink_proto::alerts::RuleKind::Reachability {
            target_id: None,
            kinds: vec![],
        },
        ..metric.clone()
    };
    assert!(!state.rule_has_no_data(&metric), "unknown never flags");

    let activity = |ts| RuleActivity {
        rule_id: "m".into(),
        last_matched_unix_ms: ts,
    };
    let _ = state.update(
        Message::RuleActivityLoaded(Ok(vec![activity(None)])),
        &mut ctx,
    );
    assert!(state.rule_has_no_data(&metric));
    assert!(!state.rule_has_no_data(&other));

    let _ = state.update(
        Message::RuleActivityLoaded(Ok(vec![activity(Some(9))])),
        &mut ctx,
    );
    assert!(!state.rule_has_no_data(&metric));
}

#[test]
fn a_disconnect_makes_the_screen_unavailable() {
    let (_runtime, mut ctx, mut state) = state();
    let _ = state.update(Message::Connection(false), &mut ctx);
    assert!(matches!(state.availability, Availability::Unavailable(_)));
}

#[test]
fn a_successful_read_makes_the_screen_ready_and_a_refusal_makes_it_unavailable() {
    let (_runtime, mut ctx, mut state) = state();
    let _ = state.update(Message::RulesLoaded(Ok(Vec::new())), &mut ctx);
    assert_eq!(state.availability, Availability::Ready);
    let _ = state.update(
        Message::ChannelsLoaded(Err(Failure::NotConnected)),
        &mut ctx,
    );
    assert_eq!(
        state.availability,
        Availability::Unavailable(Failure::NotConnected.message())
    );
}

#[test]
fn an_ordinary_failure_after_loading_keeps_the_screen_up() {
    let (_runtime, mut ctx, mut state) = state();
    let _ = state.update(Message::RulesLoaded(Ok(Vec::new())), &mut ctx);
    let _ = state.update(
        Message::QuietHoursLoaded(Err(Failure::Failed("boom".into()))),
        &mut ctx,
    );
    assert_eq!(state.availability, Availability::Ready);
}

#[test]
fn deleting_a_rule_or_channel_needs_a_confirmation() {
    use uplink_proto::alerts::{ChannelConfig, ChannelKind, Severity};

    let (_runtime, mut ctx, mut state) = state();
    let rule = Rule {
        id: "r".into(),
        name: "CPU".into(),
        enabled: true,
        severity: Severity::Warning,
        kind: uplink_proto::alerts::RuleKind::Reachability {
            target_id: None,
            kinds: vec![],
        },
        channels: vec!["c".into()],
        cooldown_secs: 0,
    };
    let channel = ChannelView {
        config: ChannelConfig {
            id: "c".into(),
            name: "Ops".into(),
            enabled: true,
            kind: ChannelKind::Discord,
        },
        secret_set: true,
        problem: None,
    };
    let _ = state.update(Message::RulesLoaded(Ok(vec![rule])), &mut ctx);
    let _ = state.update(Message::ChannelsLoaded(Ok(vec![channel])), &mut ctx);
    assert_eq!(state.update(Message::ConfirmDelete, &mut ctx).units(), 0);

    for (ask, title) in [
        (Message::DeleteRule("r".into()), "Delete rule CPU?"),
        (Message::DeleteChannel("c".into()), "Delete channel Ops?"),
    ] {
        // Only the focus of Cancel, no request.
        assert_eq!(state.update(ask.clone(), &mut ctx).units(), 1);
        assert_eq!(state.delete_dialog().expect("a dialog").title, title);
        let _ = state.update(Message::Escape, &mut ctx);
        assert!(state.delete_dialog().is_none());
        assert_eq!(state.update(Message::ConfirmDelete, &mut ctx).units(), 0);

        let _ = state.update(ask, &mut ctx);
        assert_eq!(state.update(Message::ConfirmDelete, &mut ctx).units(), 1);
        assert!(state.delete_dialog().is_none());
    }

    let _ = state.update(Message::DeleteChannel("c".into()), &mut ctx);
    assert_eq!(
        state.delete_dialog().expect("a dialog").lines,
        [
            "Its saved webhook address is deleted too.",
            "Rules that use this channel: CPU."
        ]
    );
}

#[test]
fn escape_closes_the_open_editor_unless_it_is_saving() {
    let (_runtime, mut ctx, mut state) = state();
    let _ = state.update(Message::AddChannel, &mut ctx);
    assert!(state.channel_form.is_some());
    state.channel_form.as_mut().unwrap().begin_save();
    let _ = state.update(Message::Escape, &mut ctx);
    assert!(state.channel_form.is_some());
    state.channel_form.as_mut().unwrap().finish_save(Ok(()));
    let _ = state.update(Message::Escape, &mut ctx);
    assert!(state.channel_form.is_none());
}

#[test]
fn a_new_channel_with_a_secret_closes_once_the_secret_is_stored() {
    let (_runtime, mut ctx, mut state) = state();
    new_webhook_form(&mut state, &mut ctx);
    let _ = state.update(Message::SaveChannel, &mut ctx);
    let _ = state.update(Message::ChannelSaved(Ok(())), &mut ctx);
    let form = state
        .channel_form
        .as_ref()
        .expect("open until the secret is stored");
    assert!(!form.is_new());
    assert!(form.secret_saving);
    let _ = state.update(Message::ChannelSecretSaved(Ok(())), &mut ctx);
    assert!(state.channel_form.is_none());
}

#[test]
fn a_failed_secret_keeps_the_created_channel_open_in_edit_mode() {
    let (_runtime, mut ctx, mut state) = state();
    new_webhook_form(&mut state, &mut ctx);
    let _ = state.update(Message::SaveChannel, &mut ctx);
    let _ = state.update(Message::ChannelSaved(Ok(())), &mut ctx);
    let _ = state.update(Message::ChannelSecretSaved(Err(Failure::Denied)), &mut ctx);
    let form = state.channel_form.as_ref().expect("form stays open");
    assert!(!form.is_new());
    assert!(!form.secret_saving);
    assert_eq!(form.secret_error, Some(Failure::Denied));
}

fn new_webhook_form(state: &mut State, ctx: &mut AppCtx) {
    let _ = state.update(Message::AddChannel, ctx);
    let _ = state.update(
        Message::Channel(ChannelEdit::Kind(channel_kinds::ChannelKindTag::Webhook)),
        ctx,
    );
    let _ = state.update(
        Message::Channel(ChannelEdit::SecretInput("https://example.com/hook".into())),
        ctx,
    );
}

#[test]
fn a_saved_desktop_toast_channel_closes_the_form() {
    let (_runtime, mut ctx, mut state) = state();
    let _ = state.update(Message::AddChannel, &mut ctx);
    let _ = state.update(Message::ChannelSaved(Ok(())), &mut ctx);
    assert!(state.channel_form.is_none());
}

#[test]
fn a_denied_rule_save_toasts_an_error() {
    let (_runtime, mut ctx, mut state) = state();
    let _ = state.update(Message::AddRule, &mut ctx);
    let _ = state.update(Message::RuleSaved(Err(Failure::Denied)), &mut ctx);
    assert_eq!(ctx.toasts.options().count(), 1);
    let toast = ctx.toasts.options().next().expect("toast");
    assert_eq!(toast.kind, crate::kit::toast::ToastOptions::error("").kind);
}

fn record(id: i64, summary: &str) -> AlertRecord {
    AlertRecord {
        id,
        rule_id: "r".into(),
        severity: uplink_proto::alerts::Severity::Warning,
        state: AlertState::Firing,
        fired_unix_ms: 0,
        resolved_unix_ms: None,
        context: uplink_proto::alerts::AlertContext {
            summary: summary.into(),
            ..Default::default()
        },
        notifications_suppressed: false,
        acknowledged_at_unix_ms: None,
        acknowledged_by: None,
        snoozed_until_unix_ms: None,
        acknowledged_by_name: None,
    }
}

#[test]
fn the_filter_applies_to_both_lists_and_survives_a_tab_switch() {
    let (_runtime, mut ctx, mut state) = state();
    let _ = state.update(Message::Filter("  disk ".into()), &mut ctx);
    for list in [AlertList::Active, AlertList::History] {
        assert_eq!(state.list_filter(list).text.as_deref(), Some("disk"));
    }
    let _ = state.update(Message::Tab(HISTORY_TAB), &mut ctx);
    assert_eq!(state.filter, "  disk ");
    let _ = state.update(Message::Filter("   ".into()), &mut ctx);
    assert_eq!(state.list_filter(AlertList::History).text, None);
}

#[test]
fn active_asks_for_firing_alerts_and_history_for_all_without_the_switch() {
    let (_runtime, _ctx, state) = state();
    let active = state.list_filter(AlertList::Active);
    assert_eq!(active.state, Some(AlertState::Firing));
    assert!(active.unacknowledged_only);
    let history = state.list_filter(AlertList::History);
    assert_eq!(history.state, None);
    assert!(!history.unacknowledged_only);
}

fn paged(records: Vec<AlertRecord>, total: usize, unfiltered: usize) -> AlertPage {
    AlertPage {
        records,
        total: total as u32,
        unfiltered_total: unfiltered as u32,
    }
}

/// A reply answering the lists' current requests.
fn reply(state: &State, active: AlertPage, history: AlertPage) -> LoadedAlerts {
    Ok(AlertsReply {
        active: PagedAlerts {
            query: state.page_query(AlertList::Active),
            page: active,
        },
        history: PagedAlerts {
            query: state.page_query(AlertList::History),
            page: history,
        },
    })
}

fn load_pages(
    state: &mut State,
    ctx: &mut AppCtx,
    active: AlertPage,
    history: AlertPage,
) -> Task<Message> {
    let loaded = reply(state, active, history);
    state.update(Message::AlertsLoaded(loaded), ctx)
}

fn load_active(state: &mut State, ctx: &mut AppCtx, records: Vec<AlertRecord>) {
    let count = records.len();
    let _ = load_pages(
        state,
        ctx,
        paged(records, count, count),
        paged(vec![], 0, 0),
    );
}

/// `rows` ids starting at 1 as the first page of `total` firing alerts.
fn load_first_page(state: &mut State, ctx: &mut AppCtx, rows: i64, total: usize) {
    let records = (1..=rows).map(|id| record(id, "a")).collect();
    let _ = load_pages(
        state,
        ctx,
        paged(records, total, total),
        paged(vec![], 0, 0),
    );
}

fn selected_ids(state: &State) -> Vec<i64> {
    state.selection.ids().iter().copied().collect()
}

fn three_alerts() -> Vec<AlertRecord> {
    vec![
        record(1, "Disk full"),
        record(2, "CPU hot"),
        record(3, "Disk slow"),
    ]
}

#[test]
fn the_header_checkbox_selects_and_unselects_only_the_page() {
    let (_runtime, mut ctx, mut state) = state();
    load_first_page(&mut state, &mut ctx, 25, 60);
    assert!(!state.all_page_selected());
    let _ = state.update(Message::SelectAll(true), &mut ctx);
    assert_eq!(selected_ids(&state).len(), 25);
    assert!(state.all_page_selected());
    assert_eq!(state.selection_count(), 25);

    let _ = state.update(Message::ToggleSelected(3, false), &mut ctx);
    assert!(!state.all_page_selected());
    let _ = state.update(Message::SelectAll(true), &mut ctx);
    let _ = state.update(Message::SelectAll(false), &mut ctx);
    assert!(state.selection.is_empty());
}

#[test]
fn the_select_all_link_needs_the_whole_page_ticked_and_more_matches() {
    let (_runtime, mut ctx, mut state) = state();
    load_first_page(&mut state, &mut ctx, 25, 60);
    let _ = state.update(Message::SelectAllMatching, &mut ctx);
    assert!(state.selection.all_matching().is_none(), "page not ticked");

    let _ = state.update(Message::SelectAll(true), &mut ctx);
    assert!(matches!(
        state.selection_banner(),
        Some(Banner::PageSelected {
            rows: 25,
            total: 60
        })
    ));
    let _ = state.update(Message::SelectAllMatching, &mut ctx);
    assert_eq!(
        state.selection.all_matching(),
        Some(&state.list_filter(AlertList::Active))
    );
    assert_eq!(state.selection_count(), 60);
    assert!(matches!(
        state.selection_banner(),
        Some(Banner::AllMatching { total: 60 })
    ));

    let _ = state.update(Message::ClearSelection, &mut ctx);
    assert!(state.selection.is_empty());

    load_first_page(&mut state, &mut ctx, 25, 25);
    let _ = state.update(Message::SelectAll(true), &mut ctx);
    assert_eq!(state.selection_banner(), None, "one page has no link");
}

#[test]
fn a_single_row_change_or_another_page_ends_the_all_matching_selection() {
    let (_runtime, mut ctx, mut state) = state();
    load_first_page(&mut state, &mut ctx, 25, 60);
    let select_matching = |state: &mut State, ctx: &mut AppCtx| {
        let _ = state.update(Message::SelectAll(true), ctx);
        let _ = state.update(Message::SelectAllMatching, ctx);
        assert!(state.selection.all_matching().is_some());
    };
    select_matching(&mut state, &mut ctx);
    let _ = state.update(Message::ToggleSelected(1, false), &mut ctx);
    assert!(state.selection.all_matching().is_none());

    select_matching(&mut state, &mut ctx);
    let _ = state.update(Message::Page(AlertList::Active, 1), &mut ctx);
    assert!(state.selection.all_matching().is_none());
    assert_eq!(state.active.pager.page(), 1);
    assert_eq!(selected_ids(&state).len(), 25, "ids stay across pages");
}

#[test]
fn a_filter_the_switch_or_a_tab_change_resets_the_page_and_the_selection() {
    let (_runtime, mut ctx, mut state) = state();
    let go_to_page_two = |state: &mut State, ctx: &mut AppCtx| {
        load_first_page(state, ctx, 25, 60);
        let _ = state.update(Message::SelectAll(true), ctx);
        let _ = state.update(Message::Page(AlertList::Active, 1), ctx);
        assert_eq!(state.active.pager.page(), 1);
    };
    go_to_page_two(&mut state, &mut ctx);
    let _ = state.update(Message::Filter("disk".into()), &mut ctx);
    assert_eq!(state.active.pager.page(), 0);
    assert!(state.selection.is_empty());

    go_to_page_two(&mut state, &mut ctx);
    let _ = state.update(Message::Tab(HISTORY_TAB), &mut ctx);
    let _ = state.update(Message::Tab(ACTIVE_TAB), &mut ctx);
    assert_eq!(state.active.pager.page(), 0);
    assert_eq!(selected_ids(&state).len(), 25, "ids survive a tab change");
}

#[test]
fn selections_on_two_pages_combine_until_the_filter_changes() {
    let (_runtime, mut ctx, mut state) = state();
    load_first_page(&mut state, &mut ctx, 25, 60);
    let _ = state.update(Message::SelectAll(true), &mut ctx);
    let _ = state.update(Message::Page(AlertList::Active, 1), &mut ctx);
    let second = (26..=50).map(|id| record(id, "b")).collect();
    let _ = load_pages(
        &mut state,
        &mut ctx,
        paged(second, 60, 60),
        paged(vec![], 0, 0),
    );
    let _ = state.update(Message::ToggleSelected(30, true), &mut ctx);
    assert_eq!(state.selection_count(), 26);
    let _ = state.update(Message::Filter("x".into()), &mut ctx);
    assert_eq!(state.selection_count(), 0);
}

#[test]
fn the_page_steps_back_and_reloads_when_the_last_page_empties() {
    let (_runtime, mut ctx, mut state) = state();
    load_first_page(&mut state, &mut ctx, 25, 60);
    let _ = state.update(Message::Page(AlertList::Active, 2), &mut ctx);
    assert_eq!(state.active.pager.page(), 2);
    let reload = load_pages(
        &mut state,
        &mut ctx,
        paged(vec![], 50, 50),
        paged(vec![], 0, 0),
    );
    assert_eq!(state.active.pager.page(), 1);
    assert_eq!(reload.units(), 1, "reloads the page it stepped back to");
}

#[test]
fn a_reply_for_an_outdated_request_is_dropped_and_reloaded() {
    let (_runtime, mut ctx, mut state) = state();
    let stale = reply(&state, paged(three_alerts(), 3, 3), paged(vec![], 0, 0));
    let _ = state.update(Message::Filter("disk".into()), &mut ctx);
    let reload = state.update(Message::AlertsLoaded(stale), &mut ctx);
    assert!(state.active.records.is_empty());
    assert_eq!(reload.units(), 1);
}

#[test]
fn a_reload_keeps_the_ticked_ids() {
    let (_runtime, mut ctx, mut state) = state();
    load_active(&mut state, &mut ctx, three_alerts());
    let _ = state.update(Message::SelectAll(true), &mut ctx);
    load_active(&mut state, &mut ctx, vec![record(2, "CPU hot")]);
    assert_eq!(selected_ids(&state), vec![1, 2, 3]);
}

#[test]
fn the_active_tab_counts_only_unacknowledged_firing_alerts() {
    let (_runtime, mut ctx, mut state) = state();
    let _ = load_pages(
        &mut state,
        &mut ctx,
        paged(vec![record(1, "a")], 1, 2),
        paged(vec![], 0, 0),
    );
    assert_eq!(state.tab_items[ACTIVE_TAB], TabItem::new("Active (1)"));
    assert_eq!(state.active.unfiltered, 1);
    assert_eq!(state.active.pager.total(), 1);
}

#[test]
fn all_matching_acknowledge_targets_the_active_filter() {
    let (_runtime, mut ctx, mut state) = state();
    load_first_page(&mut state, &mut ctx, 25, 60);
    let _ = state.update(Message::SelectAll(true), &mut ctx);
    let _ = state.update(Message::SelectAllMatching, &mut ctx);
    let Some(BulkTarget::Matching(filter)) = state.selection_target() else {
        panic!("expected a filter-based target");
    };
    assert!(filter.unacknowledged_only);
    assert_eq!(filter.state, Some(AlertState::Firing));
}

#[test]
fn acknowledging_many_matching_alerts_asks_first_and_few_do_not() {
    let (_runtime, mut ctx, mut state) = state();
    let select_matching = |state: &mut State, ctx: &mut AppCtx, total| {
        load_first_page(state, ctx, 25, total);
        let _ = state.update(Message::SelectAll(true), ctx);
        let _ = state.update(Message::SelectAllMatching, ctx);
    };
    select_matching(&mut state, &mut ctx, 2_000);
    let _ = state.update(Message::AcknowledgeSelected, &mut ctx);
    assert!(state.confirming && !state.busy());
    let _ = state.update(Message::CancelConfirm, &mut ctx);
    assert!(!state.confirming);
    let _ = state.update(Message::AcknowledgeSelected, &mut ctx);
    let _ = state.update(Message::ConfirmAcknowledge, &mut ctx);
    let progress = state.bulk.expect("run started");
    assert!(progress.matching && progress.total == 2_000);
    assert_eq!(
        progress.label(),
        "Acknowledging all 2000 matching alerts..."
    );

    let (_runtime, mut ctx, mut state) = self::state();
    select_matching(&mut state, &mut ctx, 60);
    let _ = state.update(Message::AcknowledgeSelected, &mut ctx);
    assert!(state.busy() && !state.confirming);
}

#[test]
fn a_matching_run_reports_what_the_agent_did() {
    let (_runtime, mut ctx, mut state) = state();
    state.bulk = Some(BulkProgress {
        op: BulkOp::Acknowledge,
        total: 2_000,
        matching: true,
    });
    let outcome = BulkOutcome {
        done: 1_998,
        failed: vec![(1, Failure::Denied), (2, Failure::Denied)],
        failure: None,
    };
    let _ = state.update(
        Message::BulkFinished {
            op: BulkOp::Acknowledge,
            total: 2_000,
            outcome,
            reloaded: Err(Failure::NotConnected),
        },
        &mut ctx,
    );
    assert!(!state.busy());
}

#[test]
fn snooze_turns_into_cancel_only_when_every_selected_alert_is_snoozed() {
    let (_runtime, mut ctx, mut state) = state();
    let mut snoozed = record(1, "a");
    snoozed.snoozed_until_unix_ms = Some(1_000);
    load_active(&mut state, &mut ctx, vec![snoozed, record(2, "b")]);
    assert!(!state.selection_is_snoozed(0));
    let _ = state.update(Message::ToggleSelected(1, true), &mut ctx);
    assert!(state.selection_is_snoozed(0));
    assert!(!state.selection_is_snoozed(1_000));
    let _ = state.update(Message::ToggleSelected(2, true), &mut ctx);
    assert!(!state.selection_is_snoozed(0));
}

fn open_snooze(state: &mut State, ctx: &mut AppCtx) {
    load_active(state, ctx, three_alerts());
    let _ = state.update(Message::SelectAll(true), ctx);
    let _ = state.update(Message::SnoozeSelected, ctx);
}

#[test]
fn confirming_a_snooze_sends_now_plus_the_duration_to_every_selected_alert() {
    use crate::kit::snooze_dialog::{SnoozeChoice, SnoozeUnit};
    let (_runtime, mut ctx, mut state) = state();
    open_snooze(&mut state, &mut ctx);
    assert_eq!(
        state.snooze_request(1_000),
        Some((
            BulkOp::Snooze {
                until_unix_ms: 1_000 + 900_000
            },
            BulkTarget::Ids(vec![1, 2, 3])
        ))
    );

    let _ = state.update(
        Message::SnoozeDraft(SnoozeMessage::Choose(SnoozeChoice::Custom)),
        &mut ctx,
    );
    let _ = state.update(
        Message::SnoozeDraft(SnoozeMessage::Amount("3".into())),
        &mut ctx,
    );
    let _ = state.update(
        Message::SnoozeDraft(SnoozeMessage::Unit(SnoozeUnit::Days)),
        &mut ctx,
    );
    let three_days = 3 * 86_400_000;
    assert_eq!(
        state.snooze_request(0).map(|(op, _)| op),
        Some(BulkOp::Snooze {
            until_unix_ms: three_days
        })
    );
}

#[test]
fn an_invalid_or_over_long_custom_snooze_sends_nothing() {
    use crate::kit::snooze_dialog::{SnoozeChoice, SnoozeUnit};
    let (_runtime, mut ctx, mut state) = state();
    open_snooze(&mut state, &mut ctx);
    let mut custom = |amount: &str, unit| {
        let _ = state.update(
            Message::SnoozeDraft(SnoozeMessage::Choose(SnoozeChoice::Custom)),
            &mut ctx,
        );
        let _ = state.update(
            Message::SnoozeDraft(SnoozeMessage::Amount(amount.into())),
            &mut ctx,
        );
        let _ = state.update(Message::SnoozeDraft(SnoozeMessage::Unit(unit)), &mut ctx);
        state.snooze_request(0)
    };
    assert!(custom("", SnoozeUnit::Minutes).is_none());
    assert!(custom("abc", SnoozeUnit::Minutes).is_none());
    assert!(custom("14", SnoozeUnit::Days).is_some());
    assert!(custom("20160", SnoozeUnit::Minutes).is_some());
    assert!(custom("20161", SnoozeUnit::Minutes).is_none());
    assert!(custom("15", SnoozeUnit::Days).is_none());
}

#[test]
fn cancelling_the_dialog_keeps_the_selection() {
    let (_runtime, mut ctx, mut state) = state();
    open_snooze(&mut state, &mut ctx);
    assert!(state.snooze_dialog.is_some());
    let _ = state.update(Message::CancelSnooze, &mut ctx);
    assert!(state.snooze_dialog.is_none());
    assert_eq!(selected_ids(&state), vec![1, 2, 3]);
    assert!(!state.busy());
}

#[test]
fn a_bulk_run_blocks_further_actions_until_it_finishes() {
    let (_runtime, mut ctx, mut state) = state();
    load_active(&mut state, &mut ctx, three_alerts());
    let _ = state.update(Message::SelectAll(true), &mut ctx);
    let _ = state.update(Message::AcknowledgeSelected, &mut ctx);
    assert!(state.busy());
    let _ = state.update(Message::SnoozeSelected, &mut ctx);
    assert!(state.snooze_dialog.is_none());
}

#[test]
fn a_bulk_run_exposes_its_progress_label_until_it_finishes() {
    let (_runtime, mut ctx, mut state) = state();
    load_active(&mut state, &mut ctx, three_alerts());
    let _ = state.update(Message::SelectAll(true), &mut ctx);
    let _ = state.update(Message::AcknowledgeSelected, &mut ctx);
    let progress = state.bulk.expect("progress recorded");
    assert_eq!(progress.label(), "Acknowledging 3 alerts...");
    assert_eq!(
        selected_ids(&state),
        vec![1, 2, 3],
        "selection kept while running"
    );
    let outcome = BulkOutcome {
        done: 3,
        failed: Vec::new(),
        failure: None,
    };
    let reloaded = reloaded_three(&state);
    let _ = state.update(
        Message::BulkFinished {
            op: BulkOp::Acknowledge,
            total: 3,
            outcome,
            reloaded,
        },
        &mut ctx,
    );
    assert!(state.bulk.is_none());
    assert!(state.selection.is_empty());
}

#[test]
fn a_failed_bulk_run_clears_the_progress() {
    let (_runtime, mut ctx, mut state) = state();
    load_active(&mut state, &mut ctx, three_alerts());
    let _ = state.update(Message::ToggleSelected(1, true), &mut ctx);
    let _ = state.update(Message::AcknowledgeSelected, &mut ctx);
    assert_eq!(
        state.bulk.expect("progress").label(),
        "Acknowledging 1 alert..."
    );
    let outcome = BulkOutcome {
        done: 0,
        failed: vec![(1, Failure::Denied)],
        failure: None,
    };
    let _ = state.update(
        Message::BulkFinished {
            op: BulkOp::Acknowledge,
            total: 1,
            outcome,
            reloaded: Err(Failure::NotConnected),
        },
        &mut ctx,
    );
    assert!(state.bulk.is_none());
}

#[test]
fn a_partial_failure_raises_one_error_toast_and_clears_the_selection() {
    let (_runtime, mut ctx, mut state) = state();
    load_active(&mut state, &mut ctx, three_alerts());
    let _ = state.update(Message::SelectAll(true), &mut ctx);
    state.bulk = Some(BulkProgress {
        op: BulkOp::Acknowledge,
        total: 3,
        matching: false,
    });
    let outcome = BulkOutcome {
        done: 1,
        failed: vec![(2, Failure::Denied), (3, Failure::NotConnected)],
        failure: None,
    };
    let reloaded = reloaded_three(&state);
    let _ = state.update(
        Message::BulkFinished {
            op: BulkOp::Acknowledge,
            total: 3,
            outcome,
            reloaded,
        },
        &mut ctx,
    );
    assert_eq!(ctx.toasts.options().count(), 1);
    let toast = ctx.toasts.options().next().expect("toast");
    assert_eq!(toast.kind, ToastOptions::error("").kind);
    assert!(state.selection.is_empty());
    assert!(!state.busy());
}

#[test]
fn a_clean_bulk_run_toasts_success() {
    let (_runtime, mut ctx, mut state) = state();
    let outcome = BulkOutcome {
        done: 2,
        failed: Vec::new(),
        failure: None,
    };
    let reloaded = reply(&state, paged(vec![], 0, 0), paged(vec![], 0, 0));
    let _ = state.update(
        Message::BulkFinished {
            op: BulkOp::Unsnooze,
            total: 2,
            outcome,
            reloaded,
        },
        &mut ctx,
    );
    let toast = ctx.toasts.options().next().expect("toast");
    assert_eq!(toast.kind, ToastOptions::success("").kind);
}

#[test]
fn a_failed_delete_toasts_an_error() {
    let (_runtime, mut ctx, mut state) = state();
    let _ = state.update(Message::RuleDeleted(Err(Failure::Denied)), &mut ctx);
    let toast = ctx.toasts.options().next().expect("toast");
    assert_eq!(toast.kind, crate::kit::toast::ToastOptions::error("").kind);
}
fn load_both(state: &mut State, ctx: &mut AppCtx) {
    let _ = load_pages(
        state,
        ctx,
        paged(three_alerts(), 3, 3),
        paged(vec![record(9, "Old alert")], 1, 1),
    );
}

fn reloaded_three(state: &State) -> LoadedAlerts {
    reply(state, paged(three_alerts(), 3, 3), paged(vec![], 0, 0))
}

#[test]
fn opening_a_row_records_the_list_it_came_from() {
    let (_runtime, mut ctx, mut state) = state();
    load_both(&mut state, &mut ctx);
    let _ = state.update(Message::OpenDetail(2), &mut ctx);
    assert_eq!(state.detail, Some((2, DetailOrigin::Active)));
    let _ = state.update(Message::CloseDetail, &mut ctx);
    assert_eq!(state.detail, None);

    let _ = state.update(Message::Tab(HISTORY_TAB), &mut ctx);
    let _ = state.update(Message::OpenDetail(9), &mut ctx);
    assert_eq!(state.detail, Some((9, DetailOrigin::History)));
    assert!(state.detail_model(0).expect("model").actions.is_none());
    let _ = state.update(Message::OpenDetail(2), &mut ctx);
    assert_eq!(
        state.detail,
        Some((9, DetailOrigin::History)),
        "not in History"
    );
}

#[test]
fn ticking_a_row_does_not_open_the_dialog() {
    let (_runtime, mut ctx, mut state) = state();
    load_both(&mut state, &mut ctx);
    let _ = state.update(Message::ToggleSelected(2, true), &mut ctx);
    assert_eq!(state.detail, None);
    assert_eq!(selected_ids(&state), vec![2]);
}

#[test]
fn a_reload_that_drops_the_alert_keeps_the_dialog_in_its_unavailable_state() {
    let (_runtime, mut ctx, mut state) = state();
    load_both(&mut state, &mut ctx);
    let _ = state.update(Message::OpenDetail(2), &mut ctx);
    load_active(&mut state, &mut ctx, vec![record(1, "Disk full")]);
    assert_eq!(state.detail, Some((2, DetailOrigin::Active)));
    assert!(!state.detail_model(0).expect("model").available);
    assert_eq!(state.detail_actionable(), None);
}

#[test]
fn escape_closes_the_dialog_and_a_snooze_over_it_first() {
    let (_runtime, mut ctx, mut state) = state();
    load_both(&mut state, &mut ctx);
    let _ = state.update(Message::OpenDetail(2), &mut ctx);
    let _ = state.update(Message::DetailSnooze, &mut ctx);
    assert!(state.snooze_dialog.is_some());
    assert_eq!(state.snooze_target(), Some(BulkTarget::Ids(vec![2])));
    let _ = state.update(Message::Escape, &mut ctx);
    assert!(state.snooze_dialog.is_none() && state.snooze_for.is_none());
    assert!(state.detail.is_some());
    let _ = state.update(Message::Escape, &mut ctx);
    assert_eq!(state.detail, None);
}

#[test]
fn dialog_actions_run_on_the_one_alert_and_keep_the_ticked_rows() {
    let (_runtime, mut ctx, mut state) = state();
    load_both(&mut state, &mut ctx);
    let _ = state.update(Message::ToggleSelected(1, true), &mut ctx);
    let _ = state.update(Message::OpenDetail(2), &mut ctx);
    let _ = state.update(Message::DetailAcknowledge, &mut ctx);
    assert!(state.busy());
    let outcome = BulkOutcome {
        done: 1,
        failed: Vec::new(),
        failure: None,
    };
    let reloaded = reloaded_three(&state);
    let _ = state.update(
        Message::BulkFinished {
            op: BulkOp::Acknowledge,
            total: 1,
            outcome,
            reloaded,
        },
        &mut ctx,
    );
    assert!(!state.busy());
    assert_eq!(selected_ids(&state), vec![1]);
    assert_eq!(state.detail, Some((2, DetailOrigin::Active)));
}

#[test]
fn a_history_dialog_cannot_acknowledge_or_snooze() {
    let (_runtime, mut ctx, mut state) = state();
    load_both(&mut state, &mut ctx);
    let _ = state.update(Message::Tab(HISTORY_TAB), &mut ctx);
    let _ = state.update(Message::OpenDetail(9), &mut ctx);
    let _ = state.update(Message::DetailAcknowledge, &mut ctx);
    let _ = state.update(Message::DetailSnooze, &mut ctx);
    assert!(!state.busy());
    assert!(state.snooze_dialog.is_none());
}

#[test]
fn editing_the_rule_switches_to_the_rules_tab_and_closes_the_dialog() {
    let (_runtime, mut ctx, mut state) = state();
    load_both(&mut state, &mut ctx);
    let rule = Rule {
        id: "r".into(),
        name: "CPU".into(),
        enabled: true,
        severity: uplink_proto::alerts::Severity::Warning,
        kind: uplink_proto::alerts::RuleKind::Reachability {
            target_id: None,
            kinds: vec![],
        },
        channels: vec![],
        cooldown_secs: 0,
    };
    let _ = state.update(Message::RulesLoaded(Ok(vec![rule])), &mut ctx);
    let _ = state.update(Message::OpenDetail(2), &mut ctx);
    let _ = state.update(Message::EditRule("r".into()), &mut ctx);
    assert_eq!(state.tabs.selected(), RULES_TAB);
    assert_eq!(state.detail, None);
    assert!(state.rule_editor.is_some());
}

#[test]
fn a_failed_rule_save_keeps_the_editor_with_its_error() {
    let (_runtime, mut ctx, mut state) = state();
    let _ = state.update(Message::AddRule, &mut ctx);
    let _ = state.update(Message::RuleSaved(Err(Failure::Denied)), &mut ctx);
    let editor = state.rule_editor.as_ref().expect("editor stays open");
    assert_eq!(editor.error(), Some(&Failure::Denied));
    assert!(!editor.is_saving());
}

#[test]
fn a_deep_link_waits_for_the_rules_then_opens_that_rules_editor() {
    use crate::shell::selection::Selection;
    use uplink_proto::alerts::{Comparison, Severity};

    let (_runtime, mut ctx, mut state) = state();
    let selection = Selection::parse("edit=cpu STAYS high");
    let waiting = state.apply_selection(&selection, &mut ctx);
    assert!(!waiting.done);
    assert!(state.rule_editor.is_none());

    let rule = Rule {
        id: "r".into(),
        name: "CPU stays high".into(),
        enabled: true,
        severity: Severity::Warning,
        kind: uplink_proto::alerts::RuleKind::MetricThreshold {
            series: "resources.cpu.total_pct".into(),
            comparison: Comparison::Above,
            threshold: 90.0,
            hysteresis: 0.0,
            for_ms: 0,
        },
        channels: vec![],
        cooldown_secs: 0,
    };
    let _ = state.update(Message::RulesLoaded(Ok(vec![rule])), &mut ctx);
    let applied = state.apply_selection(&selection, &mut ctx);
    assert!(applied.done);
    assert_eq!(state.tabs.selected(), RULES_TAB);
    assert!(state.rule_editor.is_some());

    let missing = state.apply_selection(&Selection::parse("edit=nope"), &mut ctx);
    assert!(
        missing.done,
        "a name that matches no rule ends the selection"
    );
}

#[test]
fn a_lagged_subscription_reloads_the_alerts() {
    let (_runtime, _ctx, mut state) = state();
    assert!(state.on_pillar(PillarEvent::resync()).units() > 0);
    let unrelated = PillarEvent {
        subscription: 5,
        data: serde_json::Value::Null,
    };
    assert_eq!(state.on_pillar(unrelated).units(), 0);
}

/// The quoted text of the files that word the alerts screen; comments and tests are left out.
#[test]
fn no_wording_in_the_source_names_an_internal_thing() {
    let sources = [
        include_str!("detail.rs"),
        include_str!("field_help.rs"),
        include_str!("format.rs"),
        include_str!("view.rs"),
        include_str!("rule_editor/view.rs"),
        include_str!("channel_form/view.rs"),
    ];
    let banned = [
        "agent",
        "Agent ",
        "pillar",
        "Rule id",
        "Alert id",
        "Dedup",
        "resources.",
    ];
    let quoted = sources.iter().flat_map(|source| {
        source
            .lines()
            .take_while(|line| !line.contains("#[cfg(test)]"))
            .filter(|line| !line.trim_start().starts_with("//"))
            .flat_map(|line| line.split('"').skip(1).step_by(2))
    });
    let found: Vec<&str> = quoted
        .filter(|text| banned.iter().any(|word| text.contains(word)))
        .collect();
    assert!(found.is_empty(), "{found:?}");
}
