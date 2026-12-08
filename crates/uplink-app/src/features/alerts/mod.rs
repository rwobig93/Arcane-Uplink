//! Alerts screen: active and historical alerts with acknowledge and snooze, the rule editor,
//! write-only notification channels with test-send, and quiet hours.

pub mod channel_form;
pub mod channel_kinds;
pub mod client;
mod detail;
pub mod field_help;
pub mod format;
pub mod options;
pub mod quiet_hours;
pub mod rule_editor;
pub mod rule_kinds;
pub mod rule_preview;
pub mod rule_validation;
mod view;

use std::collections::HashSet;
use std::time::Instant;

use iced::futures::{stream, Stream, StreamExt};
use iced::{keyboard, Element, Subscription, Task};
use uplink_proto::alerts::{
    AlertRecord, AlertState, ChannelView, Event, QuietHours, Rule, RuleActivity,
};

use self::channel_form::{ChannelEdit, ChannelForm};
use self::client::{AlertsClient, BulkOp, BulkOutcome, BulkTarget, Failure, StreamMessage};
use self::detail::{DetailModel, DetailOrigin};
use self::format::{bulk_summary, is_alert_snoozed, snooze_options, BulkProgress};
use self::options::{Lookups, PickOption};
use self::quiet_hours::{QuietHoursEdit, QuietHoursForm};
use self::rule_editor::{RuleEdit, RuleEditor};
use crate::config::keys::ALERTS_ACTIVE_UNACKNOWLEDGED_ONLY;
use crate::kit::modal;
use crate::kit::snooze_dialog::{SnoozeDraft, SnoozeMessage, SnoozeOption};
use crate::kit::spinner::Spinner;
use crate::kit::tabs::{TabItem, TabsState};
use crate::kit::toast::ToastOptions;
use crate::motion::frames;
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::shell::pillar::PillarEvent;
use uplink_core::time::now_unix_ms;

pub(crate) const OWNER: &str = "alerts";
const ACTIVE_TAB: usize = 0;
const HISTORY_TAB: usize = 1;
const RULES_TAB: usize = 2;
const CHANNELS_TAB: usize = 3;
const QUIET_HOURS_TAB: usize = 4;
const UNACKNOWLEDGED_ONLY_DEFAULT: bool = true;
/// Longest snooze the dialog accepts.
const SNOOZE_MAX_DAYS: u32 = 14;

type LoadedAlerts = Result<(Vec<AlertRecord>, Vec<AlertRecord>), Failure>;

/// Which alert list a tab shows. History is read-only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AlertList {
    Active,
    History,
}

/// What the screen can currently show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    Loading,
    Ready,
    /// The agent does not serve alerts right now.
    Unavailable(String),
    Error(String),
}

#[derive(Debug)]
pub struct State {
    client: AlertsClient,
    tabs: TabsState,
    tab_items: Vec<TabItem>,
    availability: Availability,
    active: Vec<AlertRecord>,
    history: Vec<AlertRecord>,
    rules: Vec<Rule>,
    /// `None` until the service answers, or when it predates match tracking.
    rule_activity: Option<Vec<RuleActivity>>,
    channels: Vec<ChannelView>,
    quiet_form: QuietHoursForm,
    lookups: Lookups,
    /// Ids ticked on the Active list; only those still visible are acted on.
    selected: HashSet<i64>,
    /// The bulk run in flight, if any.
    bulk: Option<BulkProgress>,
    snooze_dialog: Option<SnoozeDraft>,
    /// The one alert the open snooze dialog applies to; `None` means the selection.
    snooze_for: Option<i64>,
    /// The alert open in the detail dialog and the list it was opened from.
    detail: Option<(i64, DetailOrigin)>,
    /// Set by a run started from the detail dialog, so the ticked rows survive it.
    keep_selection: bool,
    snooze_presets: Vec<SnoozeOption>,
    /// One query shared by the Active and History lists.
    filter: String,
    /// Hides acknowledged alerts on the Active list; persisted.
    unacknowledged_only: bool,
    rule_editor: Option<RuleEditor>,
    channel_form: Option<ChannelForm>,
    lifecycle_sub: Option<u64>,
}

#[derive(Debug, Clone)]
pub enum Message {
    /// The agent connection came up (`true`) or went away.
    Connection(bool),
    Pillar(PillarEvent),
    Frame(Instant),
    Escape,
    /// Enter pressed while an editor is open.
    Enter,
    Tab(usize),
    Filter(String),
    UnacknowledgedOnly(bool),

    AlertsLoaded(LoadedAlerts),
    RulesLoaded(Result<Vec<Rule>, Failure>),
    RuleActivityLoaded(Result<Vec<RuleActivity>, Failure>),
    ChannelsLoaded(Result<Vec<ChannelView>, Failure>),
    QuietHoursLoaded(Result<QuietHours, Failure>),
    SeriesLoaded(Result<Vec<PickOption>, Failure>),
    AppsLoaded(Result<Vec<PickOption>, Failure>),
    TargetsLoaded(Result<Vec<PickOption>, Failure>),

