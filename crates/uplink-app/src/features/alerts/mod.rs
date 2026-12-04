//! Alerts screen: active and historical alerts with acknowledge and snooze, the rule editor,
//! write-only notification channels with test-send, and quiet hours.

pub mod channel_form;
pub mod channel_kinds;
pub mod client;
pub mod field_help;
pub mod format;
pub mod options;
pub mod quiet_hours;
pub mod rule_editor;
pub mod rule_kinds;
pub mod rule_preview;
pub mod rule_validation;
mod view;

use std::collections::HashMap;
use std::time::Instant;

use iced::futures::{stream, Stream, StreamExt};
use iced::{keyboard, Element, Subscription, Task};
use uplink_proto::alerts::{
    AlertRecord, AlertState, ChannelView, Event, QuietHours, Rule, RuleActivity,
};

use self::channel_form::{ChannelEdit, ChannelForm};
use self::client::{AlertsClient, Failure, StreamMessage};
use self::format::{SnoozePreset, SNOOZE_PRESETS};
use self::options::{Lookups, PickOption};
use self::quiet_hours::{QuietHoursEdit, QuietHoursForm};
use self::rule_editor::{RuleEdit, RuleEditor};
use crate::kit::modal;
use crate::kit::tabs::{TabItem, TabsState};
use crate::kit::toast::ToastOptions;
use crate::motion::frames;
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::shell::pillar::PillarEvent;
use uplink_core::time::now_unix_ms;

