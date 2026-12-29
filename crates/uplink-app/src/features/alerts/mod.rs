//! Alerts screen: active and historical alerts with acknowledge and snooze, the rule editor,
//! write-only notification channels with test-send, and quiet hours.

mod actions;
pub mod channel_form;
pub mod channel_kinds;
pub mod client;
mod detail;
pub mod field_help;
pub mod format;
mod list_state;
pub mod options;
pub mod quiet_hours;
pub mod rule_editor;
pub mod rule_kinds;
pub mod rule_preview;
pub mod rule_validation;
mod selection;
mod view;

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
use crate::kit::action_dialog::ConfirmDialog;
use crate::kit::modal;
use crate::kit::pager::PagerState;
use crate::kit::snooze_dialog::{SnoozeDraft, SnoozeMessage, SnoozeOption};
use crate::kit::spinner::Spinner;
use crate::kit::tabs::{TabItem, TabsState};
use crate::kit::toast::ToastOptions;
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::shell::pillar::PillarEvent;
use crate::shell::selection::{name_matches, Progress, Selection as DeepSelection};
use uplink_core::time::now_unix_ms;

pub(crate) const OWNER: &str = "alerts";
const ACTIVE_TAB: usize = 0;
const HISTORY_TAB: usize = 1;
const RULES_TAB: usize = 2;
const CHANNELS_TAB: usize = 3;
const QUIET_HOURS_TAB: usize = 4;
/// Deep-link names of the tabs, in tab order.
pub const TAB_SLUGS: [&str; 5] = ["active", "history", "rules", "channels", "quiet-hours"];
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

/// The rule or channel a delete confirmation is open for, by id.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PendingDelete {
    Rule(String),
    Channel(String),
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
    pending_delete: Option<PendingDelete>,
    rule_editor: Option<RuleEditor>,
    channel_form: Option<ChannelForm>,
    lifecycle_sub: Option<u64>,
}

#[derive(Debug, Clone)]
pub enum Message {
    /// The agent connection came up (`true`) or went away.
    Connection(bool),
    Pillar(PillarEvent),
    Escape,
    /// Enter pressed while an editor is open.
    Enter,
    Tab(usize),
    /// A notification or tray click arrived: show the Active tab.
    ShowPrimary,
    Filter(String),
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
    /// Asks to confirm deleting the rule.
    DeleteRule(String),
    ConfirmDelete,
    CancelDelete,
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
    /// An open dialog or editor, a delete or bulk run, or unsaved quiet hours.
    pub fn blocks_restart(&self) -> bool {
        self.rule_editor.is_some()
            || self.channel_form.is_some()
            || self.pending_delete.is_some()
            || self.snooze_dialog.is_some()
            || self.confirming
            || self.bulk.is_some()
            || self.detail.is_some()
            || self.quiet_form.has_draft()
    }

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
            pending_delete: None,
            rule_editor: None,
            channel_form: None,
            lifecycle_sub: None,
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
            Message::ShowPrimary => self.update(Message::Tab(ACTIVE_TAB), ctx),
            Message::Filter(query) => {
                self.filter = query;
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
            Message::DeleteRule(id) => self.ask_delete(PendingDelete::Rule(id)),
            Message::ConfirmDelete => match self.pending_delete.take() {
                Some(PendingDelete::Rule(id)) => {
                    Task::perform(self.client.clone().delete_rule(id), Message::RuleDeleted)
                }
                Some(PendingDelete::Channel(id)) => Task::perform(
                    self.client.clone().delete_channel(id),
                    Message::ChannelDeleted,
                ),
                None => Task::none(),
            },
            Message::CancelDelete => {
                self.pending_delete = None;
                Task::none()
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
            Message::DeleteChannel(id) => self.ask_delete(PendingDelete::Channel(id)),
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

    /// Opens the editor of the rule a deep link names (`edit=<rule name>`) once the rules loaded.
    pub fn apply_selection(
        &mut self,
        selection: &DeepSelection,
        ctx: &mut AppCtx,
    ) -> Progress<Message> {
        let Some(name) = selection.get("edit") else {
            return Progress::done(Task::none());
        };
        if self.rules.is_empty() {
            return Progress::waiting();
        }
        let Some(id) = self
            .rules
            .iter()
            .find(|rule| name_matches(&rule.name, name))
            .map(|rule| rule.id.clone())
        else {
            tracing::info!(rule = name, "a deep link names a rule that does not exist");
            return Progress::done(Task::none());
        };
        Progress::done(self.update(Message::EditRule(id), ctx))
    }

    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        view::screen(self, ctx)
    }

    pub fn dialog<'a>(&'a self, ctx: &ViewCtx) -> Option<Element<'a, Message>> {
        view::dialog(self, ctx)
    }

    #[cfg(test)]
    pub fn open_test_dialog(&mut self) -> Message {
        self.channel_form = Some(ChannelForm::blank());
        Message::CloseChannelForm
    }

    pub fn subscription(&self, ctx: &AppCtx) -> Subscription<Message> {
        let connected = matches!(
            ctx.connection,
            uplink_proto::client::ConnectionStatus::Connected { .. }
        );
        let escape = if self.pending_delete.is_some()
            || self.rule_editor.is_some()
            || self.channel_form.is_some()
            || self.snooze_dialog.is_some()
            || self.detail.is_some()
        {
            iced::event::listen_with(editor_key_pressed)
        } else {
            Subscription::none()
        };
        Subscription::batch([
            Subscription::run_with((connected, ctx.unconfirmed_changes), connection_changes),
            escape,
        ])
    }

    /// Whether the tab indicator or a busy spinner moves.
    pub fn wants_frames(&self, ctx: &AppCtx) -> bool {
        self.tabs.is_animating(&ctx.clock) || (self.busy() && Spinner::is_animating(&ctx.clock))
    }
}

