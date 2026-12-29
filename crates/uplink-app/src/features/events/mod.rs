//! Events screen: the unified event log with filters, live updates and per-user read state.

mod client;
mod detail;
mod exclude;
mod fields;
mod lib;
mod menu;
mod timeline;
pub mod types;
pub mod unread;
mod view;

use std::collections::HashMap;

use iced::futures::{stream, Stream, StreamExt};
use iced::{Element, Subscription, Task};
use uplink_host::shell_actions::{Outcome, ShellActionError, ShellActions};
use uplink_proto::client::ConnectionStatus;
use uplink_proto::events::{Criticality, Event, EventListQuery, EventRecord, EventSettings};
use uplink_proto::query::TimeRange;

pub use self::client::{EventsClient, Failure, StreamMessage};
use self::detail::{
    Detail, ExclusionChange, ExclusionSaved, ExclusionState, ExclusionTarget, FieldAction,
};
use self::exclude::ExcludeDialog;
use self::lib::VisibleRows;
pub use self::lib::{EventFilter, EventLog, GoToTarget, KindGroup};
use self::timeline::TimelineState;
use crate::copy::event_kind_label;
use crate::features::settings::exclusion_patterns_supported;
use crate::features::Route;
use crate::format::ExportFormat;
use crate::kit::collapsible::UiStateToggle;
use crate::kit::context_area::ContextTrigger;
use crate::kit::export::{save_export, ExportOutcome};
use crate::kit::last_updated::now_ms;
use crate::kit::modal;
use crate::kit::range_picker::TimeRangePreset;
use crate::kit::tabs::{TabItem, TabsState};
use crate::kit::toast::ToastOptions;
use crate::motion::{Animate, Animated, Easing, MotionDuration};
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::shell::entity_menu::EntityMenuRequest;
use crate::shell::events_feed::FeedEvent;
use crate::shell::selection::{name_matches, Progress, Selection as DeepSelection};

const UNREAD_ONLY_DEFAULT: bool = false;
const LOG_TAB: usize = 0;
const TIMELINE_TAB: usize = 1;
const TYPES_TAB: usize = 2;
/// Deep-link names of the tabs, in tab order.
pub const TAB_SLUGS: [&str; 3] = ["log", "timeline", "types"];
const DAY_MS: i64 = 86_400_000;

/// What the page can currently show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    Loading,
    Ready,
    /// The agent does not serve event history right now.
    Unavailable(String),
    Error(String),
}

#[derive(Debug)]
pub struct State {
    client: EventsClient,
    tabs: TabsState,
    tab_items: Vec<TabItem>,
    types: types::TypesState,
    log: EventLog,
    filter: EventFilter,
    visible: VisibleRows,
    availability: Availability,
    has_more: bool,
    loading_more: bool,
    generation: u64,
    timeline: TimelineState,
    timeline_availability: Availability,
    timeline_generation: u64,
    detail: Option<Detail>,
    /// The pattern dialog of an exclusion, opened from the detail or a row menu.
    exclude: Option<ExcludeDialog>,
    /// Exports whose save dialog or write has not ended.
    exports: u32,
    highlights: HashMap<i64, Animated>,
}

#[derive(Debug, Clone)]
pub enum Message {
    /// The agent connection came up (`true`) or went away.
    Connection(bool),
    /// A message of the shell's shared events subscriptions.
    Feed(FeedEvent),
    Tab(usize),
    /// A notification or tray click arrived: show the first tab.
    ShowPrimary,
    Types(types::Message),
    ToggleGroup(KindGroup),
    MinCriticality(Option<Criticality>),
    UnreadOnly(bool),
    Search(String),
    ClearFilters,
    Loaded {
        generation: u64,
        more: bool,
        result: Result<Vec<EventRecord>, Failure>,
    },
    UnreadLoaded(Result<u32, Failure>),
    LoadMore,
    /// Opens the detail dialog for an event.
    Open(i64),
    CloseDetail,
    Escape,
    PathChecked {
        id: i64,
        available: bool,
        is_dir: bool,
    },
    OpenDirectory,
    DirectoryOpened(Result<Outcome, ShellActionError>),
    /// A button beside a field value: opens its page in the browser.
    FieldAction(FieldAction),
    LinkOpened(Result<(), ShellActionError>),
    CopyPath,
    CopyAll,
    /// Reply to the settings read made when the dialog opened.
    ExclusionChecked {
        id: i64,
        result: Result<EventSettings, Failure>,
    },
    /// The detail's exclude button: opens the pattern dialog.
    ExcludeEntity,
    Excluded {
        target: ExclusionTarget,
        result: Result<ExclusionSaved, Failure>,
    },
    ExcludeInput(String),
    ExcludeSave,
    ExcludeCancel,
    GoTo(GoToTarget),
    /// Opens the context menu of one event row.
    Menu(i64, ContextTrigger),
    /// Copies text a menu item prepared.
    CopyText(String),
    /// Shows a path of a menu item in the file manager.
    RevealPath(String),
    /// Opens the pattern dialog for the entity of a menu item.
    ExcludeTarget(ExclusionTarget),
    MarkAll,
    /// Flips one event between read and unread.
    ToggleRead(i64),
    Marked(Result<(), Failure>),
    Range(TimeRangePreset),
    Brushed(TimeRange),
    ClearSelection,
    ToggleSeries(usize),
    TimelineLoaded {
        generation: u64,
        result: Result<Vec<EventRecord>, Failure>,
    },
    Export(ExportFormat),
    Exported(ExportOutcome),
}

impl State {
    pub fn new(ctx: &AppCtx) -> Self {
        Self {
            client: EventsClient::new(ctx.host.clone()),
            tabs: TabsState::new(LOG_TAB),
            tab_items: vec![
                TabItem::new("Log"),
                TabItem::new("Timeline"),
                TabItem::new("Event types"),
            ],
            types: types::TypesState::new(),
            log: EventLog::default(),
            filter: EventFilter {
                unread_only: ctx.ui.ui_state_bool(
                    crate::config::keys::EVENTS_LOG_UNREAD_ONLY,
                    UNREAD_ONLY_DEFAULT,
                ),
                ..EventFilter::default()
            },
            visible: VisibleRows::default(),
            availability: Availability::Loading,
            has_more: false,
            loading_more: false,
            generation: 0,
            timeline: TimelineState::new(Self::now()),
            timeline_availability: Availability::Loading,
            timeline_generation: 0,
            detail: None,
            exclude: None,
            exports: 0,
            highlights: HashMap::new(),
        }
    }

