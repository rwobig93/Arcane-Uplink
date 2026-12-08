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
mod selection;
mod view;

use std::time::Instant;

use iced::futures::{stream, Stream, StreamExt};
use iced::{keyboard, Element, Subscription, Task};
use uplink_proto::alerts::{
    AlertFilter, AlertPage, AlertRecord, AlertState, ChannelView, Event, QuietHours, Rule,
    RuleActivity,
};

use self::channel_form::{ChannelEdit, ChannelForm};
use self::client::{
    AlertsClient, BulkOp, BulkOutcome, BulkTarget, Failure, StreamMessage, PAGE_SIZE,
};
use self::detail::{DetailModel, DetailOrigin};
use self::format::{bulk_summary, is_alert_snoozed, snooze_options, BulkProgress};
use self::options::{Lookups, PickOption};
use self::quiet_hours::{QuietHoursEdit, QuietHoursForm};
use self::rule_editor::{RuleEdit, RuleEditor};
use self::selection::{Banner, Selection};
use crate::config::keys::ALERTS_ACTIVE_UNACKNOWLEDGED_ONLY;
use crate::kit::modal;
use crate::kit::pager::PagerState;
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

/// Acting on more matching alerts than this asks for a confirmation first, since the rows
/// cannot all be seen.
const MATCHING_CONFIRM_ABOVE: usize = 100;

pub type LoadedAlerts = Result<AlertsReply, Failure>;

/// Which alert list a tab shows. History is read-only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertList {
    Active,
    History,
}

/// The request one list's page was loaded with; a reply for an outdated query is dropped.
#[derive(Debug, Clone, PartialEq)]
pub struct PageQuery {
    filter: AlertFilter,
    offset: u32,
}

#[derive(Debug, Clone)]
pub struct PagedAlerts {
    query: PageQuery,
    page: AlertPage,
}

/// One page of each list.
#[derive(Debug, Clone)]
pub struct AlertsReply {
    active: PagedAlerts,
    history: PagedAlerts,
}

/// One list: the rows of the current page and where that page sits in the filtered result.
#[derive(Debug)]
struct ListState {
    records: Vec<AlertRecord>,
    pager: PagerState,
    /// Alerts of the list before the text filter and the acknowledgement switch.
    unfiltered: usize,
}

impl ListState {
    fn new() -> Self {
        Self {
            records: Vec::new(),
            pager: PagerState::new(PAGE_SIZE as usize),
            unfiltered: 0,
        }
    }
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
    active: ListState,
    history: ListState,
    rules: Vec<Rule>,
    /// `None` until the service answers, or when it predates match tracking.
    rule_activity: Option<Vec<RuleActivity>>,
    channels: Vec<ChannelView>,
    quiet_form: QuietHoursForm,
    lookups: Lookups,
    /// The ticked Active rows; ids survive page changes, a filter change clears them.
    selection: Selection,
    /// The bulk bar asks to confirm acknowledging every matching alert.
    confirming: bool,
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
    /// Zero-based page of a list.
    Page(AlertList, usize),

    AlertsLoaded(LoadedAlerts),
    RulesLoaded(Result<Vec<Rule>, Failure>),
    RuleActivityLoaded(Result<Vec<RuleActivity>, Failure>),
    ChannelsLoaded(Result<Vec<ChannelView>, Failure>),
    QuietHoursLoaded(Result<QuietHours, Failure>),
    SeriesLoaded(Result<Vec<PickOption>, Failure>),
    AppsLoaded(Result<Vec<PickOption>, Failure>),
    TargetsLoaded(Result<Vec<PickOption>, Failure>),