const OWNER: &str = "alerts";
const ALERTS_TAB: usize = 0;
const RULES_TAB: usize = 1;
const CHANNELS_TAB: usize = 2;
const QUIET_HOURS_TAB: usize = 3;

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
    alert_tabs: TabsState,
    alert_tab_items: Vec<TabItem>,
    availability: Availability,
    active: Vec<AlertRecord>,
    history: Vec<AlertRecord>,
    rules: Vec<Rule>,
    /// `None` until the service answers, or when it predates match tracking.
    rule_activity: Option<Vec<RuleActivity>>,
    channels: Vec<ChannelView>,
    quiet_form: QuietHoursForm,
    lookups: Lookups,
    snooze_choices: HashMap<i64, SnoozePreset>,
    pending_alert: Option<i64>,
    /// One query shared by the Active and History lists.
    filter: String,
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
    AlertTab(usize),
    Filter(String),

    AlertsLoaded(Result<(Vec<AlertRecord>, Vec<AlertRecord>), Failure>),
    RulesLoaded(Result<Vec<Rule>, Failure>),
    RuleActivityLoaded(Result<Vec<RuleActivity>, Failure>),
    ChannelsLoaded(Result<Vec<ChannelView>, Failure>),
    QuietHoursLoaded(Result<QuietHours, Failure>),
    SeriesLoaded(Result<Vec<PickOption>, Failure>),
    AppsLoaded(Result<Vec<PickOption>, Failure>),
    TargetsLoaded(Result<Vec<PickOption>, Failure>),

    Acknowledge(i64),
    Snooze(i64),
    Unsnooze(i64),
    SnoozeChoice(i64, SnoozePreset),
    AlertActionDone(Result<(), Failure>),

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
            tabs: TabsState::new(ALERTS_TAB),
            tab_items: vec![
                TabItem::new("Alerts"),
                TabItem::new("Rules"),
                TabItem::new("Channels"),
                TabItem::new("Quiet hours"),
            ],
            alert_tabs: TabsState::new(0),
            alert_tab_items: vec![TabItem::new("Active (0)"), TabItem::new("History")],
            availability: Availability::Loading,
            active: Vec::new(),
            history: Vec::new(),
            rules: Vec::new(),
            rule_activity: None,
            channels: Vec::new(),
            quiet_form: QuietHoursForm::new(QuietHours::default()),
            lookups: Lookups::default(),
            snooze_choices: HashMap::new(),
            pending_alert: None,
            filter: String::new(),
            rule_editor: None,
            channel_form: None,
            lifecycle_sub: None,
        }
    }

    /// The records of the selected alerts sub-tab that match the filter, with the unfiltered count.
    pub fn visible_alerts(&self) -> (Vec<&AlertRecord>, usize) {
        let records = if self.alert_tabs.selected() == 0 {
            &self.active
        } else {
            &self.history
        };
        (
            format::filter_records(records, &self.rules, &self.filter),
            records.len(),
        )
    }

    /// The snooze duration picked for an alert row, defaulting to the shortest.
    pub fn snooze_choice(&self, alert_id: i64) -> SnoozePreset {
        self.snooze_choices
            .get(&alert_id)
            .copied()
            .unwrap_or(SNOOZE_PRESETS[0])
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
            Message::AlertTab(index) => {
                self.alert_tabs.select(index, &ctx.clock);
                Task::none()
            }
            Message::Filter(query) => {
                self.filter = query;
                Task::none()
            }

            Message::AlertsLoaded(result) => {
                match result {
                    Ok((active, history)) => {
                        self.alert_tab_items[0] =
                            TabItem::new(format!("Active ({})", active.len()));
                        self.active = active;
                        self.history = history;
                    }
                    Err(
                        failure @ (Failure::Failed(_)
                        | Failure::Rejected { .. }
                        | Failure::UnexpectedReply),
                    ) => {
                        ctx.toast_failure("Could not load alerts", &failure);
                    }
                    Err(_) => {}
                }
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

            Message::Acknowledge(id) => {
                self.pending_alert = Some(id);
                Task::perform(
                    self.client.clone().acknowledge(id),
                    Message::AlertActionDone,
                )
            }
            Message::Snooze(id) => {
                self.pending_alert = Some(id);
                let now = now_unix_ms();
                let until = self.snooze_choice(id).until_unix_ms(now);
                Task::perform(
                    self.client.clone().snooze(id, until),
                    Message::AlertActionDone,
                )
            }
            Message::Unsnooze(id) => {
                self.pending_alert = Some(id);
                Task::perform(self.client.clone().unsnooze(id), Message::AlertActionDone)
            }
            Message::SnoozeChoice(id, preset) => {
                self.snooze_choices.insert(id, preset);
                Task::none()
            }
            Message::AlertActionDone(result) => {
                self.pending_alert = None;
                if let Err(failure) = result {
                    ctx.toast_failure("Could not update the alert", &failure);
                }
                self.reload_alerts()
            }

            Message::AddRule => {
                self.rule_editor = Some(RuleEditor::blank(&self.lookups));
                self.reload_lookups()
            }
            Message::EditRule(id) => {
                let Some(rule) = self.rules.iter().find(|rule| rule.id == id) else {
                    return Task::none();
                };
                self.rule_editor = Some(RuleEditor::edit(rule, &self.lookups));
                self.reload_lookups()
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
        let animating =
            self.tabs.is_animating(&ctx.clock) || self.alert_tabs.is_animating(&ctx.clock);
        let escape = if self.rule_editor.is_some() || self.channel_form.is_some() {
            iced::event::listen_with(editor_key_pressed)
        } else {
            Subscription::none()
        };
        Subscription::batch([
            Subscription::run_with(connected, connection_changes),
            ctx.pillars.subscription_for(OWNER).map(Message::Pillar),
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
        let client = self.client.clone();
        Task::perform(
            async move {
                let active = client.clone().alerts(Some(AlertState::Firing)).await?;
                let history = client.alerts(None).await?;
                Ok((active, history))
            },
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
        if self.rule_editor.as_ref().is_some_and(|e| !e.is_saving()) {
            self.rule_editor = None;
        } else if self.channel_form.as_ref().is_some_and(|f| !f.is_saving()) {
            self.channel_form = None;
        }
    }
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
    fn the_screen_starts_loading_on_the_alerts_tab() {
        let (_runtime, _ctx, state) = state();
        assert_eq!(state.availability, Availability::Loading);
        assert_eq!(state.tabs.selected(), ALERTS_TAB);
        assert_eq!(state.snooze_choice(7), SNOOZE_PRESETS[0]);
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
    fn snooze_choices_are_remembered_per_alert() {
        let (_runtime, mut ctx, mut state) = state();
        let _ = state.update(Message::SnoozeChoice(3, SNOOZE_PRESETS[2]), &mut ctx);
        assert_eq!(state.snooze_choice(3), SNOOZE_PRESETS[2]);
        assert_eq!(state.snooze_choice(4), SNOOZE_PRESETS[0]);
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

        let _ = state.update(Message::AlertTab(1), &mut ctx);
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

    #[test]
    fn a_failed_delete_toasts_an_error() {
        let (_runtime, mut ctx, mut state) = state();
        let _ = state.update(Message::RuleDeleted(Err(Failure::Denied)), &mut ctx);
        let toast = ctx.toasts.options().next().expect("toast");
        assert_eq!(toast.kind, crate::kit::toast::ToastOptions::error("").kind);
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