    pub fn update(&mut self, message: Message, ctx: &mut AppCtx) -> Task<Message> {
        let task = match message {
            Message::Connection(true) => self.on_connected(),
            Message::Connection(false) => {
                if self.log.is_empty() {
                    self.availability = Availability::Unavailable(Failure::NotConnected.message());
                }
                Task::none()
            }
            Message::Feed(event) => self.on_feed(event, ctx),
            Message::Tab(index) => {
                self.tabs.select(index, &ctx.clock);
                if index == TYPES_TAB {
                    self.types.on_show(&self.client).map(Message::Types)
                } else {
                    Task::none()
                }
            }
            Message::ShowPrimary => {
                self.tabs.select(LOG_TAB, &ctx.clock);
                Task::none()
            }
            Message::Types(types::Message::Section(toggle)) => {
                if types::TypeGroup::is_option_key(&toggle.key) {
                    let default_open = types::TypeGroup::option_default_open(&toggle.key);
                    UiStateToggle::apply(ctx, &toggle, default_open);
                } else if let Some(group) = types::TypeGroup::ALL
                    .into_iter()
                    .find(|group| group.section_key() == toggle.key)
                {
                    UiStateToggle::apply(ctx, &toggle, group.section_default_open());
                }
                Task::none()
            }
            Message::Types(types::Message::ExpandAll) => {
                set_all_sections(ctx, true);
                Task::none()
            }
            Message::Types(types::Message::CollapseAll) => {
                set_all_sections(ctx, false);
                Task::none()
            }
            Message::Types(message) => self
                .types
                .update(message, &self.client, ctx)
                .map(Message::Types),
            Message::ToggleGroup(group) => {
                self.filter.toggle_group(group);
                self.reload()
            }
            Message::MinCriticality(min) => {
                self.filter.min_criticality = min;
                self.reload()
            }
            Message::UnreadOnly(on) => {
                self.filter.unread_only = on;
                ctx.set_ui_state(
                    crate::config::keys::EVENTS_LOG_UNREAD_ONLY,
                    on,
                    UNREAD_ONLY_DEFAULT,
                );
                self.reload()
            }
            Message::Search(text) => {
                self.filter.search = text;
                Task::none()
            }
            Message::ClearFilters => {
                self.filter = EventFilter::default();
                ctx.set_ui_state(
                    crate::config::keys::EVENTS_LOG_UNREAD_ONLY,
                    self.filter.unread_only,
                    UNREAD_ONLY_DEFAULT,
                );
                self.reload()
            }
            Message::Loaded {
                generation,
                more,
                result,
            } => {
                self.on_loaded(generation, more, result);
                Task::none()
            }
            Message::UnreadLoaded(result) => {
                if let Ok(count) = result {
                    self.log.set_unread(count);
                }
                Task::none()
            }
            Message::LoadMore => self.load_more(),
            Message::Open(id) => self.open_detail(id),
            Message::CloseDetail => {
                self.detail = None;
                self.exclude = None;
                Task::none()
            }
            Message::Escape => {
                if self.exclude.take().is_none() {
                    self.detail = None;
                }
                Task::none()
            }
            Message::PathChecked {
                id,
                available,
                is_dir,
            } => {
                if let Some(open) = self.detail.as_mut().filter(|open| open.id == id) {
                    open.path_available = available;
                    open.path_is_dir = available && is_dir;
                }
                Task::none()
            }
            Message::FieldAction(action) => match action.url(&ctx.url_builder()) {
                Ok(url) => Task::perform(ShellActions::open_url_async(url), Message::LinkOpened),
                Err(reason) => {
                    ctx.toast(ToastOptions::error(reason).title("Could not open the link"));
                    Task::none()
                }
            },
            Message::LinkOpened(result) => {
                if let Err(error) = result {
                    tracing::warn!(%error, "could not open the link");
                    ctx.toast(
                        ToastOptions::error(crate::copy::shell_action_failed(&error))
                            .title("Could not open the link"),
                    );
                }
                Task::none()
            }
            Message::OpenDirectory => match self.open_path() {
                Some(path) => {
                    Task::perform(ShellActions::reveal_async(path), Message::DirectoryOpened)
                }
                None => Task::none(),
            },
            Message::DirectoryOpened(result) => {
                match result {
                    Ok(Outcome::OpenedParentOnly) => {
                        ctx.toast(ToastOptions::info(
                            "The file manager could not select the file, so its folder was opened.",
                        ));
                    }
                    Ok(Outcome::Done) => {}
                    Err(error) => {
                        tracing::warn!(%error, "could not open the event directory");
                        ctx.toast(
                            ToastOptions::error(crate::copy::shell_action_failed(&error))
                                .title("Could not open the folder"),
                        );
                    }
                }
                Task::none()
            }
            Message::CopyPath => match self.open_path() {
                Some(path) => {
                    iced::clipboard::write(uplink_core::DisplayPath::normalise(&path).into_owned())
                }
                None => Task::none(),
            },
            Message::CopyAll => match self.open_record() {
                Some(record) => iced::clipboard::write(fields::copy_all(record)),
                None => Task::none(),
            },
            Message::ExclusionChecked { id, result } => {
                self.on_exclusion_checked(id, result);
                Task::none()
            }
            Message::ExcludeEntity => self.exclude_open_entity(ctx),
            Message::Excluded { target, result } => self.on_excluded(target, result, ctx),
            Message::ExcludeInput(text) => {
                if let Some(dialog) = self.exclude.as_mut().filter(|dialog| !dialog.saving) {
                    dialog.text = text;
                }
                Task::none()
            }
            Message::ExcludeSave => self.save_exclusion(),
            Message::ExcludeCancel => {
                self.exclude = None;
                Task::none()
            }
            Message::GoTo(target) => {
                self.detail = None;
                target.go(ctx);
                Task::none()
            }
            Message::Menu(id, trigger) => {
                self.open_menu(id, trigger, ctx);
                Task::none()
            }
            Message::CopyText(text) => iced::clipboard::write(text),
            Message::RevealPath(path) => {
                Task::perform(ShellActions::reveal_async(path), Message::DirectoryOpened)
            }
            Message::ExcludeTarget(target) => self.request_exclusion(target, ctx),
            Message::MarkAll => self.mark_all(),
            Message::ToggleRead(id) => self.toggle_read(id),
            Message::Marked(Ok(())) => {
                Task::perform(self.client.clone().unread_count(), Message::UnreadLoaded)
            }
            Message::Marked(Err(failure)) => {
                ctx.toast_failure("Could not update read state", &failure);
                Task::batch([
                    self.reload(),
                    Task::perform(self.client.clone().unread_count(), Message::UnreadLoaded),
                ])
            }
            Message::Range(preset) => {
                self.timeline.set_preset(preset, Self::now());
                self.load_timeline()
            }
            Message::Brushed(range) => {
                self.timeline.brush(range);
                Task::none()
            }
            Message::ClearSelection => {
                self.timeline.clear_selection();
                Task::none()
            }
            Message::ToggleSeries(index) => {
                self.timeline.toggle_series(index, &ctx.clock);
                Task::none()
            }
            Message::TimelineLoaded { generation, result } => {
                self.on_timeline_loaded(generation, result, ctx);
                Task::none()
            }
            Message::Export(format) => {
                self.exports += 1;
                Task::perform(
                    save_export(
                        self.timeline.export_table(),
                        "events-timeline".to_owned(),
                        format,
                    ),
                    Message::Exported,
                )
            }
            Message::Exported(outcome) => {
                self.exports = self.exports.saturating_sub(1);
                if let Some(toast) = outcome.toast() {
                    ctx.toast(toast);
                }
                Task::none()
            }
        };
        self.visible.refresh(
            &self.log,
            &self.filter,
            self.detail.as_ref().map(|open| open.id),
        );
        task
    }

    /// Whether a restart of the app would lose an open dialog, an export or an unsaved edit.
    pub fn blocks_restart(&self) -> bool {
        self.detail.is_some()
            || self.exclude.is_some()
            || self.exports > 0
            || self.types.blocks_restart()
    }

    /// Applies a deep link's selection to the tab that is showing: on the Log `search=<text>`
    /// and `open=first|<text>`, on Event types `expand=<group or type name>`.
    pub fn apply_selection(
        &mut self,
        selection: &DeepSelection,
        ctx: &mut AppCtx,
    ) -> Progress<Message> {
        match self.tabs.selected() {
            LOG_TAB => self.select_in_log(selection, ctx),
            TYPES_TAB => self.select_type(selection, ctx),
            _ => Progress::done(Task::none()),
        }
    }

    fn select_in_log(&mut self, selection: &DeepSelection, ctx: &mut AppCtx) -> Progress<Message> {
        let mut tasks = Vec::new();
        if let Some(text) = selection.get("search") {
            if self.filter.search != text {
                tasks.push(self.update(Message::Search(text.to_owned()), ctx));
            }
        }
        let Some(wanted) = selection.get("open") else {
            return Progress::done(Task::batch(tasks));
        };
        if self.availability == Availability::Loading || self.log.is_empty() {
            return Progress::step(Task::batch(tasks));
        }
        self.visible.refresh(
            &self.log,
            &self.filter,
            self.detail.as_ref().map(|open| open.id),
        );
        let wanted = wanted.to_lowercase();
        let first = selection.wants_first("open");
        let id = self
            .visible
            .rows(&self.log)
            .find(|record| {
                first
                    || record.title.to_lowercase().contains(&wanted)
                    || record.summary.to_lowercase().contains(&wanted)
            })
            .map(|record| record.id);
        match id {
            Some(id) => tasks.push(self.update(Message::Open(id), ctx)),
            None => tracing::info!(open = %wanted, "a deep link names no event in the log"),
        }
        Progress::done(Task::batch(tasks))
    }