    ToggleSelected(i64, bool),
    SelectAll(bool),
    AcknowledgeSelected,
    /// Opens the snooze dialog, or cancels the snooze when every selected alert is snoozed.
    SnoozeSelected,
    SnoozeDraft(SnoozeMessage),
    ConfirmSnooze,
    CancelSnooze,
    OpenDetail(i64),
    CloseDetail,
    DetailAcknowledge,
    /// Opens the snooze dialog for the detail alert, or cancels its snooze when it has one.
    DetailSnooze,
    CopyDetail,
    /// A bulk run finished, with the alert list reloaded afterwards.
    BulkFinished {
        op: BulkOp,
        total: usize,
        outcome: BulkOutcome,
        reloaded: LoadedAlerts,
    },

    AddRule,
    EditRule(String),
    DeleteRule(String),
    Rule(RuleEdit),
    SaveRule,
    RuleSaved(Result<(), Failure>),
    RuleDeleted(Result<(), Failure>),
    CloseRuleEditor,

    AddChannel,
    EditChannel(String),
    DeleteChannel(String),
    Channel(ChannelEdit),
    SaveChannel,
    ChannelSaved(Result<(), Failure>),
    SaveChannelSecret,
    ChannelSecretSaved(Result<(), Failure>),
    TestChannel,
    ChannelTested(Result<(), Failure>),
    ChannelDeleted(Result<(), Failure>),
    CloseChannelForm,

    QuietHours(QuietHoursEdit),
    SaveQuietHours,
    QuietHoursSaved(Result<(), Failure>),
}

impl State {
    pub fn new(ctx: &AppCtx) -> Self {
        Self {
            client: AlertsClient::new(ctx.host.clone()),
            tabs: TabsState::new(ACTIVE_TAB),
            tab_items: vec![
                TabItem::new("Active (0)"),
                TabItem::new("History"),
                TabItem::new("Rules"),
                TabItem::new("Channels"),
                TabItem::new("Quiet hours"),
            ],
            availability: Availability::Loading,
            active: Vec::new(),
            history: Vec::new(),
            rules: Vec::new(),
            rule_activity: None,
            channels: Vec::new(),
            quiet_form: QuietHoursForm::new(QuietHours::default()),
            lookups: Lookups::default(),
            selected: HashSet::new(),
            bulk: None,
            snooze_dialog: None,
            snooze_for: None,
            detail: None,
            keep_selection: false,
            snooze_presets: snooze_options(),
            filter: String::new(),
            unacknowledged_only: ctx.ui.ui_state_bool(
                ALERTS_ACTIVE_UNACKNOWLEDGED_ONLY,
                UNACKNOWLEDGED_ONLY_DEFAULT,
            ),
            rule_editor: None,
            channel_form: None,
            lifecycle_sub: None,
        }
    }

    /// The alert list the selected tab shows, or `None` on the other tabs.
    fn alert_list(&self) -> Option<AlertList> {
        match self.tabs.selected() {
            ACTIVE_TAB => Some(AlertList::Active),
            HISTORY_TAB => Some(AlertList::History),
            _ => None,
        }
    }

    /// The records of the selected alert list that match the filter, with the unfiltered count.
    pub fn visible_alerts(&self) -> (Vec<&AlertRecord>, usize) {
        if self.alert_list() == Some(AlertList::History) {
            return (
                format::filter_records(&self.history, &self.rules, &self.filter),
                self.history.len(),
            );
        }
        (self.visible_active(), self.active.len())
    }

    /// The Active alerts that match the filter and the acknowledgement switch, whichever
    /// sub-tab is showing.
    fn visible_active(&self) -> Vec<&AlertRecord> {
        let mut records = format::filter_records(&self.active, &self.rules, &self.filter);
        records.retain(|r| format::matches_ack_filter(r, self.unacknowledged_only));
        records
    }

    /// The ticked alerts that are still visible, by ascending id.
    fn effective_selection(&self) -> Vec<&AlertRecord> {
        let mut records: Vec<_> = self
            .visible_active()
            .into_iter()
            .filter(|record| self.selected.contains(&record.id))
            .collect();
        records.sort_unstable_by_key(|record| record.id);
        records
    }

    /// Whether the select-all box is ticked: at least one visible row, all of them selected.
    fn all_visible_selected(&self) -> bool {
        let visible = self.visible_active();
        !visible.is_empty() && visible.iter().all(|r| self.selected.contains(&r.id))
    }

    fn acknowledge_ids(&self) -> Vec<i64> {
        self.effective_selection()
            .into_iter()
            .filter(|record| record.acknowledged_at_unix_ms.is_none())
            .map(|record| record.id)
            .collect()
    }

    /// Whether the Snooze button cancels instead: every selected alert is already snoozed.
    fn selection_is_snoozed(&self, now: i64) -> bool {
        let selection = self.effective_selection();
        !selection.is_empty() && selection.iter().all(|record| is_alert_snoozed(record, now))
    }

    /// The snooze to run on confirm, or `None` while the dialog is closed or its draft invalid.
    fn snooze_request(&self, now: i64) -> Option<(BulkOp, Vec<i64>)> {
        let draft = self.snooze_dialog.as_ref()?;
        let until_unix_ms = draft
            .until_unix_ms(&self.snooze_presets, SNOOZE_MAX_DAYS, now)
            .ok()?;
        let ids = self.snooze_targets();
        (!ids.is_empty()).then_some((BulkOp::Snooze { until_unix_ms }, ids))
    }

