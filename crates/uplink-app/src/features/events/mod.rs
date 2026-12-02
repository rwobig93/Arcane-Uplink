//! Events screen: the unified event log with filters, live updates and per-user read state.

mod client;
mod lib;
pub mod types;
pub mod unread;
mod view;

use std::collections::HashMap;
use std::time::Instant;

use iced::futures::{stream, Stream, StreamExt};
use iced::{Element, Subscription, Task};
use uplink_proto::events::{Criticality, Event, EventRecord, Topic};
use uplink_proto::query::TimeRange;

use self::client::{EventsClient, Failure, StreamMessage};
pub use self::lib::{route_for, EventFilter, EventLog, KindGroup};
use crate::features::Route;
use crate::kit::badge::Tone;
use crate::kit::last_updated::now_ms;
use crate::kit::tabs::{TabItem, TabsState};
use crate::kit::toast::ToastOptions;
use crate::motion::{frames, Animate, Animated, Easing, MotionDuration};
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::shell::pillar::PillarEvent;

const OWNER: &str = "events";
const LOG_TAB: usize = 0;
const TYPES_TAB: usize = 1;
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
    availability: Availability,
    has_more: bool,
    loading_more: bool,
    generation: u64,
    expanded: Option<i64>,
    highlights: HashMap<i64, Animated>,
    stream_sub: Option<u64>,
    unread_sub: Option<u64>,
}

#[derive(Debug, Clone)]
pub enum Message {
    /// The agent connection came up (`true`) or went away.
    Connection(bool),
    Pillar(PillarEvent),
    Frame(Instant),
    Tab(usize),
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
    ToggleRow(i64),
    Open(Route),
    MarkAll,
    Marked(Result<(), Failure>),
}

impl State {
    pub fn new(ctx: &AppCtx) -> Self {
        Self {
            client: EventsClient::new(ctx.host.clone()),
            tabs: TabsState::new(LOG_TAB),
            tab_items: vec![TabItem::new("Log"), TabItem::new("Event types")],
            types: types::TypesState::new(),
            log: EventLog::default(),
            filter: EventFilter::default(),
            availability: Availability::Loading,
            has_more: false,
            loading_more: false,
            generation: 0,
            expanded: None,
            highlights: HashMap::new(),
            stream_sub: None,
            unread_sub: None,
        }
    }

    pub fn update(&mut self, message: Message, ctx: &mut AppCtx) -> Task<Message> {
        let task = match message {
            Message::Connection(true) => self.on_connected(ctx),
            Message::Connection(false) => {
                self.stream_sub = None;
                self.unread_sub = None;
                if self.log.is_empty() {
                    self.availability =
                        Availability::Unavailable("the agent is not connected".into());
                }
                Task::none()
            }
            Message::Pillar(event) => self.on_pillar(event, ctx),
            Message::Frame(_) => {
                let clock = ctx.clock;
                self.highlights
                    .retain(|_, highlight| highlight.is_animating(&clock));
                Task::none()
            }
            Message::Tab(index) => {
                self.tabs.select(index, &ctx.clock);
                if index == TYPES_TAB {
                    self.types.on_show(&self.client).map(Message::Types)
                } else {
                    Task::none()
                }
            }
            Message::Types(message) => self.types.update(message, &self.client).map(Message::Types),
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
                self.reload()
            }
            Message::Search(text) => {
                self.filter.search = text;
                Task::none()
            }
            Message::ClearFilters => {
                self.filter = EventFilter::default();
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
            Message::ToggleRow(id) => self.toggle_row(id),
            Message::Open(route) => {
                ctx.navigate(route);
                Task::none()
            }
            Message::MarkAll => self.mark_all(),
            Message::Marked(Ok(())) => {
                Task::perform(self.client.clone().unread_count(), Message::UnreadLoaded)
            }
            Message::Marked(Err(failure)) => {
                ctx.toast(
                    ToastOptions::new(failure.message().to_owned())
                        .title("Could not update read state")
                        .tone(Tone::Danger),
                );
                Task::batch([
                    self.reload(),
                    Task::perform(self.client.clone().unread_count(), Message::UnreadLoaded),
                ])
            }
        };
        task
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
            || ctx.clock.any_active(
                self.highlights
                    .values()
                    .map(|highlight| highlight as &dyn Animate),
            );
        Subscription::batch([
            Subscription::run_with(connected, connection_changes),
            ctx.pillars.subscription_for(OWNER).map(Message::Pillar),
            frames(animating).map(Message::Frame),
        ])
    }

    fn on_connected(&mut self, ctx: &mut AppCtx) -> Task<Message> {
        let _guard = ctx.runtime.enter();
        if let Some(id) = self.stream_sub.take() {
            self.client.unsubscribe(id);
        }
        if let Some(id) = self.unread_sub.take() {
            self.client.unsubscribe(id);
        }
        self.stream_sub = self.client.subscribe(OWNER, &Topic::Stream).ok();
        self.unread_sub = self.client.subscribe(OWNER, &Topic::UnreadCount).ok();
        Task::batch([
            self.reload(),
            Task::perform(self.client.clone().unread_count(), Message::UnreadLoaded),
        ])
    }

    fn on_pillar(&mut self, event: PillarEvent, ctx: &AppCtx) -> Task<Message> {
        let owned = [self.stream_sub, self.unread_sub].contains(&Some(event.subscription));
        if !owned {
            return Task::none();
        }
        match StreamMessage::parse(&event.data) {
            StreamMessage::Event(Event::Appended(record)) => {
                self.on_appended(record, ctx);
                Task::none()
            }
            StreamMessage::Event(Event::UnreadCount(count)) => {
                self.log.set_unread(count);
                Task::none()
            }
            StreamMessage::Event(Event::ReadStateChanged) => self.reload(),
            StreamMessage::Degraded(reason) => {
                if self.log.is_empty() {
                    self.availability = Availability::Unavailable(reason);
                }
                Task::none()
            }
            StreamMessage::Error(Failure::Unavailable(reason)) => {
                if self.log.is_empty() {
                    self.availability = Availability::Unavailable(reason);
                }
                Task::none()
            }
            StreamMessage::Error(Failure::Failed(_)) | StreamMessage::Ignored => Task::none(),
        }
    }

    fn on_appended(&mut self, record: EventRecord, ctx: &AppCtx) {
        let id = record.id;
        let shown = self.filter.matches(&record);
        if !self.log.prepend(record) {
            return;
        }
        self.availability = Availability::Ready;
        if shown {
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
            Err(Failure::Unavailable(reason)) => {
                self.availability = Availability::Unavailable(reason);
            }
            Err(Failure::Failed(message)) => self.availability = Availability::Error(message),
        }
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

    /// Expands or collapses a row; expanding an unread row marks it read.
    fn toggle_row(&mut self, id: i64) -> Task<Message> {
        if self.expanded == Some(id) {
            self.expanded = None;
            return Task::none();
        }
        self.expanded = Some(id);
        if self.log.mark_read(id) {
            return Task::perform(self.client.clone().mark_read(vec![id]), Message::Marked);
        }
        Task::none()
    }

    fn mark_all(&mut self) -> Task<Message> {
        let Some(up_to_id) = self.log.mark_all_target() else {
            return Task::none();
        };
        self.log.mark_all_read(up_to_id);
        Task::perform(self.client.clone().mark_all_read(up_to_id), Message::Marked)
    }
}

/// Emits the connection state once when the subscription starts and again whenever it flips.
fn connection_changes(connected: &bool) -> impl Stream<Item = Message> + use<> {
    stream::once(std::future::ready(Message::Connection(*connected))).chain(stream::pending())
}