    /// Opens the group section or the type options the name refers to, ignoring case.
    fn select_type(&mut self, selection: &DeepSelection, ctx: &mut AppCtx) -> Progress<Message> {
        let Some(name) = selection.get("expand") else {
            return Progress::done(Task::none());
        };
        if !self.types.editable() {
            return Progress::waiting();
        }
        let mut matched = false;
        for row in self.types.draft.rows() {
            let group_named = name_matches(row.group.label(), name);
            let kind_named = name_matches(&event_kind_label(&row.kind), name)
                || name_matches(&row.kind.id(), name);
            if group_named || kind_named {
                matched = true;
                ctx.set_ui_state(
                    row.group.section_key(),
                    true,
                    row.group.section_default_open(),
                );
            }
            if kind_named {
                ctx.set_ui_state(
                    &types::TypeGroup::option_key(&row.kind),
                    true,
                    row.group.default_open(),
                );
            }
        }
        if !matched {
            tracing::info!(expand = name, "a deep link names no event type or group");
        }
        Progress::done(Task::none())
    }

    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        view::screen(self, ctx)
    }

    /// The open dialogs, which the shell draws over the whole window.
    pub fn dialog<'a>(&'a self, ctx: &ViewCtx) -> Option<Element<'a, Message>> {
        view::dialog(self, ctx)
    }

    pub fn subscription(&self, ctx: &AppCtx) -> Subscription<Message> {
        let connected = matches!(
            ctx.connection,
            uplink_proto::client::ConnectionStatus::Connected { .. }
        );
        let escape = if self.detail.is_some() || self.exclude.is_some() {
            iced::event::listen_with(escape_pressed)
        } else {
            Subscription::none()
        };
        Subscription::batch([
            Subscription::run_with((connected, ctx.unconfirmed_changes), connection_changes),
            escape,
        ])
    }

    /// Whether the tab indicator, a new-row highlight or the Timeline chart moves, or events
    /// that arrived off-route wait for one rebuild. Nothing moves off-route.
    pub fn wants_frames(&self, ctx: &AppCtx) -> bool {
        ctx.route == Route::Events
            && (self.timeline.is_stale()
                || self.tabs.is_animating(&ctx.clock)
                || ctx.clock.any_active(
                    self.highlights
                        .values()
                        .map(|highlight| highlight as &dyn Animate)
                        .chain([self.timeline.chart() as &dyn Animate]),
                ))
    }

    /// Drops new-row highlights that finished fading and rebuilds a timeline that went stale
    /// while the page was off-route.
    pub fn on_frame(&mut self, ctx: &AppCtx) {
        let clock = ctx.clock;
        if ctx.route == Route::Events {
            self.timeline.flush(&clock);
        }
        self.highlights
            .retain(|_, highlight| highlight.is_animating(&clock));
    }

    /// Loads the page; the shell keeps the live subscriptions across reconnects.
    fn on_connected(&mut self) -> Task<Message> {
        let types = if self.tabs.selected() == TYPES_TAB {
            self.types.on_show(&self.client).map(Message::Types)
        } else {
            Task::none()
        };
        Task::batch([self.resync(), types])
    }

    /// Re-reads the rows and the unread count, e.g. after missed stream messages.
    fn resync(&mut self) -> Task<Message> {
        self.timeline.refresh_range(Self::now());
        Task::batch([
            self.reload(),
            self.load_timeline(),
            Task::perform(self.client.clone().unread_count(), Message::UnreadLoaded),
        ])
    }

    fn on_feed(&mut self, event: FeedEvent, ctx: &AppCtx) -> Task<Message> {
        match event {
            FeedEvent::Resync => self.resync(),
            FeedEvent::Stream(message) | FeedEvent::Unread(message) => {
                self.on_stream_message(message, ctx)
            }
        }
    }

    fn on_stream_message(&mut self, message: StreamMessage, ctx: &AppCtx) -> Task<Message> {
        match message {
            StreamMessage::Event(Event::Appended(record)) => {
                self.on_appended(record, ctx);
                let synced = self.log.take_pending_read_sync();
                if synced.is_empty() {
                    return Task::none();
                }
                Task::perform(self.client.clone().mark_read(synced), Message::Marked)
            }
            StreamMessage::Event(Event::UnreadCount(count)) => {
                self.log.set_unread(count);
                Task::none()
            }
            StreamMessage::Event(Event::ReadStateChanged) => {
                Task::batch([self.reload(), self.load_timeline()])
            }
            StreamMessage::Degraded(_) => {
                self.mark_unavailable(&Failure::NotConnected);
                Task::none()
            }
            StreamMessage::Error(failure) if failure.is_unavailable() => {
                self.mark_unavailable(&failure);
                Task::none()
            }
            StreamMessage::Error(_) | StreamMessage::Ignored => Task::none(),
        }
    }

    /// A stream that cannot be served only matters while the page has nothing to show.
    fn mark_unavailable(&mut self, failure: &Failure) {
        if self.log.is_empty() {
            self.availability = Availability::Unavailable(failure.message());
        }
    }

    fn on_appended(&mut self, record: EventRecord, ctx: &AppCtx) {
        let on_route = ctx.route == Route::Events;
        if self.timeline_availability == Availability::Ready
            && record.ts_unix_ms >= self.timeline.range().start_unix_ms
        {
            if on_route {
                self.timeline
                    .append(record.clone(), Self::now(), &ctx.clock);
            } else {
                self.timeline.append_deferred(record.clone(), Self::now());
            }
        }
        let id = record.id;
        let shown = self.filter.matches(&record);
        if !self.log.prepend(record) {
            return;
        }
        self.availability = Availability::Ready;
        if shown && on_route {
            let mut highlight = Animated::new(1.0, MotionDuration::Ambient, Easing::EaseOutCubic);
            highlight.set(0.0, &ctx.clock);
            self.highlights.insert(id, highlight);
        }
    }

    fn on_loaded(
        &mut self,
        generation: u64,
        more: bool,
        result: Result<Vec<EventRecord>, Failure>,
    ) {
        if generation != self.generation {
            return;
        }
        self.loading_more = false;
        match result {
            Ok(records) => {
                self.availability = Availability::Ready;
                self.has_more = records.len() >= lib::PAGE_SIZE as usize;
                if more {
                    self.log.extend_older(records);
                } else {
                    self.log.replace(records);
                }
            }
            Err(failure) if failure.is_unavailable() => {
                self.availability = Availability::Unavailable(failure.message());
            }
            Err(failure) => self.availability = Availability::Error(failure.message()),
        }
    }

    fn on_timeline_loaded(
        &mut self,
        generation: u64,
        result: Result<Vec<EventRecord>, Failure>,
        ctx: &AppCtx,
    ) {
        if generation != self.timeline_generation {
            return;
        }
        match result {
            Ok(records) => {
                self.timeline_availability = Availability::Ready;
                let capped = records.len() >= timeline::LOAD_LIMIT as usize;
                self.timeline.set_events(records, capped, &ctx.clock);
            }
            Err(failure) if failure.is_unavailable() => {
                self.timeline_availability = Availability::Unavailable(failure.message());
            }
            Err(failure) => {
                self.timeline_availability = Availability::Error(failure.message());
            }
        }
    }

    /// Formats the loaded times again after the zone or clock style changed.
    pub fn on_time_settings_changed(&mut self, ctx: &AppCtx) {
        self.timeline.refresh_time_settings(&ctx.clock);
    }

    fn now() -> i64 {
        i64::try_from(now_ms()).unwrap_or(i64::MAX - DAY_MS)
    }

    /// Loads every event of the timeline range, whatever its criticality or kind.
    fn load_timeline(&mut self) -> Task<Message> {
        self.timeline_generation += 1;
        let generation = self.timeline_generation;
        let query = EventListQuery::new(self.timeline.range(), timeline::LOAD_LIMIT);
        Task::perform(self.client.clone().list(query), move |result| {
            Message::TimelineLoaded { generation, result }
        })
    }

    fn range() -> TimeRange {
        let now = i64::try_from(now_ms()).unwrap_or(i64::MAX - DAY_MS);
        TimeRange::new(0, now.saturating_add(DAY_MS))
    }

    /// Loads the newest page for the current filter, replacing the rows.
    fn reload(&mut self) -> Task<Message> {
        self.generation += 1;
        self.loading_more = false;
        let generation = self.generation;
        let query = self.filter.query(Self::range(), None);
        Task::perform(self.client.clone().list(query), move |result| {
            Message::Loaded {
                generation,
                more: false,
                result,
            }
        })
    }

    fn load_more(&mut self) -> Task<Message> {
        let Some(before) = self.log.oldest_id() else {
            return Task::none();
        };
        if self.loading_more {
            return Task::none();
        }
        self.loading_more = true;
        let generation = self.generation;
        let query = self.filter.query(Self::range(), Some(before));
        Task::perform(self.client.clone().list(query), move |result| {
            Message::Loaded {
                generation,
                more: true,
                result,
            }
        })
    }

    /// Shows the detail dialog for a loaded event; an unread event is marked read.
    fn open_detail(&mut self, id: i64) -> Task<Message> {
        let Some(record) = self.log.get(id).or_else(|| self.timeline.get(id)) else {
            return Task::none();
        };
        let path = record.path.clone();
        let detail = Detail::new(record.clone());
        let mut tasks = Vec::new();
        if detail.target().is_some() {
            tasks.push(Task::perform(
                self.client.clone().settings(),
                move |result| Message::ExclusionChecked { id, result },
            ));
        }
        self.detail = Some(detail);
        if let Some(path) = path {
            tasks.push(Task::perform(
                Self::probe_path(path),
                move |(available, is_dir)| Message::PathChecked {
                    id,
                    available,
                    is_dir,
                },
            ));
        }
        let marked_in_log = self.log.mark_read(id);
        let marked_in_timeline = self.timeline.mark_read(id);
        if marked_in_log || marked_in_timeline {
            tasks.push(Task::perform(
                self.client.clone().mark_read(vec![id]),
                Message::Marked,
            ));
        }
        Task::batch(tasks)
    }

    /// Whether the path exists now, and whether it is a directory.
    async fn probe_path(path: String) -> (bool, bool) {
        tokio::task::spawn_blocking(move || {
            uplink_host::shell_actions::Reveal::validate(&path)
                .ok()
                .filter(|path| path.exists())
                .map_or((false, false), |path| (true, path.is_dir()))
        })
        .await
        .unwrap_or((false, false))
    }

    fn on_exclusion_checked(&mut self, id: i64, result: Result<EventSettings, Failure>) {
        let Some(open) = self.detail.as_mut().filter(|open| open.id == id) else {
            return;
        };
        // A save in flight owns the state until its reply arrives.
        if open.exclusion == ExclusionState::Saving {
            return;
        }
        open.unavailable_reason = None;
        open.exclusion = match (open.target(), result) {
            (Some(target), Ok(settings)) => {
                if target.is_excluded_by(&settings) {
                    ExclusionState::Excluded
                } else {
                    ExclusionState::Available
                }
            }
            (_, Err(failure)) => {
                open.unavailable_reason = Some(failure.message());
                ExclusionState::Unavailable
            }
            (None, Ok(_)) => ExclusionState::Unavailable,
        };
    }

    /// The detail's exclude button.
    fn exclude_open_entity(&mut self, ctx: &mut AppCtx) -> Task<Message> {
        let Some(open) = self.detail.as_ref() else {
            return Task::none();
        };
        let Some(target) = open.target() else {
            return Task::none();
        };
        if open.exclusion != ExclusionState::Available {
            return Task::none();
        }
        self.request_exclusion(target, ctx)
    }

    /// Opens the pattern dialog for `target`, or says the service is too old. An entity without
    /// a subject has nothing to write a pattern for and is excluded by its key at once.
    fn request_exclusion(&mut self, target: ExclusionTarget, ctx: &mut AppCtx) -> Task<Message> {
        if !Self::patterns_supported(ctx) {
            ctx.toast(ToastOptions::info(crate::copy::feature_unsupported(
                "exclusion patterns",
            )));
            return Task::none();
        }
        if target.default_pattern().is_none() {
            return self.send_exclusion(target, None);
        }
        self.exclude = Some(ExcludeDialog::new(target));
        Task::none()
    }

    fn patterns_supported(ctx: &AppCtx) -> bool {
        matches!(
            &ctx.connection,
            ConnectionStatus::Connected { agent_version, .. }
                if exclusion_patterns_supported(agent_version)
        )
    }

    fn save_exclusion(&mut self) -> Task<Message> {
        let Some(dialog) = self.exclude.as_mut().filter(|dialog| dialog.can_save()) else {
            return Task::none();
        };
        dialog.saving = true;
        let target = dialog.target.clone();
        let pattern = dialog.text.clone();
        self.send_exclusion(target, Some(pattern))
    }

    fn send_exclusion(
        &mut self,
        target: ExclusionTarget,
        pattern: Option<String>,
    ) -> Task<Message> {
        if let Some(open) = self
            .detail
            .as_mut()
            .filter(|open| open.target().as_ref() == Some(&target))
        {
            open.exclusion = ExclusionState::Saving;
        }
        let client = self.client.clone();
        let sent = target.clone();
        Task::perform(exclude(client, sent, pattern), move |result| {
            Message::Excluded {
                target: target.clone(),
                result,
            }
        })
    }

    fn on_excluded(
        &mut self,
        target: ExclusionTarget,
        result: Result<ExclusionSaved, Failure>,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        let same_entity = |open: &Detail| open.target().as_ref() == Some(&target);
        match result {
            Ok(saved) => {
                self.exclude = None;
                if let Some(open) = self.detail.as_mut().filter(|open| same_entity(open)) {
                    open.exclusion = ExclusionState::Excluded;
                }
                ctx.toast(ToastOptions::success(format!(
                    "{} will no longer raise {} events. Existing events stay",
                    target.label(),
                    event_kind_label(&target.kind)
                )));
                self.types
                    .on_external_exclusion(saved.settings, &target.kind, saved.entry)
                    .map(Message::Types)
            }
            Err(failure) => {
                if let Some(dialog) = self.exclude.as_mut() {
                    dialog.saving = false;
                }
                if let Some(open) = self.detail.as_mut().filter(|open| same_entity(open)) {
                    open.exclusion = ExclusionState::Available;
                }
                ctx.toast_failure("Exclusion not saved", &failure);
                Task::none()
            }
        }
    }

    fn open_record(&self) -> Option<&EventRecord> {
        self.detail
            .as_ref()
            .map(|open| self.log.get(open.id).unwrap_or(&open.record))
    }

    /// The path of the open event, if it has one.
    fn open_path(&self) -> Option<String> {
        self.open_record().and_then(|record| record.path.clone())
    }

    /// Flips an event's read state; events that never track read state are left alone.
    fn toggle_read(&mut self, id: i64) -> Task<Message> {
        if self.log.mark_read(id) {
            return Task::perform(self.client.clone().mark_read(vec![id]), Message::Marked);
        }
        if self.log.mark_unread(id) {
            return Task::perform(self.client.clone().mark_unread(vec![id]), Message::Marked);
        }
        Task::none()
    }

    /// Asks the shell to show the context menu of an event, from the Log or the Timeline list.
    fn open_menu(&self, id: i64, trigger: ContextTrigger, ctx: &mut AppCtx) {
        let Some(record) = self.log.get(id).or_else(|| self.timeline.get(id)) else {
            return;
        };
        ctx.request_entity_menu(EntityMenuRequest::custom(
            menu::EventMenu::build(record),
            trigger,
        ));
    }

    fn mark_all(&mut self) -> Task<Message> {
        let Some(up_to_id) = self.log.mark_all_target() else {
            return Task::none();
        };
        self.log.mark_all_read(up_to_id);
        Task::perform(self.client.clone().mark_all_read(up_to_id), Message::Marked)
    }
}