    /// The alerts the snooze dialog applies to.
    fn snooze_targets(&self) -> Vec<i64> {
        match self.snooze_for {
            Some(id) => self
                .active
                .iter()
                .filter(|record| record.id == id)
                .map(|record| record.id)
                .collect(),
            None => self.effective_selection().iter().map(|r| r.id).collect(),
        }
    }

    /// The record open in the detail dialog, looked up again in the list it came from.
    fn detail_record(&self) -> Option<&AlertRecord> {
        let (id, origin) = self.detail?;
        let records = match origin {
            DetailOrigin::Active => &self.active,
            DetailOrigin::History => &self.history,
        };
        records.iter().find(|record| record.id == id)
    }

    fn detail_model(&self, now: i64) -> Option<DetailModel> {
        let (_, origin) = self.detail?;
        Some(match self.detail_record() {
            Some(record) => DetailModel::from_record(record, origin, &self.rules, now),
            None => DetailModel::unavailable(),
        })
    }

    /// The detail alert's id while the dialog offers actions on it.
    fn detail_actionable(&self) -> Option<i64> {
        let (id, _) = self.detail?;
        self.detail_model(now_unix_ms())?.actions.map(|_| id)
    }

    /// Whether a bulk run is in flight.
    fn busy(&self) -> bool {
        self.bulk.is_some()
    }

    /// Runs `op` on the detail alert without disturbing the ticked rows.
    fn start_detail_run(&mut self, op: BulkOp, id: i64) -> Task<Message> {
        if self.busy() {
            return Task::none();
        }
        let task = self.start_bulk(op, vec![id]);
        self.keep_selection = self.busy();
        task
    }

    fn start_bulk(&mut self, op: BulkOp, ids: Vec<i64>) -> Task<Message> {
        if self.busy() || ids.is_empty() {
            return Task::none();
        }
        self.bulk = Some(BulkProgress {
            op,
            total: ids.len(),
        });
        let client = self.client.clone();
        let total = ids.len();
        Task::perform(
            async move {
                let outcome = client.clone().bulk(BulkTarget::Ids(ids), op).await;
                let reloaded = load_alerts(client).await;
                (outcome, reloaded)
            },
            move |(outcome, reloaded)| Message::BulkFinished {
                op,
                total,
                outcome,
                reloaded,
            },
        )
    }

    /// Keeps the selection to alerts that are still on the Active list.
    fn prune_selection(&mut self) {
        let visible: HashSet<i64> = self.visible_active().iter().map(|r| r.id).collect();
        self.selected.retain(|id| visible.contains(id));
    }

    fn apply_loaded(&mut self, result: LoadedAlerts, ctx: &mut AppCtx) {
        match result {
            Ok((active, history)) => {
                self.tab_items[ACTIVE_TAB] = TabItem::new(format!("Active ({})", active.len()));
                self.active = active;
                self.history = history;
                self.prune_selection();
            }
            Err(
                failure
                @ (Failure::Failed(_) | Failure::Rejected { .. } | Failure::UnexpectedReply),
            ) => {
                ctx.toast_failure("Could not load alerts", &failure);
            }
            Err(_) => {}
        }
    }

    fn on_bulk_finished(
        &mut self,
        op: BulkOp,
        total: usize,
        outcome: BulkOutcome,
        reloaded: LoadedAlerts,
        ctx: &mut AppCtx,
    ) {
        self.apply_loaded(reloaded, ctx);
        if !std::mem::take(&mut self.keep_selection) {
            self.selected.clear();
        }
        self.bulk = None;
        let summary = bulk_summary(op, outcome.done, total);
        match outcome.first_failure() {
            None => {
                ctx.toast(ToastOptions::success(summary));
            }
            Some(first) => {
                ctx.toast_failure(&summary, first);
            }
        }
    }