impl State {
    fn ask_delete(&mut self, target: PendingDelete) -> Task<Message> {
        self.pending_delete = Some(target);
        if self.delete_dialog().is_none() {
            self.pending_delete = None;
            return Task::none();
        }
        ConfirmDialog::focus_cancel()
    }

    /// The confirmation of the pending delete, naming what goes with it.
    fn delete_dialog(&self) -> Option<ConfirmDialog> {
        match self.pending_delete.as_ref()? {
            PendingDelete::Rule(id) => {
                let rule = self.rules.iter().find(|rule| &rule.id == id)?;
                let mut dialog =
                    ConfirmDialog::new(format!("Delete rule {}?", rule.name), "Delete rule");
                dialog
                    .lines
                    .push("Its active alerts clear without a notification.".to_owned());
                Some(dialog)
            }
            PendingDelete::Channel(id) => {
                let view = self.channels.iter().find(|view| &view.config.id == id)?;
                let mut dialog = ConfirmDialog::new(
                    format!("Delete channel {}?", view.config.name),
                    "Delete channel",
                );
                let tag = channel_kinds::ChannelKindTag::of(&view.config.kind);
                if tag.has_secret() && view.secret_set {
                    dialog
                        .lines
                        .push(format!("Its saved {} is deleted too.", tag.secret_noun()));
                }
                let users: Vec<&str> = self
                    .rules
                    .iter()
                    .filter(|rule| rule.channels.contains(id))
                    .map(|rule| rule.name.as_str())
                    .collect();
                dialog.lines.push(if users.is_empty() {
                    "No rules use this channel.".to_owned()
                } else {
                    format!("Rules that use this channel: {}.", users.join(", "))
                });
                Some(dialog)
            }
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
    if modal::escape_pressed(&event, status) {
        return Some(Message::Escape);
    }
    match event {
        iced::Event::Keyboard(keyboard::Event::KeyPressed {
            key: keyboard::Key::Named(keyboard::key::Named::Enter),
            ..
        }) if status == iced::event::Status::Ignored => Some(Message::Enter),
        _ => None,
    }
}

/// Emits the connection state once when the subscription starts, whenever it flips and after a
/// change that was not confirmed.
fn connection_changes(key: &(bool, u64)) -> impl Stream<Item = Message> + use<> {
    stream::once(std::future::ready(Message::Connection(key.0))).chain(stream::pending())
}

#[cfg(test)]
mod tests;