/// Adds the exclusion of `target` to the stored settings, which are read again first so other
/// changes survive. System file changed exclusions take the privileged route.
async fn exclude(
    client: EventsClient,
    target: ExclusionTarget,
    pattern: Option<String>,
) -> Result<ExclusionSaved, Failure> {
    let current = client.clone().settings().await?;
    let change = target
        .plan(&current, pattern.as_deref())
        .map_err(|message| Failure::Rejected {
            code: "invalid_pattern".to_owned(),
            message,
        })?;
    let (settings, entry) = match change {
        ExclusionChange::Settings(settings, entry) => (client.set_settings(settings).await?, entry),
        ExclusionChange::Privileged(guard, entry) => (client.set_watch_paths(guard).await?, entry),
    };
    Ok(ExclusionSaved { settings, entry })
}

/// Opens or closes every group section and nested option body on the Event types page.
fn set_all_sections(ctx: &mut AppCtx, open: bool) {
    for (key, default_open) in types::TypeGroup::collapsibles() {
        let toggle = UiStateToggle { key, open };
        UiStateToggle::apply(ctx, &toggle, default_open);
    }
}

fn escape_pressed(
    event: iced::Event,
    status: iced::event::Status,
    _window: iced::window::Id,
) -> Option<Message> {
    modal::escape_pressed(&event, status).then_some(Message::Escape)
}

/// Emits the connection state once when the subscription starts, whenever it flips and after a
/// change that was not confirmed.
fn connection_changes(key: &(bool, u64)) -> impl Stream<Item = Message> + use<> {
    stream::once(std::future::ready(Message::Connection(key.0))).chain(stream::pending())
}

#[cfg(test)]
impl State {
    /// Opens a dialog and returns the message that closes it.
    pub fn open_test_dialog(&mut self, ctx: &mut AppCtx) -> Message {
        if self.log.get(1).is_none() {
            self.log.replace(vec![uplink_proto::events::EventRecord {
                id: 1,
                ts_unix_ms: 1_700_000_000_000,
                kind: uplink_proto::events::EventKind::InstallAdded,
                criticality: uplink_proto::events::Criticality::Log,
                title: "Title".into(),
                summary: "Summary".into(),
                details: None,
                source_ref: None,
                dedup_key: None,
                read: true,
                fields: Vec::new(),
                path: None,
            }]);
        }
        let _ = self.update(Message::Open(1), ctx);
        Message::CloseDetail
    }
}

#[cfg(test)]
mod tests {
    use tokio::runtime::Runtime;
    use uplink_proto::events::{EventKind, SourceRef};

    use super::*;

    fn record(id: i64, criticality: Criticality, source: Option<SourceRef>) -> EventRecord {
        EventRecord {
            id,
            ts_unix_ms: 1_700_000_000_000,
            kind: EventKind::InstallAdded,
            criticality,
            title: format!("Title {id}"),
            summary: "Summary".into(),
            details: None,
            source_ref: source,
            dedup_key: None,
            read: false,
            fields: Vec::new(),
            path: None,
        }
    }

    fn state_with(records: Vec<EventRecord>) -> (Runtime, AppCtx, State) {
        let runtime = Runtime::new().expect("runtime");
        let ctx = AppCtx::detached(runtime.handle().clone());
        let mut state = State::new(&ctx);
        state.log.replace(records);
        state.log.set_unread(
            state
                .log
                .records()
                .iter()
                .filter(|r| lib::is_unread(r))
                .count() as u32,
        );
        (runtime, ctx, state)
    }

    #[test]
    fn opening_and_closing_the_detail() {
        let (_rt, mut ctx, mut state) = state_with(vec![record(1, Criticality::Log, None)]);
        let _ = state.update(Message::Open(1), &mut ctx);
        assert_eq!(state.detail.as_ref().map(|d| d.id), Some(1));
        let _ = state.update(Message::CloseDetail, &mut ctx);
        assert!(state.detail.is_none());
        let _ = state.update(Message::Open(1), &mut ctx);
        let _ = state.update(Message::Escape, &mut ctx);
        assert!(state.detail.is_none());
    }

    #[test]
    fn the_detail_survives_the_unread_only_reload_that_drops_its_row() {
        let (_rt, mut ctx, mut state) = state_with(vec![
            record(2, Criticality::Event, None),
            record(1, Criticality::Event, None),
        ]);
        state.filter.unread_only = true;
        let _ = state.update(Message::Open(1), &mut ctx);
        let _ = state.update(Message::Marked(Ok(())), &mut ctx);
        let generation = state.generation;
        let _ = state.update(
            Message::Loaded {
                generation,
                more: false,
                result: Ok(vec![record(2, Criticality::Event, None)]),
            },
            &mut ctx,
        );
        assert!(state.log.get(1).is_none());
        assert_eq!(state.detail.as_ref().map(|d| d.id), Some(1));
        assert_eq!(state.open_record().map(|r| r.id), Some(1));

        let _ = state.update(Message::CloseDetail, &mut ctx);
        assert!(state.detail.is_none());
        assert!(state.visible.rows(&state.log).all(|r| r.id != 1));
    }