    ToggleSelected(i64, bool),
    /// Ticks or unticks the rows of the current page.
    SelectAll(bool),
    /// Selects every alert the filter matches, across pages.
    SelectAllMatching,
    ClearSelection,
    AcknowledgeSelected,
    /// Confirms acknowledging all matching alerts.
    ConfirmAcknowledge,
    CancelConfirm,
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
            active: ListState::new(),
            history: ListState::new(),
            rules: Vec::new(),
            rule_activity: None,
            channels: Vec::new(),
            quiet_form: QuietHoursForm::new(QuietHours::default()),
            lookups: Lookups::default(),
            selection: Selection::default(),
            confirming: false,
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

    fn list(&self, list: AlertList) -> &ListState {
        match list {
            AlertList::Active => &self.active,
            AlertList::History => &self.history,
        }
    }

    fn list_mut(&mut self, list: AlertList) -> &mut ListState {
        match list {
            AlertList::Active => &mut self.active,
            AlertList::History => &mut self.history,
        }
    }

    /// What the agent is asked for to fill `list`: Active is the firing alerts, History all.
    fn list_filter(&self, list: AlertList) -> AlertFilter {
        let text = self.filter.trim();
        AlertFilter {
            state: (list == AlertList::Active).then_some(AlertState::Firing),
            unacknowledged_only: list == AlertList::Active && self.unacknowledged_only,
            text: (!text.is_empty()).then(|| text.to_owned()),
        }
    }

    fn page_query(&self, list: AlertList) -> PageQuery {
        PageQuery {
            filter: self.list_filter(list),
            offset: u32::try_from(self.list(list).pager.offset()).unwrap_or(u32::MAX),
        }
    }

    /// Whether the current page has rows and every one is ticked.
    fn all_page_selected(&self) -> bool {
        let rows = &self.active.records;
        !rows.is_empty() && rows.iter().all(|r| self.selection.contains(r.id))
    }

    /// How many alerts the selection covers.
    fn selection_count(&self) -> usize {
        self.selection.count(self.active.pager.total())
    }

    fn selection_banner(&self) -> Option<Banner> {
        Banner::of(
            &self.selection,
            self.all_page_selected(),
            self.active.records.len(),
            self.active.pager.total(),
        )
    }

    /// The alerts an acknowledge covers; acknowledged alerts on the page are left out.
    fn acknowledge_target(&self) -> Option<BulkTarget> {
        if let Some(filter) = self.selection.all_matching() {
            return Some(BulkTarget::Matching(AlertFilter {
                unacknowledged_only: true,
                ..filter.clone()
            }));
        }
        let ids: Vec<i64> = self
            .selection
            .ids()
            .iter()
            .copied()
            .filter(|id| {
                !self
                    .active
                    .records
                    .iter()
                    .any(|r| r.id == *id && r.acknowledged_at_unix_ms.is_some())
            })
            .collect();
        (!ids.is_empty()).then_some(BulkTarget::Ids(ids))
    }

    /// The selection as a bulk target, without the acknowledge exclusions.
    fn selection_target(&self) -> Option<BulkTarget> {
        if let Some(filter) = self.selection.all_matching() {
            return Some(BulkTarget::Matching(filter.clone()));
        }
        let ids: Vec<i64> = self.selection.ids().iter().copied().collect();
        (!ids.is_empty()).then_some(BulkTarget::Ids(ids))
    }

    /// Whether the Snooze button cancels instead: every selected alert is a snoozed one on the
    /// current page.
    fn selection_is_snoozed(&self, now: i64) -> bool {
        let ids = self.selection.ids();
        self.selection.all_matching().is_none()
            && !ids.is_empty()
            && ids.iter().all(|id| {
                self.active
                    .records
                    .iter()
                    .any(|r| r.id == *id && is_alert_snoozed(r, now))
            })
    }

    /// The snooze to run on confirm, or `None` while the dialog is closed or its draft invalid.
    fn snooze_request(&self, now: i64) -> Option<(BulkOp, BulkTarget)> {
        let draft = self.snooze_dialog.as_ref()?;
        let until_unix_ms = draft
            .until_unix_ms(&self.snooze_presets, SNOOZE_MAX_DAYS, now)
            .ok()?;
        Some((BulkOp::Snooze { until_unix_ms }, self.snooze_target()?))
    }