    pub fn update(&mut self, message: Message, ctx: &mut AppCtx) -> Task<Message> {
        match message {
            Message::Connection(true) => self.on_connected(ctx),
            Message::Connection(false) => {
                self.lifecycle_sub = None;
                self.availability = Availability::Unavailable(Failure::NotConnected.message());
                Task::none()
            }
            Message::Pillar(event) => self.on_pillar(event),
            Message::Frame(_) => Task::none(),
            Message::Escape => {
                self.close_editors();
                Task::none()
            }
            Message::Enter => {
                if let Some(editor) = &mut self.rule_editor {
                    editor.submit(&self.lookups);
                }
                Task::none()
            }
            Message::Tab(index) => {
                self.tabs.select(index, &ctx.clock);
                if index == RULES_TAB {
                    return self.reload_rule_activity();
                }
                Task::none()
            }
            Message::Filter(query) => {
                self.filter = query;
                let visible: HashSet<i64> = self.visible_active().iter().map(|r| r.id).collect();
                self.selected.retain(|id| visible.contains(id));
                Task::none()
            }
            Message::UnacknowledgedOnly(on) => {
                self.unacknowledged_only = on;
                ctx.set_ui_state(
                    ALERTS_ACTIVE_UNACKNOWLEDGED_ONLY,
                    on,
                    UNACKNOWLEDGED_ONLY_DEFAULT,
                );
                self.prune_selection();
                Task::none()
            }

            Message::AlertsLoaded(result) => {
                self.apply_loaded(result, ctx);
                Task::none()
            }
            Message::RulesLoaded(result) => {
                if let Some(rules) = self.accept(result) {
                    self.rules = rules;
                }
                Task::none()
            }
            Message::RuleActivityLoaded(result) => {
                self.rule_activity = result.ok();
                Task::none()
            }
            Message::ChannelsLoaded(result) => {
                if let Some(channels) = self.accept(result) {
                    self.channels = channels;
                    self.refresh_channel_form();
                }
                Task::none()
            }
            Message::QuietHoursLoaded(result) => {
                if let Some(quiet_hours) = self.accept(result) {
                    self.quiet_form.reset_to(quiet_hours);
                }
                Task::none()
            }
            Message::SeriesLoaded(result) => {
                self.lookups.series = result.ok();
                self.sync_lookups();
                Task::none()
            }
            Message::AppsLoaded(result) => {
                self.lookups.apps = result.ok();
                self.sync_lookups();
                Task::none()
            }
            Message::TargetsLoaded(result) => {
                self.lookups.targets = result.ok();
                self.sync_lookups();
                Task::none()
            }

            Message::ToggleSelected(id, on) => {
                if on {
                    self.selected.insert(id);
                } else {
                    self.selected.remove(&id);
                }
                Task::none()
            }
            Message::SelectAll(on) => {
                self.selected.clear();
                if on {
                    self.selected = self.visible_active().iter().map(|r| r.id).collect();
                }
                Task::none()
            }
            Message::AcknowledgeSelected => {
                let ids = self.acknowledge_ids();
                self.start_bulk(BulkOp::Acknowledge, ids)
            }
            Message::SnoozeSelected => {
                if self.busy() {
                    return Task::none();
                }
                let ids: Vec<i64> = self.effective_selection().iter().map(|r| r.id).collect();
                if self.selection_is_snoozed(now_unix_ms()) {
                    return self.start_bulk(BulkOp::Unsnooze, ids);
                }
                if !ids.is_empty() {
                    self.snooze_for = None;
                    self.snooze_dialog = Some(SnoozeDraft::default());
                }
                Task::none()
            }
            Message::SnoozeDraft(edit) => {
                if let Some(draft) = &mut self.snooze_dialog {
                    draft.update(edit);
                }
                Task::none()
            }
            Message::ConfirmSnooze => {
                let Some((op, ids)) = self.snooze_request(now_unix_ms()) else {
                    return Task::none();
                };
                self.snooze_dialog = None;
                let single = self.snooze_for.take().is_some();
                if single {
                    let id = ids[0];
                    return self.start_detail_run(op, id);
                }
                self.start_bulk(op, ids)
            }
            Message::CancelSnooze => {
                self.snooze_dialog = None;
                self.snooze_for = None;
                Task::none()
            }
            Message::OpenDetail(id) => {
                let origin = if self.alert_list() == Some(AlertList::History) {
                    DetailOrigin::History
                } else {
                    DetailOrigin::Active
                };
                let records = match origin {
                    DetailOrigin::Active => &self.active,
                    DetailOrigin::History => &self.history,
                };
                if records.iter().any(|record| record.id == id) {
                    self.detail = Some((id, origin));
                }
                Task::none()
            }
            Message::CloseDetail => {
                self.detail = None;
                Task::none()
            }
            Message::DetailAcknowledge => {
                let unacknowledged = self
                    .detail_record()
                    .is_some_and(|record| record.acknowledged_at_unix_ms.is_none());
                match self.detail_actionable() {
                    Some(id) if unacknowledged => self.start_detail_run(BulkOp::Acknowledge, id),
                    _ => Task::none(),
                }
            }
            Message::DetailSnooze => {
                let snoozed = self
                    .detail_record()
                    .is_some_and(|record| is_alert_snoozed(record, now_unix_ms()));
                match self.detail_actionable() {
                    Some(_) if self.busy() => Task::none(),
                    Some(id) if snoozed => self.start_detail_run(BulkOp::Unsnooze, id),
                    Some(id) => {
                        self.snooze_for = Some(id);
                        self.snooze_dialog = Some(SnoozeDraft::default());
                        Task::none()
                    }
                    None => Task::none(),
                }
            }
            Message::CopyDetail => match self.detail_model(now_unix_ms()) {
                Some(model) if model.available => iced::clipboard::write(model.copy_text()),
                _ => Task::none(),
            },
            Message::BulkFinished {
                op,
                total,
                outcome,
                reloaded,
            } => {
                self.on_bulk_finished(op, total, outcome, reloaded, ctx);
                Task::none()
            }

            Message::AddRule => {
                self.rule_editor = Some(RuleEditor::blank(&self.lookups));
                self.reload_lookups()
            }
            Message::EditRule(id) => {
                let Some(rule) = self.rules.iter().find(|rule| rule.id == id) else {
                    return Task::none();
                };
                self.detail = None;
                self.tabs.select(RULES_TAB, &ctx.clock);
                self.rule_editor = Some(RuleEditor::edit(rule, &self.lookups));
                Task::batch([self.reload_lookups(), self.reload_rule_activity()])
            }
            Message::DeleteRule(id) => {
                Task::perform(self.client.clone().delete_rule(id), Message::RuleDeleted)
            }
            Message::Rule(edit) => {
                if let Some(editor) = &mut self.rule_editor {
                    editor.apply(edit, &self.lookups);
                }
                Task::none()
            }
            Message::SaveRule => self.save_rule(),
            Message::RuleSaved(result) => {
                match result {
                    Ok(()) => {
                        self.rule_editor = None;
                        ctx.toast(ToastOptions::success("Rule saved"));
                        return self.reload_rules();
                    }
                    Err(failure) => {
                        if let Some(editor) = &mut self.rule_editor {
                            ctx.toast_failure("Could not save the rule", &failure);
                            editor.on_save_failed(failure);
                        }
                    }
                }
                Task::none()
            }
            Message::RuleDeleted(result) => match result {
                Ok(()) => {
                    ctx.toast(ToastOptions::success("Rule deleted"));
                    self.reload_rules()
                }
                Err(failure) => {
                    ctx.toast_failure("Could not delete the rule", &failure);
                    Task::none()
                }
            },
            Message::CloseRuleEditor => {
                if self.rule_editor.as_ref().is_some_and(|e| !e.is_saving()) {
                    self.rule_editor = None;
                }
                Task::none()
            }

            Message::AddChannel => {
                self.channel_form = Some(ChannelForm::blank());
                Task::none()
            }
            Message::EditChannel(id) => {
                if let Some(view) = self.channels.iter().find(|view| view.config.id == id) {
                    self.channel_form = Some(ChannelForm::edit(view));
                }
                Task::none()
            }
            Message::DeleteChannel(id) => Task::perform(
                self.client.clone().delete_channel(id),
                Message::ChannelDeleted,
            ),
            Message::Channel(edit) => {
                if let Some(form) = &mut self.channel_form {
                    form.apply(edit);
                }
                Task::none()
            }
            Message::SaveChannel => self.save_channel(),
            Message::ChannelSaved(result) => self.on_channel_saved(result, ctx),
            Message::SaveChannelSecret => self.save_channel_secret(),
            Message::ChannelSecretSaved(result) => self.on_channel_secret_saved(result, ctx),
            Message::TestChannel => {
                let Some(form) = &mut self.channel_form else {
                    return Task::none();
                };
                form.testing = true;
                Task::perform(
                    self.client.clone().test_channel(form.id().to_owned()),
                    Message::ChannelTested,
                )
            }
            Message::ChannelTested(result) => {
                if let Some(form) = &mut self.channel_form {
                    form.testing = false;
                }
                match result {
                    Ok(()) => {
                        ctx.toast(
                            ToastOptions::success("Check the channel for the test notification.")
                                .title("Test sent"),
                        );
                    }
                    Err(failure) => {
                        ctx.toast_failure("Test failed", &failure);
                    }
                }
                Task::none()
            }
            Message::ChannelDeleted(result) => match result {
                Ok(()) => {
                    ctx.toast(ToastOptions::success("Channel deleted"));
                    Task::perform(self.client.clone().channels(), Message::ChannelsLoaded)
                }
                Err(failure) => {
                    ctx.toast_failure("Could not delete the channel", &failure);
                    Task::none()
                }
            },
            Message::CloseChannelForm => {
                if self.channel_form.as_ref().is_some_and(|f| !f.is_saving()) {
                    self.channel_form = None;
                }
                Task::none()
            }

            Message::QuietHours(edit) => {
                self.quiet_form.apply(edit);
                Task::none()
            }
            Message::SaveQuietHours => {
                let Some(value) = self.quiet_form.to_value() else {
                    return Task::none();
                };
                self.quiet_form.saving = true;
                self.quiet_form.error = None;
                Task::perform(
                    self.client.clone().set_quiet_hours(value),
                    Message::QuietHoursSaved,
                )
            }
            Message::QuietHoursSaved(result) => {
                self.quiet_form.saving = false;
                match result {
                    Ok(()) => self.quiet_form.saved = true,
                    Err(failure) => self.quiet_form.error = Some(failure),
                }
                Task::none()
            }
        }
    }

    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        view::screen(self, ctx)
    }

    pub fn subscription(&self, ctx: &AppCtx) -> Subscription<Message> {
        let connected = matches!(
            ctx.connection,
            uplink_proto::client::ConnectionStatus::Connected { .. }
        );
        let animating = self.tabs.is_animating(&ctx.clock)
            || (self.busy() && Spinner::is_animating(&ctx.clock));
        let escape = if self.rule_editor.is_some()
            || self.channel_form.is_some()
            || self.snooze_dialog.is_some()
            || self.detail.is_some()
        {
            iced::event::listen_with(editor_key_pressed)
        } else {
            Subscription::none()
        };
        Subscription::batch([
            Subscription::run_with(connected, connection_changes),
            frames(animating).map(Message::Frame),
            escape,
        ])
    }

    fn on_connected(&mut self, ctx: &mut AppCtx) -> Task<Message> {
        let _guard = ctx.runtime.enter();
        if let Some(id) = self.lifecycle_sub.take() {
            self.client.unsubscribe(id);
        }
        self.lifecycle_sub = self.client.subscribe_lifecycle(OWNER);
        Task::batch([
            self.reload_alerts(),
            self.reload_rules(),
            Task::perform(self.client.clone().channels(), Message::ChannelsLoaded),
            Task::perform(self.client.clone().quiet_hours(), Message::QuietHoursLoaded),
        ])
    }

    fn on_pillar(&mut self, event: PillarEvent) -> Task<Message> {
        if self.lifecycle_sub != Some(event.subscription) {
            return Task::none();
        }
        match StreamMessage::parse(&event.data) {
            StreamMessage::Event(Event::Fired(_) | Event::Resolved(_)) => self.reload_alerts(),
            _ => Task::none(),
        }
    }

    /// Records the outcome of a configuration read and returns its value.
    fn accept<T>(&mut self, result: Result<T, Failure>) -> Option<T> {
        match result {
            Ok(value) => {
                self.availability = Availability::Ready;
                Some(value)
            }
            Err(failure) if failure.is_unavailable() || failure == Failure::Denied => {
                self.availability = Availability::Unavailable(failure.message());
                None
            }
            Err(failure) => {
                if self.availability != Availability::Ready {
                    self.availability = Availability::Error(failure.message());
                }
                None
            }
        }
    }

    fn reload_rules(&self) -> Task<Message> {
        Task::batch([
            Task::perform(self.client.clone().rules(), Message::RulesLoaded),
            self.reload_rule_activity(),
        ])
    }

    fn reload_rule_activity(&self) -> Task<Message> {
        Task::perform(
            self.client.clone().rule_activity(),
            Message::RuleActivityLoaded,
        )
    }

    /// Whether a metric rule's reading has not reported since the service
    /// started; unknown activity never flags a rule.
    pub fn rule_has_no_data(&self, rule: &Rule) -> bool {
        matches!(
            rule.kind,
            uplink_proto::alerts::RuleKind::MetricThreshold { .. }
        ) && self.rule_activity.as_ref().is_some_and(|all| {
            all.iter()
                .any(|a| a.rule_id == rule.id && a.last_matched_unix_ms.is_none())
        })
    }

    fn reload_alerts(&self) -> Task<Message> {
        Task::perform(load_alerts(self.client.clone()), Message::AlertsLoaded)
    }

    fn reload_lookups(&self) -> Task<Message> {
        Task::batch([
            Task::perform(self.client.clone().series_options(), Message::SeriesLoaded),
            Task::perform(self.client.clone().app_options(), Message::AppsLoaded),
            Task::perform(self.client.clone().target_options(), Message::TargetsLoaded),
        ])
    }

    fn sync_lookups(&mut self) {
        if let Some(editor) = &mut self.rule_editor {
            editor.sync_lookups(&self.lookups);
        }
    }

    fn save_rule(&mut self) -> Task<Message> {
        let Some(editor) = &mut self.rule_editor else {
            return Task::none();
        };
        let Some(rule) = editor.begin_save() else {
            return Task::none();
        };
        Task::perform(self.client.clone().upsert_rule(rule), Message::RuleSaved)
    }

    fn save_channel(&mut self) -> Task<Message> {
        let Some(form) = &mut self.channel_form else {
            return Task::none();
        };
        if !form.can_save() {
            return Task::none();
        }
        let config = form.begin_save();
        Task::perform(
            self.client.clone().upsert_channel(config),
            Message::ChannelSaved,
        )
    }

    fn on_channel_saved(&mut self, result: Result<(), Failure>, ctx: &mut AppCtx) -> Task<Message> {
        let Some(form) = &mut self.channel_form else {
            return Task::none();
        };
        let was_new = form.is_new();
        form.finish_save(result.clone());
        match result {
            Ok(()) => {
                let reload = Task::perform(self.client.clone().channels(), Message::ChannelsLoaded);
                let Some(command) = form.secret_command().filter(|_| was_new) else {
                    self.channel_form = None;
                    ctx.toast(ToastOptions::success("Channel saved"));
                    return reload;
                };
                // The agent only accepts a secret for a channel that exists, so it follows the
                // create; the dialog closes once both have succeeded.
                form.mark_created();
                form.completing_create = true;
                form.secret_saving = true;
                form.secret_error = None;
                Task::batch([
                    reload,
                    Task::perform(
                        self.client.clone().configure(command),
                        Message::ChannelSecretSaved,
                    ),
                ])
            }
            Err(failure) => {
                ctx.toast_failure("Could not save the channel", &failure);
                Task::none()
            }
        }
    }

    fn on_channel_secret_saved(
        &mut self,
        result: Result<(), Failure>,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        let Some(form) = &mut self.channel_form else {
            return Task::none();
        };
        form.secret_saving = false;
        form.clear_secret_input();
        let completing = std::mem::take(&mut form.completing_create);
        match result {
            Ok(()) if completing => {
                self.channel_form = None;
                ctx.toast(ToastOptions::success("Channel saved"));
            }
            Ok(()) => {
                form.secret_error = None;
                form.refresh_pending = true;
                form.apply(ChannelEdit::ReplaceSecret(false));
                ctx.toast(ToastOptions::success("Credentials saved"));
            }
            Err(failure) => {
                ctx.toast_failure("Could not save the credentials", &failure);
                form.secret_error = Some(failure);
                return Task::none();
            }
        }
        Task::perform(self.client.clone().channels(), Message::ChannelsLoaded)
    }

    fn save_channel_secret(&mut self) -> Task<Message> {
        let Some(form) = &mut self.channel_form else {
            return Task::none();
        };
        let Some(command) = form.secret_command() else {
            return Task::none();
        };
        form.secret_saving = true;
        form.secret_error = None;
        Task::perform(
            self.client.clone().configure(command),
            Message::ChannelSecretSaved,
        )
    }

    /// Takes the stored-field display of an open channel form from a fresh channel list.
    fn refresh_channel_form(&mut self) {
        let Some(form) = &mut self.channel_form else {
            return;
        };
        if !form.refresh_pending {
            return;
        }
        if let Some(view) = self
            .channels
            .iter()
            .find(|view| view.config.id == form.id())
        {
            form.refresh_from(view);
        }
    }

    fn close_editors(&mut self) {
        if self.snooze_dialog.take().is_some() {
            self.snooze_for = None;
            return;
        }
        if self.rule_editor.as_ref().is_some_and(|e| !e.is_saving()) {
            self.rule_editor = None;
        } else if self.channel_form.as_ref().is_some_and(|f| !f.is_saving()) {
            self.channel_form = None;
        } else if self.rule_editor.is_none() && self.channel_form.is_none() {
            self.detail = None;
        }
    }
}