    #[test]
    fn closing_the_detail_drops_the_read_row_under_unread_only() {
        let (_rt, mut ctx, mut state) = state_with(vec![
            record(2, Criticality::Event, None),
            record(1, Criticality::Event, None),
        ]);
        state.filter.unread_only = true;
        let _ = state.update(Message::Open(1), &mut ctx);
        assert!(state.visible.rows(&state.log).any(|r| r.id == 1));
        let _ = state.update(Message::CloseDetail, &mut ctx);
        assert!(state.visible.rows(&state.log).all(|r| r.id != 1));
    }

    #[test]
    fn the_unread_only_toggle_persists_and_clear_filters_resets_it() {
        let (_rt, mut ctx, mut state) = state_with(Vec::new());
        assert!(!state.filter.unread_only);
        let _ = state.update(Message::UnreadOnly(true), &mut ctx);
        assert!(State::new(&ctx).filter.unread_only);
        let _ = state.update(Message::ClearFilters, &mut ctx);
        assert!(!state.filter.unread_only);
        assert!(!State::new(&ctx).filter.unread_only);
        assert!(!ctx
            .ui
            .ui_state
            .contains_key(crate::config::keys::EVENTS_LOG_UNREAD_ONLY));
    }

    #[test]
    fn opening_an_unknown_event_does_nothing() {
        let (_rt, mut ctx, mut state) = state_with(vec![record(1, Criticality::Log, None)]);
        let _ = state.update(Message::Open(9), &mut ctx);
        assert!(state.detail.is_none());
    }

    #[test]
    fn opening_marks_the_event_read_once() {
        let (_rt, mut ctx, mut state) = state_with(vec![record(1, Criticality::Event, None)]);
        assert_eq!(state.log.unread(), 1);
        let _ = state.update(Message::Open(1), &mut ctx);
        assert_eq!(state.log.unread(), 0);
        assert!(state.log.get(1).unwrap().read);
        let _ = state.update(Message::Open(1), &mut ctx);
        assert_eq!(state.log.unread(), 0);
    }

    #[test]
    fn toggling_flips_an_event_between_read_and_unread() {
        let (_rt, mut ctx, mut state) = state_with(vec![
            record(2, Criticality::Alert, None),
            record(1, Criticality::Event, None),
        ]);
        assert_eq!(state.log.unread(), 2);
        let _ = state.update(Message::ToggleRead(1), &mut ctx);
        assert!(state.log.get(1).unwrap().read);
        assert_eq!(state.log.unread(), 1);
        let _ = state.update(Message::ToggleRead(1), &mut ctx);
        assert!(!state.log.get(1).unwrap().read);
        assert_eq!(state.log.unread(), 2);
        assert!(!state.log.get(2).unwrap().read);
    }

    #[test]
    fn toggling_a_log_or_unknown_event_does_nothing() {
        let (_rt, mut ctx, mut state) = state_with(vec![record(1, Criticality::Log, None)]);
        let revision = state.log.revision();
        let _ = state.update(Message::ToggleRead(1), &mut ctx);
        let _ = state.update(Message::ToggleRead(9), &mut ctx);
        assert_eq!(state.log.revision(), revision);
        assert_eq!(state.log.unread(), 0);
        assert!(!state.log.get(1).unwrap().read);
    }

    #[test]
    fn toggling_under_unread_only_drops_a_row_marked_read() {
        let (_rt, mut ctx, mut state) = state_with(vec![
            record(2, Criticality::Event, None),
            record(1, Criticality::Event, None),
        ]);
        state.filter.unread_only = true;
        let _ = state.update(Message::ToggleRead(1), &mut ctx);
        assert!(state.visible.rows(&state.log).all(|r| r.id != 1));
        assert!(state.visible.rows(&state.log).any(|r| r.id == 2));
    }

    #[test]
    fn toggling_the_open_event_keeps_the_detail_and_its_row() {
        let (_rt, mut ctx, mut state) = state_with(vec![record(1, Criticality::Event, None)]);
        state.filter.unread_only = true;
        let _ = state.update(Message::Open(1), &mut ctx);
        assert!(state.log.get(1).unwrap().read);
        let _ = state.update(Message::ToggleRead(1), &mut ctx);
        assert!(!state.log.get(1).unwrap().read);
        assert_eq!(state.detail.as_ref().map(|d| d.id), Some(1));
        assert!(!state.open_record().unwrap().read);
        assert!(state.visible.rows(&state.log).any(|r| r.id == 1));
        let _ = state.update(Message::ToggleRead(1), &mut ctx);
        assert!(state.open_record().unwrap().read);
        assert!(state.visible.rows(&state.log).any(|r| r.id == 1));
    }

    #[test]
    fn a_failed_toggle_reloads_the_page() {
        let (_rt, mut ctx, mut state) = state_with(vec![record(1, Criticality::Event, None)]);
        let _ = state.update(Message::ToggleRead(1), &mut ctx);
        let generation = state.generation;
        let _ = state.update(
            Message::Marked(Err(Failure::rejected("Internal", "boom"))),
            &mut ctx,
        );
        assert_eq!(state.generation, generation + 1);
    }

    #[test]
    fn a_path_check_for_another_event_is_ignored() {
        let (_rt, mut ctx, mut state) = state_with(vec![
            record(1, Criticality::Log, None),
            record(2, Criticality::Log, None),
        ]);
        let _ = state.update(Message::Open(1), &mut ctx);
        let _ = state.update(
            Message::PathChecked {
                id: 2,
                available: true,
                is_dir: false,
            },
            &mut ctx,
        );
        assert!(!state.detail.as_ref().unwrap().path_available);
        let _ = state.update(
            Message::PathChecked {
                id: 1,
                available: true,
                is_dir: true,
            },
            &mut ctx,
        );
        let open = state.detail.as_ref().unwrap();
        assert!(open.path_available && open.path_is_dir);
    }

    #[test]
    fn a_refused_field_action_shows_a_toast_and_opens_nothing() {
        let (_rt, mut ctx, mut state) = state_with(vec![record(1, Criticality::Log, None)]);
        assert!(ctx.toasts.is_empty());
        let _ = state.update(
            Message::FieldAction(FieldAction::OpenRelease("http://a.org/r".into())),
            &mut ctx,
        );
        assert!(!ctx.toasts.is_empty());
    }

    #[test]
    fn go_to_closes_the_detail_and_navigates_to_the_scope() {
        let source = SourceRef::InstallPackage { key: "k".into() };
        let (_rt, mut ctx, mut state) = state_with(vec![record(1, Criticality::Log, Some(source))]);
        let _ = state.update(Message::Open(1), &mut ctx);
        let target = GoToTarget::for_record(state.log.get(1).unwrap()).expect("install target");
        let _ = state.update(Message::GoTo(target), &mut ctx);
        assert!(state.detail.is_none());
        assert_eq!(
            ctx.take_route_request(),
            Some(crate::features::Route::Installs)
        );
        assert_eq!(
            ctx.take_scope_request(),
            Some(crate::shell::scope::RouteScope::InstallsPackage {
                key: "k".into(),
                at_unix_ms: Some(1_700_000_000_000)
            })
        );
    }

    #[test]
    fn a_row_menu_requests_the_shell_menu_without_toggling_read() {
        let (_rt, mut ctx, mut state) = state_with(vec![record(1, Criticality::Event, None)]);
        let trigger = ContextTrigger::Pointer(iced::Point::new(1.0, 2.0));
        let _ = state.update(Message::Menu(9, trigger), &mut ctx);
        assert!(ctx.take_entity_menu_request().is_none());
        let _ = state.update(Message::Menu(1, trigger), &mut ctx);
        assert!(ctx.take_entity_menu_request().is_some());
        assert!(!state.log.get(1).unwrap().read);
    }

    fn connect(ctx: &mut AppCtx, version: &str) {
        ctx.connection = ConnectionStatus::Connected {
            protocol_version: 3,
            agent_version: version.into(),
        };
    }

    fn file_record(id: i64, path: &str) -> EventRecord {
        let mut record = record(id, Criticality::Log, None);
        record.kind = EventKind::SystemFileChanged;
        record.path = Some(path.into());
        record
    }

    fn dialog_of(state: &State) -> &ExcludeDialog {
        state.exclude.as_ref().expect("the exclusion dialog")
    }

    #[test]
    fn the_menu_of_a_system_file_record_offers_exclusion() {
        let row = file_record(1, "/etc/hosts");
        let offered = menu::EventMenu::items(&row).into_iter().any(|entry| {
            matches!(
                entry,
                crate::kit::context_menu::MenuEntry::Item(item)
                    if matches!(item.action, Message::ExcludeTarget(_))
            )
        });
        assert!(offered);
    }

    #[test]
    fn a_menu_exclusion_opens_the_dialog_with_the_generated_pattern_and_sends_nothing() {
        let (_rt, mut ctx, mut state) = state_with(vec![file_record(1, "/opt/app/1.2.3/bin/app")]);
        connect(&mut ctx, env!("CARGO_PKG_VERSION"));
        let target = ExclusionTarget::from_record(state.log.get(1).unwrap()).unwrap();
        let task = state.update(Message::ExcludeTarget(target), &mut ctx);
        assert_eq!(task.units(), 0);
        assert_eq!(dialog_of(&state).text, r"^/opt/app/[^\\/]+/bin/app$");
        assert_eq!(dialog_of(&state).matches_event(), Some(true));
        assert_eq!(ctx.toasts.options().count(), 0);
    }