    /// The alerts the snooze dialog applies to.
    fn snooze_target(&self) -> Option<BulkTarget> {
        match self.snooze_for {
            Some(id) => self
                .active
                .records
                .iter()
                .any(|record| record.id == id)
                .then(|| BulkTarget::Ids(vec![id])),
            None => self.selection_target(),
        }
    }

    /// How many alerts the snooze dialog applies to.
    fn snooze_count(&self) -> usize {
        match self.snooze_for {
            Some(_) => 1,
            None => self.selection_count(),
        }
    }

    /// The record open in the detail dialog, looked up again in the list it came from.
    fn detail_record(&self) -> Option<&AlertRecord> {
        let (id, origin) = self.detail?;
        let records = match origin {
            DetailOrigin::Active => &self.active.records,
            DetailOrigin::History => &self.history.records,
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
        let task = self.start_bulk(op, BulkTarget::Ids(vec![id]));
        self.keep_selection = self.busy();
        task
    }

    fn start_bulk(&mut self, op: BulkOp, target: BulkTarget) -> Task<Message> {
        if self.busy() {
            return Task::none();
        }
        let (total, matching) = match &target {
            BulkTarget::Ids(ids) => (ids.len(), false),
            BulkTarget::Matching(_) => (self.active.pager.total(), true),
        };
        if total == 0 {
            return Task::none();
        }
        self.confirming = false;
        self.bulk = Some(BulkProgress {
            op,
            total,
            matching,
        });
        let client = self.client.clone();
        let queries = self.queries();
        Task::perform(
            async move {
                let outcome = client.clone().bulk(target, op).await;
                let reloaded = load_alerts(client, queries).await;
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

    fn queries(&self) -> [PageQuery; 2] {
        [
            self.page_query(AlertList::Active),
            self.page_query(AlertList::History),
        ]
    }

    /// Takes a reload's pages, skipping any whose request no longer matches the lists, and
    /// reloads when a page was skipped or the last page emptied out and the pager stepped back.
    fn apply_loaded(&mut self, result: LoadedAlerts, ctx: &mut AppCtx) -> Task<Message> {
        match result {
            Ok(reply) => {
                let mut reload = false;
                for (list, paged) in [
                    (AlertList::Active, reply.active),
                    (AlertList::History, reply.history),
                ] {
                    if paged.query != self.page_query(list) {
                        reload = true;
                        continue;
                    }
                    reload |= self.accept_page(list, paged.page);
                }
                if reload {
                    return self.reload_alerts();
                }
            }
            Err(
                failure
                @ (Failure::Failed(_) | Failure::Rejected { .. } | Failure::UnexpectedReply),
            ) => {
                ctx.toast_failure("Could not load alerts", &failure);
            }
            Err(_) => {}
        }
        Task::none()
    }

    /// Stores a page; returns whether the pager had to step back to an earlier page.
    fn accept_page(&mut self, list: AlertList, page: AlertPage) -> bool {
        let target = self.list_mut(list);
        let before = target.pager.page();
        target.pager.set_total(page.total as usize);
        target.unfiltered = page.unfiltered_total as usize;
        target.records = page.records;
        let clamped = target.pager.page() != before;
        if list == AlertList::Active {
            self.tab_items[ACTIVE_TAB] =
                TabItem::new(format!("Active ({})", page.unfiltered_total));
        }
        if clamped {
            self.selection.clear_matching();
        }
        clamped
    }

    /// The result changed shape (filter, switch or tab): back to the first page, selection gone.
    fn restart_lists(&mut self) -> Task<Message> {
        self.active.pager.reset();
        self.history.pager.reset();
        self.selection.clear();
        self.confirming = false;
        self.reload_alerts()
    }

    /// Moves a list to `page` and loads it; a different page ends an all-matching selection.
    fn go_to_page(&mut self, list: AlertList, page: usize) -> Task<Message> {
        let target = self.list_mut(list);
        let before = target.pager.page();
        target.pager.go_to(page);
        if target.pager.page() == before {
            return Task::none();
        }
        self.selection.clear_matching();
        self.confirming = false;
        self.reload_alerts()
    }

    fn on_bulk_finished(
        &mut self,
        op: BulkOp,
        total: usize,
        outcome: BulkOutcome,
        reloaded: LoadedAlerts,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        let reload = self.apply_loaded(reloaded, ctx);
        if !std::mem::take(&mut self.keep_selection) {
            self.selection.clear();
        }
        // A filter-based run does not know its size upfront, so it reports what the agent did.
        let matching = self.bulk.is_some_and(|progress| progress.matching);
        let seen = outcome.done + outcome.failed.len();
        let total = if matching && seen > 0 { seen } else { total };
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
        reload
    }

    fn acknowledge(&mut self, confirmed: bool) -> Task<Message> {
        if self.busy() {
            return Task::none();
        }
        let Some(target) = self.acknowledge_target() else {
            return Task::none();
        };
        let wide = matches!(target, BulkTarget::Matching(_))
            && self.active.pager.total() > MATCHING_CONFIRM_ABOVE;
        if wide && !confirmed {
            self.confirming = true;
            return Task::none();
        }
        self.start_bulk(BulkOp::Acknowledge, target)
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
                let changed = self.tabs.selected() != index;
                self.tabs.select(index, &ctx.clock);
                if index == RULES_TAB {
                    return self.reload_rule_activity();
                }
                if changed {
                    // Coming back to Active starts at its first page again.
                    return self.go_to_page(AlertList::Active, 0);
                }
                Task::none()
            }
            Message::Filter(query) => {
                self.filter = query;
                self.restart_lists()
            }
            Message::UnacknowledgedOnly(on) => {
                self.unacknowledged_only = on;
                ctx.set_ui_state(
                    ALERTS_ACTIVE_UNACKNOWLEDGED_ONLY,
                    on,
                    UNACKNOWLEDGED_ONLY_DEFAULT,
                );
                self.restart_lists()
            }
            Message::Page(list, page) => self.go_to_page(list, page),

            Message::AlertsLoaded(result) => self.apply_loaded(result, ctx),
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
                self.selection.toggle(id, on);
                self.confirming = false;
                Task::none()
            }
            Message::SelectAll(on) => {
                let ids = self.active.records.iter().map(|r| r.id);
                self.selection.set_page(ids, on);
                self.confirming = false;
                Task::none()
            }
            Message::SelectAllMatching => {
                if matches!(self.selection_banner(), Some(Banner::PageSelected { .. })) {
                    self.selection
                        .select_matching(self.list_filter(AlertList::Active));
                    self.confirming = false;
                }
                Task::none()
            }
            Message::ClearSelection => {
                self.selection.clear();
                self.confirming = false;
                Task::none()
            }
            Message::AcknowledgeSelected => self.acknowledge(false),
            Message::ConfirmAcknowledge => self.acknowledge(self.confirming),
            Message::CancelConfirm => {
                self.confirming = false;
                Task::none()
            }
            Message::SnoozeSelected => {
                if self.busy() {
                    return Task::none();
                }
                if self.selection_is_snoozed(now_unix_ms()) {
                    return match self.selection_target() {
                        Some(target) => self.start_bulk(BulkOp::Unsnooze, target),
                        None => Task::none(),
                    };
                }
                if !self.selection.is_empty() {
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
                let Some((op, target)) = self.snooze_request(now_unix_ms()) else {
                    return Task::none();
                };
                self.snooze_dialog = None;
                if let Some(id) = self.snooze_for.take() {
                    return self.start_detail_run(op, id);
                }
                self.start_bulk(op, target)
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
                    DetailOrigin::Active => &self.active.records,
                    DetailOrigin::History => &self.history.records,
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
            } => self.on_bulk_finished(op, total, outcome, reloaded, ctx),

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
        Task::perform(
            load_alerts(self.client.clone(), self.queries()),
            Message::AlertsLoaded,
        )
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

async fn load_alerts(client: AlertsClient, queries: [PageQuery; 2]) -> LoadedAlerts {
    let [active, history] = queries;
    let fetch = |query: PageQuery| {
        let client = client.clone();
        async move {
            let page = client
                .alerts_page(query.filter.clone(), query.offset, PAGE_SIZE)
                .await?;
            Ok::<_, Failure>(PagedAlerts { query, page })
        }
    };
    Ok(AlertsReply {
        active: fetch(active).await?,
        history: fetch(history).await?,
    })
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
        let _ = state.update(Message::UnacknowledgedOnly(false), &mut ctx);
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

    fn acknowledged(id: i64) -> AlertRecord {
        let mut record = record(id, "acked");
        record.acknowledged_at_unix_ms = Some(5);
        record
    }

    #[test]
    fn unacknowledged_only_is_on_by_default_and_the_tab_counts_every_firing_alert() {
        let (_runtime, mut ctx, mut state) = state();
        assert!(state.unacknowledged_only);
        let _ = load_pages(
            &mut state,
            &mut ctx,
            paged(vec![record(1, "a")], 1, 2),
            paged(vec![], 0, 0),
        );
        assert_eq!(state.tab_items[ACTIVE_TAB], TabItem::new("Active (2)"));
        assert_eq!(state.active.unfiltered, 2);
        assert_eq!(state.active.pager.total(), 1);
    }

    #[test]
    fn turning_it_off_persists_and_asks_for_acknowledged_rows_and_on_removes_the_key() {
        let (_runtime, mut ctx, mut state) = state();
        let _ = state.update(Message::UnacknowledgedOnly(false), &mut ctx);
        assert!(!ctx
            .ui
            .ui_state_bool(ALERTS_ACTIVE_UNACKNOWLEDGED_ONLY, true));
        assert!(!state.list_filter(AlertList::Active).unacknowledged_only);
        assert!(!State::new(&ctx).unacknowledged_only);
        let _ = state.update(Message::UnacknowledgedOnly(true), &mut ctx);
        assert!(!ctx
            .ui
            .ui_state
            .contains_key(ALERTS_ACTIVE_UNACKNOWLEDGED_ONLY));
        assert!(state.list_filter(AlertList::Active).unacknowledged_only);
    }

    #[test]
    fn the_acknowledge_set_skips_acknowledged_alerts_and_all_matching_asks_for_unacknowledged() {
        let (_runtime, mut ctx, mut state) = state();
        load_active(&mut state, &mut ctx, vec![record(1, "a"), acknowledged(2)]);
        let _ = state.update(Message::SelectAll(true), &mut ctx);
        assert_eq!(
            state.acknowledge_target(),
            Some(BulkTarget::Ids(vec![1])),
            "an acknowledged alert on the page is left out"
        );
        let _ = state.update(Message::ToggleSelected(1, false), &mut ctx);
        assert_eq!(state.acknowledge_target(), None);

        load_first_page(&mut state, &mut ctx, 25, 60);
        let _ = state.update(Message::UnacknowledgedOnly(false), &mut ctx);
        load_first_page(&mut state, &mut ctx, 25, 60);
        let _ = state.update(Message::SelectAll(true), &mut ctx);
        let _ = state.update(Message::SelectAllMatching, &mut ctx);
        let Some(BulkTarget::Matching(filter)) = state.acknowledge_target() else {
            panic!("expected a filter-based target");
        };
        assert!(filter.unacknowledged_only);
        assert_eq!(filter.state, Some(AlertState::Firing));
        assert!(matches!(
            state.selection_target(),
            Some(BulkTarget::Matching(f)) if !f.unacknowledged_only
        ));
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
}