async fn load_alerts(client: AlertsClient) -> LoadedAlerts {
    let active = client.clone().alerts(Some(AlertState::Firing)).await?;
    let history = client.alerts(None).await?;
    Ok((active, history))
}

/// Escape closes the open editor; Enter commits typed picker text unless a widget already used it.
fn editor_key_pressed(
    event: iced::Event,
    status: iced::event::Status,
    _window: iced::window::Id,
) -> Option<Message> {
    match event {
        iced::Event::Keyboard(keyboard::Event::KeyPressed { key, .. })
            if modal::is_escape(&key) =>
        {
            Some(Message::Escape)
        }
        iced::Event::Keyboard(keyboard::Event::KeyPressed {
            key: keyboard::Key::Named(keyboard::key::Named::Enter),
            ..
        }) if status == iced::event::Status::Ignored => Some(Message::Enter),
        _ => None,
    }
}

/// Emits the connection state once when the subscription starts and again whenever it flips.
fn connection_changes(connected: &bool) -> impl Stream<Item = Message> + use<> {
    stream::once(std::future::ready(Message::Connection(*connected))).chain(stream::pending())
}

#[cfg(test)]
mod tests {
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
    fn the_filter_applies_to_both_lists_and_survives_a_sub_tab_switch() {
        let (_runtime, mut ctx, mut state) = state();
        let _ = state.update(
            Message::AlertsLoaded(Ok((
                vec![record(1, "Disk full"), record(2, "CPU hot")],
                vec![
                    record(1, "Disk full"),
                    record(2, "CPU hot"),
                    record(3, "Disk slow"),
                ],
            ))),
            &mut ctx,
        );
        let _ = state.update(Message::Filter("disk".into()), &mut ctx);
        assert_eq!(state.visible_alerts().0.len(), 1);
        assert_eq!(state.visible_alerts().1, 2);

        let _ = state.update(Message::Tab(HISTORY_TAB), &mut ctx);
        assert_eq!(state.filter, "disk");
        let (shown, total) = state.visible_alerts();
        assert_eq!((shown.len(), total), (2, 3));
        assert_eq!(
            format::filter_count_text(&state.filter, shown.len(), total).as_deref(),
            Some("2 of 3")
        );

        let _ = state.update(Message::Filter("nothing".into()), &mut ctx);
        let (shown, total) = state.visible_alerts();
        assert!(shown.is_empty() && total == 3);
    }