    #[test]
    fn a_service_record_opens_with_the_program_and_service_pattern() {
        let mut row = record(1, Criticality::Event, None);
        row.kind = EventKind::NetworkServiceFirstSeen;
        row.fields = vec![
            uplink_proto::events::EventField::new(uplink_proto::events::field::APP_ID, "svc-1"),
            uplink_proto::events::EventField::new(
                uplink_proto::events::field::EXE_PATH,
                "/usr/sbin/host",
            ),
            uplink_proto::events::EventField::new(uplink_proto::events::field::SERVICES, "dns"),
        ];
        let (_rt, mut ctx, mut state) = state_with(vec![row]);
        connect(&mut ctx, env!("CARGO_PKG_VERSION"));
        let target = ExclusionTarget::from_record(state.log.get(1).unwrap()).unwrap();
        assert_eq!(target.subject(), Some("/usr/sbin/host|dns"));
        let _ = state.update(Message::ExcludeTarget(target), &mut ctx);
        assert_eq!(
            dialog_of(&state).text,
            uplink_proto::events::ExclusionPattern::for_service("/usr/sbin/host", "dns")
        );
        assert_eq!(dialog_of(&state).matches_event(), Some(true));
    }

    #[test]
    fn saving_sends_one_request_and_an_invalid_pattern_blocks_it() {
        let (_rt, mut ctx, mut state) = state_with(vec![file_record(1, "/etc/hosts")]);
        connect(&mut ctx, env!("CARGO_PKG_VERSION"));
        let target = ExclusionTarget::from_record(state.log.get(1).unwrap()).unwrap();
        let _ = state.update(Message::ExcludeTarget(target), &mut ctx);

        let _ = state.update(Message::ExcludeInput("(".into()), &mut ctx);
        assert!(dialog_of(&state).problem().is_some());
        assert_eq!(state.update(Message::ExcludeSave, &mut ctx).units(), 0);
        assert!(!dialog_of(&state).saving);

        let _ = state.update(Message::ExcludeInput("^/etc/".into()), &mut ctx);
        assert_eq!(dialog_of(&state).matches_event(), Some(true));
        assert!(state.update(Message::ExcludeSave, &mut ctx).units() > 0);
        assert!(dialog_of(&state).saving);
        // A second press while the save is in flight sends nothing.
        assert_eq!(state.update(Message::ExcludeSave, &mut ctx).units(), 0);
    }

    #[test]
    fn a_stored_exclusion_closes_the_dialog_and_marks_the_open_event_excluded() {
        let (_rt, mut ctx, mut state) = state_with(vec![file_record(1, "/etc/hosts")]);
        connect(&mut ctx, env!("CARGO_PKG_VERSION"));
        let _ = state.update(Message::Open(1), &mut ctx);
        let target = state.detail.as_ref().unwrap().target().unwrap();
        let _ = state.update(
            Message::ExclusionChecked {
                id: 1,
                result: Ok(EventSettings::default()),
            },
            &mut ctx,
        );
        let _ = state.update(Message::ExcludeEntity, &mut ctx);
        assert_eq!(dialog_of(&state).text, "^/etc/hosts$");
        assert_eq!(exclusion_of(&state), ExclusionState::Available);
        let _ = state.update(Message::ExcludeSave, &mut ctx);
        assert_eq!(exclusion_of(&state), ExclusionState::Saving);

        let entry = target
            .entry
            .clone()
            .with_pattern(target.default_pattern().unwrap());
        let settings = EventSettings::default().with_exclusion(&target.kind, entry.clone());
        let _ = state.update(
            Message::Excluded {
                target,
                result: Ok(ExclusionSaved { settings, entry }),
            },
            &mut ctx,
        );
        assert!(state.exclude.is_none());
        assert_eq!(exclusion_of(&state), ExclusionState::Excluded);
        assert_eq!(ctx.toasts.options().count(), 1);
    }

    #[test]
    fn a_failed_save_keeps_the_dialog_open_for_another_try() {
        let (_rt, mut ctx, mut state) = state_with(vec![file_record(1, "/etc/hosts")]);
        connect(&mut ctx, env!("CARGO_PKG_VERSION"));
        let target = ExclusionTarget::from_record(state.log.get(1).unwrap()).unwrap();
        let _ = state.update(Message::ExcludeTarget(target.clone()), &mut ctx);
        let _ = state.update(Message::ExcludeSave, &mut ctx);
        assert!(dialog_of(&state).saving);
        let _ = state.update(
            Message::Excluded {
                target,
                result: Err(Failure::Denied),
            },
            &mut ctx,
        );
        assert!(!dialog_of(&state).saving);
        assert_eq!(ctx.toasts.options().count(), 1);
    }

    #[test]
    fn cancel_and_escape_close_the_dialog_before_the_detail() {
        let (_rt, mut ctx, mut state) = state_with(vec![file_record(1, "/etc/hosts")]);
        connect(&mut ctx, env!("CARGO_PKG_VERSION"));
        let _ = state.update(Message::Open(1), &mut ctx);
        let target = state.detail.as_ref().unwrap().target().unwrap();
        let _ = state.update(Message::ExcludeTarget(target.clone()), &mut ctx);
        let _ = state.update(Message::Escape, &mut ctx);
        assert!(state.exclude.is_none() && state.detail.is_some());
        let _ = state.update(Message::ExcludeTarget(target), &mut ctx);
        let _ = state.update(Message::ExcludeCancel, &mut ctx);
        assert!(state.exclude.is_none() && state.detail.is_some());
        let _ = state.update(Message::Escape, &mut ctx);
        assert!(state.detail.is_none());
    }

    #[test]
    fn an_older_service_shows_the_unsupported_note_and_sends_nothing() {
        let (_rt, mut ctx, mut state) = state_with(vec![file_record(1, "/etc/hosts")]);
        connect(&mut ctx, "1.2.9");
        let target = ExclusionTarget::from_record(state.log.get(1).unwrap()).unwrap();
        let task = state.update(Message::ExcludeTarget(target), &mut ctx);
        assert_eq!(task.units(), 0);
        assert!(state.exclude.is_none());
        let toasts: Vec<_> = ctx.toasts.options().map(|t| t.message.clone()).collect();
        assert_eq!(
            toasts,
            [crate::copy::feature_unsupported("exclusion patterns")]
        );
    }

    #[test]
    fn the_detail_button_on_an_older_service_does_not_open_the_dialog() {
        let (_rt, mut ctx, mut state) = state_with(vec![file_record(1, "/etc/hosts")]);
        connect(&mut ctx, "1.2.9");
        let _ = state.update(Message::Open(1), &mut ctx);
        let _ = state.update(
            Message::ExclusionChecked {
                id: 1,
                result: Ok(EventSettings::default()),
            },
            &mut ctx,
        );
        let task = state.update(Message::ExcludeEntity, &mut ctx);
        assert_eq!(task.units(), 0);
        assert!(state.exclude.is_none());
        assert_eq!(ctx.toasts.options().count(), 1);
    }

    #[test]
    fn a_record_covered_by_a_stored_pattern_shows_as_excluded() {
        let (_rt, mut ctx, mut state) = state_with(vec![file_record(1, "/etc/hosts")]);
        let _ = state.update(Message::Open(1), &mut ctx);
        let covering = uplink_proto::events::EntityExclusion::new("pattern:a", "a", None)
            .with_pattern("^/etc/");
        let settings =
            EventSettings::default().with_exclusion(&EventKind::SystemFileChanged, covering);
        let _ = state.update(
            Message::ExclusionChecked {
                id: 1,
                result: Ok(settings),
            },
            &mut ctx,
        );
        assert_eq!(exclusion_of(&state), ExclusionState::Excluded);
    }

    fn feed(message: StreamMessage) -> Message {
        Message::Feed(FeedEvent::Stream(message))
    }

    #[test]
    fn an_appended_row_is_prepended_counted_and_highlighted() {
        let (_rt, mut ctx, mut state) = state_with(vec![record(1, Criticality::Event, None)]);
        ctx.route = Route::Events;
        let appended = record(2, Criticality::Event, None);
        let _ = state.update(
            feed(StreamMessage::Event(Event::Appended(appended.clone()))),
            &mut ctx,
        );
        assert_eq!(state.log.newest_id(), Some(2));
        assert_eq!(state.log.unread(), 2);
        assert!(state.highlights.contains_key(&2));
        assert_eq!(state.availability, Availability::Ready);
        let _ = state.update(
            feed(StreamMessage::Event(Event::Appended(appended))),
            &mut ctx,
        );
        assert_eq!(state.log.len(), 2);
        assert_eq!(state.log.unread(), 2);
    }

    #[test]
    fn a_shell_frame_prunes_highlights_once_they_finish() {
        let (_rt, mut ctx, mut state) = state_with(Vec::new());
        ctx.route = Route::Events;
        ctx.clock.set_reduced(false);
        let _ = state.update(
            feed(StreamMessage::Event(Event::Appended(record(
                1,
                Criticality::Event,
                None,
            )))),
            &mut ctx,
        );
        state.on_frame(&ctx);
        assert!(state.highlights.contains_key(&1), "still fading");
        assert!(state.wants_frames(&ctx));
        ctx.clock
            .tick(ctx.clock.now() + std::time::Duration::from_secs(60));
        state.on_frame(&ctx);
        assert!(state.highlights.is_empty());
    }