    fn load_active(state: &mut State, ctx: &mut AppCtx, records: Vec<AlertRecord>) {
        let _ = state.update(Message::AlertsLoaded(Ok((records, Vec::new()))), ctx);
    }

    fn selected_ids(state: &State) -> Vec<i64> {
        state.effective_selection().iter().map(|r| r.id).collect()
    }

    fn three_alerts() -> Vec<AlertRecord> {
        vec![
            record(1, "Disk full"),
            record(2, "CPU hot"),
            record(3, "Disk slow"),
        ]
    }

    #[test]
    fn select_all_covers_only_the_visible_rows_and_unticks_on_a_partial_selection() {
        let (_runtime, mut ctx, mut state) = state();
        load_active(&mut state, &mut ctx, three_alerts());
        let _ = state.update(Message::Filter("disk".into()), &mut ctx);
        assert!(!state.all_visible_selected());
        let _ = state.update(Message::SelectAll(true), &mut ctx);
        assert_eq!(selected_ids(&state), vec![1, 3]);
        assert!(state.all_visible_selected());

        let _ = state.update(Message::ToggleSelected(3, false), &mut ctx);
        assert!(!state.all_visible_selected());
        let _ = state.update(Message::SelectAll(true), &mut ctx);
        let _ = state.update(Message::SelectAll(false), &mut ctx);
        assert!(state.selected.is_empty());

        let _ = state.update(Message::Filter("nothing".into()), &mut ctx);
        assert!(!state.all_visible_selected());
    }

    #[test]
    fn a_filter_change_drops_hidden_rows_for_good() {
        let (_runtime, mut ctx, mut state) = state();
        load_active(&mut state, &mut ctx, three_alerts());
        let _ = state.update(Message::SelectAll(true), &mut ctx);
        let _ = state.update(Message::Filter("disk".into()), &mut ctx);
        assert_eq!(state.acknowledge_ids(), vec![1, 3]);
        let _ = state.update(Message::Filter(String::new()), &mut ctx);
        assert_eq!(selected_ids(&state), vec![1, 3]);
    }

    #[test]
    fn a_reload_prunes_the_selection_to_alerts_still_active() {
        let (_runtime, mut ctx, mut state) = state();
        load_active(&mut state, &mut ctx, three_alerts());
        let _ = state.update(Message::SelectAll(true), &mut ctx);
        load_active(&mut state, &mut ctx, vec![record(2, "CPU hot")]);
        assert_eq!(selected_ids(&state), vec![2]);
        assert_eq!(state.selected.len(), 1);
    }

    fn acknowledged(id: i64) -> AlertRecord {
        let mut record = record(id, "acked");
        record.acknowledged_at_unix_ms = Some(5);
        record
    }

    #[test]
    fn unacknowledged_only_is_on_by_default_and_hides_acknowledged_rows() {
        let (_runtime, mut ctx, mut state) = state();
        assert!(state.unacknowledged_only);
        load_active(&mut state, &mut ctx, vec![record(1, "a"), acknowledged(2)]);
        let (shown, total) = state.visible_alerts();
        assert_eq!((shown.len(), total), (1, 2));
        assert_eq!(state.tab_items[ACTIVE_TAB], TabItem::new("Active (2)"));
        let _ = state.update(Message::SelectAll(true), &mut ctx);
        assert_eq!(selected_ids(&state), vec![1]);
    }