    #[test]
    fn an_event_appended_off_route_requests_no_frames_and_defers_the_timeline() {
        let (_rt, mut ctx, mut state) = state_with(Vec::new());
        ctx.clock.set_reduced(false);
        state.timeline_availability = Availability::Ready;
        ctx.route = Route::Overview;
        let mut appended = record(1, Criticality::Event, None);
        appended.ts_unix_ms = State::now();
        let _ = state.update(
            feed(StreamMessage::Event(Event::Appended(appended))),
            &mut ctx,
        );
        assert_eq!(state.log.newest_id(), Some(1));
        assert!(state.highlights.is_empty());
        assert!(state.timeline.is_stale());
        assert!(!state.wants_frames(&ctx));
        state.on_frame(&ctx);
        assert!(state.timeline.is_stale(), "no rebuild off-route");

        ctx.route = Route::Events;
        assert!(state.wants_frames(&ctx));
        state.on_frame(&ctx);
        assert!(!state.timeline.is_stale());
    }

    #[test]
    fn a_filtered_out_appended_row_is_not_highlighted() {
        let (_rt, mut ctx, mut state) = state_with(Vec::new());
        state.filter.min_criticality = Some(Criticality::Alert);
        let _ = state.update(
            feed(StreamMessage::Event(Event::Appended(record(
                1,
                Criticality::Log,
                None,
            )))),
            &mut ctx,
        );
        assert!(state.highlights.is_empty());
        assert!(state.visible.is_empty());
    }

    #[test]
    fn unread_counts_update_the_log() {
        let (_rt, mut ctx, mut state) = state_with(Vec::new());
        let _ = state.update(
            Message::Feed(FeedEvent::Unread(StreamMessage::Event(Event::UnreadCount(
                7,
            )))),
            &mut ctx,
        );
        assert_eq!(state.log.unread(), 7);
    }

    #[test]
    fn a_read_state_change_and_a_resync_reload_the_page() {
        let (_rt, mut ctx, mut state) = state_with(Vec::new());
        let before = state.generation;
        let _ = state.update(
            feed(StreamMessage::Event(Event::ReadStateChanged)),
            &mut ctx,
        );
        assert_eq!(state.generation, before + 1);
        let _ = state.update(Message::Feed(FeedEvent::Resync), &mut ctx);
        assert_eq!(state.generation, before + 2);
    }

    #[test]
    fn a_read_state_change_also_reloads_the_timeline() {
        let (_rt, mut ctx, mut state) = state_with(Vec::new());
        let before = state.timeline_generation;
        let _ = state.update(
            feed(StreamMessage::Event(Event::ReadStateChanged)),
            &mut ctx,
        );
        assert_eq!(state.timeline_generation, before + 1);
    }

    #[test]
    fn a_degraded_stream_only_marks_an_empty_page_unavailable() {
        let (_rt, mut ctx, mut state) = state_with(vec![record(1, Criticality::Log, None)]);
        let _ = state.update(feed(StreamMessage::Degraded("down".into())), &mut ctx);
        assert_eq!(state.availability, Availability::Loading);
        state.log.replace(Vec::new());
        let _ = state.update(feed(StreamMessage::Degraded("down".into())), &mut ctx);
        assert_eq!(
            state.availability,
            Availability::Unavailable(Failure::NotConnected.message())
        );
    }

    #[test]
    fn a_stale_page_is_dropped_by_the_generation_guard() {
        let (_rt, mut ctx, mut state) = state_with(vec![record(1, Criticality::Log, None)]);
        let _ = state.reload();
        let stale = state.generation - 1;
        let _ = state.update(
            Message::Loaded {
                generation: stale,
                more: false,
                result: Ok(vec![record(9, Criticality::Log, None)]),
            },
            &mut ctx,
        );
        assert_eq!(state.log.newest_id(), Some(1));
        let _ = state.update(
            Message::Loaded {
                generation: state.generation,
                more: false,
                result: Ok(vec![record(9, Criticality::Log, None)]),
            },
            &mut ctx,
        );
        assert_eq!(state.log.newest_id(), Some(9));
        assert_eq!(state.availability, Availability::Ready);
    }

    #[test]
    fn a_failed_page_reports_the_failure() {
        let (_rt, mut ctx, mut state) = state_with(Vec::new());
        let generation = state.generation;
        let _ = state.update(
            Message::Loaded {
                generation,
                more: false,
                result: Err(Failure::rejected("Internal", "boom")),
            },
            &mut ctx,
        );
        assert_eq!(state.availability, Availability::Error("boom".into()));
    }

    #[test]
    fn load_more_pages_back_from_the_oldest_row_once() {
        let (_rt, mut ctx, mut state) = state_with(vec![
            record(5, Criticality::Log, None),
            record(4, Criticality::Log, None),
        ]);
        let _ = state.update(Message::LoadMore, &mut ctx);
        assert!(state.loading_more);
        let generation = state.generation;
        let _ = state.update(Message::LoadMore, &mut ctx);
        assert_eq!(state.generation, generation);
        let page: Vec<EventRecord> = (1..=3)
            .map(|id| record(id, Criticality::Log, None))
            .collect();
        let _ = state.update(
            Message::Loaded {
                generation,
                more: true,
                result: Ok(page),
            },
            &mut ctx,
        );
        assert!(!state.loading_more);
        assert!(!state.has_more);
        assert_eq!(state.log.len(), 5);
        assert_eq!(state.log.oldest_id(), Some(1));
    }

    #[test]
    fn a_full_page_keeps_paging_available() {
        let (_rt, mut ctx, mut state) = state_with(Vec::new());
        let page: Vec<EventRecord> = (1..=i64::from(lib::PAGE_SIZE))
            .map(|id| record(id, Criticality::Log, None))
            .collect();
        let generation = state.generation;
        let _ = state.update(
            Message::Loaded {
                generation,
                more: false,
                result: Ok(page),
            },
            &mut ctx,
        );
        assert!(state.has_more);
    }

    #[test]
    fn mark_all_read_clears_the_unread_count() {
        let (_rt, mut ctx, mut state) = state_with(vec![
            record(2, Criticality::Event, None),
            record(1, Criticality::Event, None),
        ]);
        let _ = state.update(Message::MarkAll, &mut ctx);
        assert_eq!(state.log.unread(), 0);
        assert!(state.log.records().iter().all(|r| r.read));
    }

    #[test]
    fn searching_narrows_the_cached_rows() {
        let (_rt, mut ctx, mut state) = state_with(vec![
            record(2, Criticality::Log, None),
            record(1, Criticality::Log, None),
        ]);
        let _ = state.update(Message::Search("title 2".into()), &mut ctx);
        let shown: Vec<i64> = state.visible.rows(&state.log).map(|r| r.id).collect();
        assert_eq!(shown, [2]);
        let _ = state.update(Message::ClearFilters, &mut ctx);
        assert_eq!(state.visible.rows(&state.log).count(), 2);
    }

    fn section_open(ctx: &AppCtx, group: types::TypeGroup) -> bool {
        ctx.ui
            .ui_state_bool(group.section_key(), group.section_default_open())
    }

    #[test]
    fn collapse_all_closes_every_section_and_expand_all_drops_the_keys() {
        let (_rt, mut ctx, mut state) = state_with(Vec::new());
        let _ = state.update(Message::Types(types::Message::CollapseAll), &mut ctx);
        for group in types::TypeGroup::ALL {
            assert!(!section_open(&ctx, group));
            assert!(ctx.ui.ui_state::<bool>(group.section_key()).is_some());
        }
        let _ = state.update(Message::Types(types::Message::ExpandAll), &mut ctx);
        for group in types::TypeGroup::ALL {
            assert!(section_open(&ctx, group));
            assert!(ctx.ui.ui_state::<bool>(group.section_key()).is_none());
        }
    }

    #[test]
    fn collapse_all_and_expand_all_reach_the_nested_option_bodies() {
        let (_rt, mut ctx, mut state) = state_with(Vec::new());
        let options: Vec<(String, bool)> = types::TypeGroup::collapsibles()
            .into_iter()
            .filter(|(key, _)| types::TypeGroup::is_option_key(key))
            .collect();
        assert!(!options.is_empty());
        let _ = state.update(Message::Types(types::Message::ExpandAll), &mut ctx);
        for (key, default_open) in &options {
            assert!(ctx.ui.ui_state_bool(key, *default_open));
        }
        let _ = state.update(Message::Types(types::Message::CollapseAll), &mut ctx);
        for (key, default_open) in &options {
            assert!(!ctx.ui.ui_state_bool(key, *default_open));
        }
        let _ = state.update(Message::Types(types::Message::ExpandAll), &mut ctx);
        for (key, default_open) in &options {
            assert!(ctx.ui.ui_state_bool(key, *default_open));
        }
    }

    #[test]
    fn a_section_toggle_is_persisted_without_touching_the_option_body_key() {
        let (_rt, mut ctx, mut state) = state_with(Vec::new());
        let group = types::TypeGroup::Network;
        let toggle = UiStateToggle {
            key: group.section_key().to_owned(),
            open: false,
        };
        let _ = state.update(Message::Types(types::Message::Section(toggle)), &mut ctx);
        assert!(!section_open(&ctx, group));
        let option_key = types::TypeGroup::option_key(&EventKind::NetworkFirstSeen);
        assert!(ctx.ui.ui_state::<bool>(&option_key).is_none());
    }