    #[test]
    fn turning_it_off_persists_and_shows_acknowledged_rows_and_on_removes_the_key() {
        let (_runtime, mut ctx, mut state) = state();
        load_active(&mut state, &mut ctx, vec![record(1, "a"), acknowledged(2)]);
        let _ = state.update(Message::UnacknowledgedOnly(false), &mut ctx);
        assert!(!ctx
            .ui
            .ui_state_bool(ALERTS_ACTIVE_UNACKNOWLEDGED_ONLY, true));
        assert_eq!(state.visible_alerts().0.len(), 2);
        assert!(!State::new(&ctx).unacknowledged_only);
        let _ = state.update(Message::UnacknowledgedOnly(true), &mut ctx);
        assert!(!ctx
            .ui
            .ui_state
            .contains_key(ALERTS_ACTIVE_UNACKNOWLEDGED_ONLY));
        assert_eq!(state.visible_alerts().0.len(), 1);
    }

    #[test]
    fn turning_it_on_drops_hidden_acknowledged_rows_from_the_selection() {
        let (_runtime, mut ctx, mut state) = state();
        let _ = state.update(Message::UnacknowledgedOnly(false), &mut ctx);
        load_active(&mut state, &mut ctx, vec![record(1, "a"), acknowledged(2)]);
        let _ = state.update(Message::SelectAll(true), &mut ctx);
        assert_eq!(selected_ids(&state), vec![1, 2]);
        let _ = state.update(Message::UnacknowledgedOnly(true), &mut ctx);
        assert_eq!(state.selected.len(), 1);
        assert_eq!(selected_ids(&state), vec![1]);
    }

    #[test]
    fn the_switch_does_not_touch_history() {
        let (_runtime, mut ctx, mut state) = state();
        let _ = state.update(
            Message::AlertsLoaded(Ok((Vec::new(), vec![acknowledged(9)]))),
            &mut ctx,
        );
        let _ = state.update(Message::Tab(HISTORY_TAB), &mut ctx);
        assert_eq!(state.visible_alerts().0.len(), 1);
    }

    #[test]
    fn the_acknowledge_set_skips_acknowledged_alerts() {
        let (_runtime, mut ctx, mut state) = state();
        let mut acked = record(2, "CPU hot");
        acked.acknowledged_at_unix_ms = Some(5);
        load_active(&mut state, &mut ctx, vec![record(1, "a"), acked]);
        let _ = state.update(Message::SelectAll(true), &mut ctx);
        assert_eq!(state.acknowledge_ids(), vec![1]);
        let _ = state.update(Message::ToggleSelected(1, false), &mut ctx);
        assert!(state.acknowledge_ids().is_empty());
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
                vec![1, 2, 3]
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
        let _ = state.update(
            Message::BulkFinished {
                op: BulkOp::Acknowledge,
                total: 3,
                outcome,
                reloaded: Ok((three_alerts(), Vec::new())),
            },
            &mut ctx,
        );
        assert!(state.bulk.is_none());
        assert!(state.selected.is_empty());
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
        });
        let outcome = BulkOutcome {
            done: 1,
            failed: vec![(2, Failure::Denied), (3, Failure::NotConnected)],
            failure: None,
        };
        let _ = state.update(
            Message::BulkFinished {
                op: BulkOp::Acknowledge,
                total: 3,
                outcome,
                reloaded: Ok((three_alerts(), Vec::new())),
            },
            &mut ctx,
        );
        assert_eq!(ctx.toasts.options().count(), 1);
        let toast = ctx.toasts.options().next().expect("toast");
        assert_eq!(toast.kind, ToastOptions::error("").kind);
        assert!(state.selected.is_empty());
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
        let _ = state.update(
            Message::BulkFinished {
                op: BulkOp::Unsnooze,
                total: 2,
                outcome,
                reloaded: Ok((Vec::new(), Vec::new())),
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
        let _ = state.update(
            Message::AlertsLoaded(Ok((three_alerts(), vec![record(9, "Old alert")]))),
            ctx,
        );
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
        assert_eq!(state.snooze_targets(), vec![2]);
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
        let _ = state.update(
            Message::BulkFinished {
                op: BulkOp::Acknowledge,
                total: 1,
                outcome,
                reloaded: Ok((three_alerts(), Vec::new())),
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
}