    #[test]
    fn expanding_one_kind_leaves_its_sibling_closed() {
        let (_rt, mut ctx, mut state) = state_with(Vec::new());
        let first = types::TypeGroup::option_key(&EventKind::NetworkFirstSeen);
        let sibling = types::TypeGroup::option_key(&EventKind::NetworkThroughput);
        let toggle = UiStateToggle {
            key: first.clone(),
            open: true,
        };
        let _ = state.update(Message::Types(types::Message::Section(toggle)), &mut ctx);
        assert!(ctx.ui.ui_state_bool(&first, false));
        assert!(!ctx.ui.ui_state_bool(&sibling, false));
    }

    #[test]
    fn the_tabs_keep_their_order_and_the_types_tab_still_loads_settings() {
        let (_rt, mut ctx, mut state) = state_with(Vec::new());
        assert_eq!(state.tab_items.len(), 3);
        let _ = state.update(Message::Tab(TIMELINE_TAB), &mut ctx);
        assert_eq!(state.tabs.selected(), TIMELINE_TAB);
        let _ = state.update(Message::Tab(TYPES_TAB), &mut ctx);
        assert_eq!(state.tabs.selected(), TYPES_TAB);
    }

    #[test]
    fn show_primary_returns_to_the_log_tab() {
        let (_rt, mut ctx, mut state) = state_with(Vec::new());
        let _ = state.update(Message::Tab(TIMELINE_TAB), &mut ctx);
        let _ = state.update(Message::ShowPrimary, &mut ctx);
        assert_eq!(state.tabs.selected(), LOG_TAB);
    }

    #[test]
    fn a_stale_timeline_load_is_ignored() {
        let (_rt, mut ctx, mut state) = state_with(Vec::new());
        let _ = state.load_timeline();
        let stale = state.timeline_generation - 1;
        let _ = state.update(
            Message::TimelineLoaded {
                generation: stale,
                result: Ok(vec![record(9, Criticality::Log, None)]),
            },
            &mut ctx,
        );
        assert_eq!(state.timeline.event_count(), 0);
        assert_eq!(state.timeline_availability, Availability::Loading);
        let _ = state.update(
            Message::TimelineLoaded {
                generation: state.timeline_generation,
                result: Ok(vec![record(9, Criticality::Log, None)]),
            },
            &mut ctx,
        );
        assert_eq!(state.timeline.event_count(), 1);
        assert_eq!(state.timeline_availability, Availability::Ready);
    }

    fn throughput_record(id: i64) -> EventRecord {
        let mut record = record(id, Criticality::Event, None);
        record.kind = EventKind::NetworkThroughput;
        record.fields = vec![
            uplink_proto::events::EventField::new(uplink_proto::events::field::APP_ID, "app-1"),
            uplink_proto::events::EventField::new(uplink_proto::events::field::APP_NAME, "Curl"),
        ];
        record
    }

    fn exclusion_of(state: &State) -> ExclusionState {
        state.detail.as_ref().expect("detail").exclusion
    }

    #[test]
    fn opening_a_throughput_event_reads_the_exclusion_state() {
        let (_rt, mut ctx, mut state) = state_with(vec![throughput_record(1)]);
        let _ = state.update(Message::Open(1), &mut ctx);
        assert_eq!(exclusion_of(&state), ExclusionState::Unknown);
        let settings = EventSettings::default();
        let check = |id, result| Message::ExclusionChecked { id, result };
        let _ = state.update(check(9, Ok(settings.clone())), &mut ctx);
        assert_eq!(exclusion_of(&state), ExclusionState::Unknown);
        let _ = state.update(check(1, Ok(settings.clone())), &mut ctx);
        assert_eq!(exclusion_of(&state), ExclusionState::Available);
        let target = state.detail.as_ref().unwrap().target().unwrap();
        let excluded = settings.with_exclusion(&target.kind, target.entry);
        let _ = state.update(check(1, Ok(excluded)), &mut ctx);
        assert_eq!(exclusion_of(&state), ExclusionState::Excluded);
        let _ = state.update(check(1, Err(Failure::NotConnected)), &mut ctx);
        assert_eq!(exclusion_of(&state), ExclusionState::Unavailable);
        assert!(state.detail.as_ref().unwrap().unavailable_reason.is_some());
    }

    #[test]
    fn an_entity_without_a_subject_is_excluded_by_key_without_a_dialog() {
        let (_rt, mut ctx, mut state) = state_with(vec![throughput_record(1)]);
        connect(&mut ctx, env!("CARGO_PKG_VERSION"));
        let _ = state.update(Message::Open(1), &mut ctx);
        let _ = state.update(Message::ExcludeEntity, &mut ctx);
        assert_eq!(exclusion_of(&state), ExclusionState::Unknown);
        let _ = state.update(
            Message::ExclusionChecked {
                id: 1,
                result: Ok(EventSettings::default()),
            },
            &mut ctx,
        );
        assert!(state.update(Message::ExcludeEntity, &mut ctx).units() > 0);
        assert!(state.exclude.is_none());
        assert_eq!(exclusion_of(&state), ExclusionState::Saving);
        // A second press while saving does nothing.
        assert_eq!(state.update(Message::ExcludeEntity, &mut ctx).units(), 0);
        assert_eq!(exclusion_of(&state), ExclusionState::Saving);

        state.types.load = types::Load::Ready;
        let target = state.detail.as_ref().unwrap().target().unwrap();
        let stored = EventSettings::default().with_exclusion(&target.kind, target.entry.clone());
        let _ = state.update(
            Message::Excluded {
                target: target.clone(),
                result: Ok(ExclusionSaved {
                    settings: stored.clone(),
                    entry: target.entry.clone(),
                }),
            },
            &mut ctx,
        );
        assert_eq!(exclusion_of(&state), ExclusionState::Excluded);
        assert_eq!(ctx.toasts.options().count(), 1);
        assert!(state.types.draft.exclusions(&target.kind).contains("app-1"));
    }

    #[test]
    fn a_failed_exclusion_reverts_and_toasts() {
        let (_rt, mut ctx, mut state) = state_with(vec![throughput_record(1)]);
        let _ = state.update(Message::Open(1), &mut ctx);
        state.detail.as_mut().unwrap().exclusion = ExclusionState::Saving;
        let target = state.detail.as_ref().unwrap().target().unwrap();
        let _ = state.update(
            Message::Excluded {
                target,
                result: Err(Failure::Denied),
            },
            &mut ctx,
        );
        assert_eq!(exclusion_of(&state), ExclusionState::Available);
        assert_eq!(ctx.toasts.options().count(), 1);
    }

    #[test]
    fn unroutable_events_have_no_go_to() {
        let mut device = record(
            1,
            Criticality::Event,
            Some(SourceRef::Device {
                device_id: "d".into(),
            }),
        );
        device.kind = EventKind::DeviceAdded;
        assert_eq!(GoToTarget::for_record(&device), None);
    }

    #[test]
    fn a_deep_link_waits_for_the_log_then_opens_the_matching_event_once() {
        let (_rt, mut ctx, mut state) = state_with(Vec::new());
        let selection = DeepSelection::parse("search=Title&open=Title 2");
        let waiting = state.apply_selection(&selection, &mut ctx);
        assert!(!waiting.done);
        assert!(state.detail.is_none());

        state.availability = Availability::Ready;
        state.log.replace(vec![
            record(3, Criticality::Event, None),
            record(2, Criticality::Event, None),
        ]);
        let applied = state.apply_selection(&selection, &mut ctx);
        assert!(applied.done);
        assert_eq!(state.detail.as_ref().map(|d| d.id), Some(2));
        assert_eq!(state.filter.search, "Title");
    }

    #[test]
    fn a_deep_link_to_the_first_event_opens_the_top_visible_row() {
        let (_rt, mut ctx, mut state) = state_with(vec![
            record(3, Criticality::Event, None),
            record(2, Criticality::Event, None),
        ]);
        state.availability = Availability::Ready;
        let applied = state.apply_selection(&DeepSelection::parse("open=first"), &mut ctx);
        assert!(applied.done);
        assert_eq!(state.detail.as_ref().map(|d| d.id), Some(3));
    }

    #[test]
    fn a_deep_link_naming_no_event_finishes_without_a_dialog() {
        let (_rt, mut ctx, mut state) = state_with(vec![record(1, Criticality::Event, None)]);
        state.availability = Availability::Ready;
        let applied =
            state.apply_selection(&DeepSelection::parse("open=nothing like it"), &mut ctx);
        assert!(applied.done);
        assert!(state.detail.is_none());
    }

    #[test]
    fn a_deep_link_expands_an_event_type_once_the_settings_loaded() {
        let (_rt, mut ctx, mut state) = state_with(Vec::new());
        let _ = state.update(Message::Tab(TYPES_TAB), &mut ctx);
        let selection = DeepSelection::parse("expand=New app on the network");
        assert!(!state.apply_selection(&selection, &mut ctx).done);

        let _ = state.update(
            Message::Types(types::Message::Loaded(Ok(EventSettings::default()))),
            &mut ctx,
        );
        let option = types::TypeGroup::option_key(&EventKind::NetworkFirstSeen);
        assert!(!ctx.ui.ui_state_bool(&option, false));
        assert!(state.apply_selection(&selection, &mut ctx).done);
        assert!(ctx.ui.ui_state_bool(&option, false));
        assert!(ctx.ui.ui_state_bool(
            types::TypeGroup::Network.section_key(),
            types::TypeGroup::Network.section_default_open()
        ));
    }
}
