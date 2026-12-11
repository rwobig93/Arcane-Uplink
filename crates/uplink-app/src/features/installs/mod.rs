//! Software screen: the package inventory, the install timeline and the reliability history.

mod client;
mod detail;
mod inventory;
pub mod lib;
mod reliability;
mod timeline;
mod view;

use iced::futures::{stream, Stream, StreamExt};
use iced::keyboard;
use iced::{Element, Subscription, Task};
use uplink_proto::client::ConnectionStatus;
use uplink_proto::installs::{
    Event, InstallEvent, InstallsCapabilities, PackageRecord, PackageSourceKind, ReliabilityEvent,
    ReliabilityKind, Topic,
};
use uplink_proto::query::TimeRange;

use self::client::{Failure, InstallsClient, StreamMessage};
use self::detail::Detail;
use self::inventory::InventoryState;
use self::reliability::{unavailable_description, ReliabilityState};
use self::timeline::TimelineState;
use crate::format::ExportFormat;
use crate::kit::command_block::Copied;
use crate::kit::export::{save_export, ExportOutcome};
use crate::kit::modal;
use crate::kit::range_picker::TimeRangePreset;
use crate::kit::table::{Outcome, TableKey, TableMessage};
use crate::kit::tabs::{TabItem, TabsState};
use crate::kit::toast::ToastOptions;
use crate::motion::Animate;
use crate::platform::reveal::{Reveal, RevealError};
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::shell::pillar::PillarEvent;
use uplink_core::time::now_unix_ms;

pub(crate) const OWNER: &str = "installs";
const INVENTORY_TAB: usize = 0;
const RELIABILITY_TAB: usize = 2;

/// What the page can currently show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    Loading,
    Ready,
    /// The agent does not serve install tracking right now.
    Unavailable(String),
    Error(String),
}

/// Load state of one tab's data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Load {
    Loading,
    Ready,
    Error(String),
}

impl Load {
    fn from_failure(failure: &Failure) -> Self {
        Load::Error(failure.message())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportTarget {
    Inventory,
    Timeline,
    Reliability,
}

impl ExportTarget {
    fn base_name(self) -> &'static str {
        match self {
            Self::Inventory => "software-inventory",
            Self::Timeline => "software-timeline",
            Self::Reliability => "software-reliability",
        }
    }
}

#[derive(Debug)]
pub struct State {
    client: InstallsClient,
    tabs: TabsState,
    tab_items: Vec<TabItem>,
    availability: Availability,
    capabilities: Option<InstallsCapabilities>,
    inventory: InventoryState,
    inventory_load: Load,
    timeline: TimelineState,
    timeline_load: Load,
    reliability: ReliabilityState,
    reliability_load: Load,
    inventory_generation: u64,
    timeline_generation: u64,
    reliability_generation: u64,
    subscription: Option<u64>,
    detail: Option<Detail>,
    /// Whether the open record's executable folder exists.
    detail_path_available: bool,
}

#[derive(Debug, Clone)]
pub enum Message {
    /// The agent connection came up (`true`) or went away.
    Connection(bool),
    Pillar(PillarEvent),
    Tab(usize),
    CapabilitiesLoaded(Result<InstallsCapabilities, Failure>),
    InventoryLoaded {
        generation: u64,
        result: Result<Vec<PackageRecord>, Failure>,
    },
    EventsLoaded {
        generation: u64,
        result: Result<Vec<InstallEvent>, Failure>,
    },
    ReliabilityLoaded {
        generation: u64,
        result: Result<Vec<ReliabilityEvent>, Failure>,
    },
    ReliabilityTabLoaded {
        generation: u64,
        result: Result<Vec<ReliabilityEvent>, Failure>,
    },
    Table(TableMessage),
    ReliabilityTable(TableMessage),
    ReliabilitySearch(String),
    ToggleReliabilityKind(ReliabilityKind),
    ReliabilityRange(TimeRangePreset),
    RefreshReliability,
    TableKey(TableKey),
    Search(String),
    ToggleSource(PackageSourceKind),
    DateFrom(String),
    DateTo(String),
    ClearFilters,
    Range(TimeRangePreset),
    ToggleReliability(bool),
    Brushed(TimeRange),
    ClearSelection,
    ToggleSeries(usize),
    Export(ExportTarget, ExportFormat),
    Exported(ExportOutcome),
    OpenEvent(usize),
    OpenReliability(usize),
    CloseDetail,
    Escape,
    CopyDetails,
    CopyCommand,
    OpenExeFolder,
    ExeFolderOpened(Result<(), RevealError>),
    ExePathChecked {
        path: String,
        available: bool,
    },
}

impl State {
    pub fn new(ctx: &AppCtx) -> Self {
        Self {
            client: InstallsClient::new(ctx.host.clone()),
            tabs: TabsState::new(INVENTORY_TAB),
            tab_items: vec![
                TabItem::new("Inventory"),
                TabItem::new("Timeline"),
                TabItem::new("Reliability"),
            ],
            availability: Availability::Loading,
            capabilities: None,
            inventory: InventoryState::new(),
            inventory_load: Load::Loading,
            timeline: TimelineState::new(now()),
            timeline_load: Load::Loading,
            reliability: ReliabilityState::new(),
            reliability_load: Load::Loading,
            inventory_generation: 0,
            timeline_generation: 0,
            reliability_generation: 0,
            subscription: None,
            detail: None,
            detail_path_available: false,
        }
    }

    pub fn update(&mut self, message: Message, ctx: &mut AppCtx) -> Task<Message> {
        match message {
            Message::Connection(true) => self.on_connected(ctx),
            Message::Connection(false) => {
                self.subscription = None;
                if self.capabilities.is_none() {
                    self.availability = Availability::Unavailable(Failure::NotConnected.message());
                }
                Task::none()
            }
            Message::Pillar(event) => self.on_pillar(event),
            Message::Tab(index) => {
                self.tabs.select(index, &ctx.clock);
                if index == RELIABILITY_TAB && self.availability == Availability::Ready {
                    self.load_reliability_tab()
                } else {
                    Task::none()
                }
            }
            Message::CapabilitiesLoaded(result) => self.on_capabilities(result, ctx),
            Message::InventoryLoaded { generation, result } => {
                if generation == self.inventory_generation {
                    match result {
                        Ok(records) => {
                            self.inventory.set_records(records);
                            self.inventory_load = Load::Ready;
                        }
                        Err(failure) => self.inventory_load = Load::from_failure(&failure),
                    }
                }
                Task::none()
            }
            Message::EventsLoaded { generation, result } => {
                if generation == self.timeline_generation {
                    match result {
                        Ok(events) => {
                            self.timeline.set_events(events, &ctx.clock, &ctx.palette());
                            self.timeline_load = Load::Ready;
                        }
                        Err(failure) => self.timeline_load = Load::from_failure(&failure),
                    }
                }
                Task::none()
            }
            Message::ReliabilityLoaded { generation, result } => {
                if generation == self.timeline_generation && self.timeline.show_reliability() {
                    // The overlay is additive: a failed read leaves the base timeline intact.
                    if let Ok(events) = result {
                        self.timeline
                            .set_reliability(events, &ctx.clock, &ctx.palette());
                    }
                }
                Task::none()
            }
            Message::ReliabilityTabLoaded { generation, result } => {
                if generation == self.reliability_generation {
                    match result {
                        Ok(events) => {
                            self.reliability.set_events(events);
                            self.reliability_load = Load::Ready;
                        }
                        Err(failure) => self.reliability_load = Load::from_failure(&failure),
                    }
                }
                Task::none()
            }
            Message::ReliabilityTable(message) => {
                let outcome = self.reliability.update_table(message);
                let open = self.open_activated(outcome);
                Task::batch([open, self.reliability.scroll_task()])
            }
            Message::ReliabilitySearch(search) => {
                self.reliability.set_search(search);
                Task::none()
            }
            Message::ToggleReliabilityKind(kind) => {
                self.reliability.toggle_kind(kind);
                Task::none()
            }
            Message::ReliabilityRange(preset) => {
                self.reliability.set_preset(preset);
                self.load_reliability_tab()
            }
            Message::RefreshReliability => self.load_reliability_tab(),
            Message::Table(message) => {
                self.inventory.update_table(message);
                self.inventory.scroll_task()
            }
            Message::TableKey(key) => match self.tabs.selected() {
                INVENTORY_TAB => self.inventory.navigate(key),
                RELIABILITY_TAB => {
                    let outcome = self.reliability.navigate(key);
                    let open = self.open_activated(outcome);
                    Task::batch([open, self.reliability.scroll_task()])
                }
                _ => Task::none(),
            },
            Message::Search(search) => {
                self.inventory.set_search(search);
                Task::none()
            }
            Message::ToggleSource(source) => {
                self.inventory.toggle_source(source);
                Task::none()
            }
            Message::DateFrom(input) => {
                self.inventory.set_date_from(input);
                Task::none()
            }
            Message::DateTo(input) => {
                self.inventory.set_date_to(input);
                Task::none()
            }
            Message::ClearFilters => {
                self.inventory.clear_filters();
                Task::none()
            }
            Message::Range(preset) => {
                self.timeline.set_preset(preset, now());
                self.load_timeline()
            }
            Message::ToggleReliability(show) => {
                self.timeline
                    .set_show_reliability(show, &ctx.clock, &ctx.palette());
                if show {
                    self.load_reliability()
                } else {
                    Task::none()
                }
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
            Message::Export(target, format) => {
                let table = match target {
                    ExportTarget::Inventory => self.inventory.export_table(),
                    ExportTarget::Timeline => self.timeline.export_table(),
                    ExportTarget::Reliability => self.reliability.export_table(),
                };
                Task::perform(
                    save_export(table, target.base_name().to_owned(), format),
                    Message::Exported,
                )
            }
            Message::Exported(outcome) => {
                if let Some(toast) = outcome.toast() {
                    ctx.toast(toast);
                }
                Task::none()
            }
            Message::OpenEvent(index) => {
                if let Some(event) = self.timeline.event_at(index) {
                    self.open_detail(Detail::Install(event.clone()))
                } else {
                    Task::none()
                }
            }
            Message::OpenReliability(index) => {
                if let Some(event) = self.timeline.reliability_at(index) {
                    self.open_detail(Detail::Reliability(event.clone()))
                } else {
                    Task::none()
                }
            }
            Message::CloseDetail | Message::Escape => {
                self.detail = None;
                self.detail_path_available = false;
                Task::none()
            }
            Message::CopyDetails => match &self.detail {
                Some(detail) => self.copy(detail.copy_text(), ctx),
                None => Task::none(),
            },
            Message::CopyCommand => match &self.detail {
                Some(Detail::Reliability(event)) => {
                    match detail::reliability_sections(event).command {
                        Some(command) => self.copy(command, ctx),
                        None => Task::none(),
                    }
                }
                _ => Task::none(),
            },
            Message::ExePathChecked { path, available } => {
                if self.detail.as_ref().and_then(Detail::exe_path) == Some(path.as_str()) {
                    self.detail_path_available = available;
                }
                Task::none()
            }
            Message::OpenExeFolder => match self.detail.as_ref().and_then(Detail::exe_path) {
                Some(path) => Task::perform(
                    Reveal::show_in_folder_async(path.to_owned()),
                    Message::ExeFolderOpened,
                ),
                None => Task::none(),
            },
            Message::ExeFolderOpened(result) => {
                if let Err(error) = result {
                    tracing::warn!(%error, "could not open the executable directory");
                    ctx.toast(
                        ToastOptions::error("Check that the folder still exists and try again.")
                            .title("Could not open the folder"),
                    );
                }
                Task::none()
            }
        }
    }

    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        view::screen(self, ctx)
    }

    pub fn subscription(&self, ctx: &AppCtx) -> Subscription<Message> {
        let connected = matches!(ctx.connection, ConnectionStatus::Connected { .. });
        let keys = if self.availability == Availability::Ready
            && matches!(self.tabs.selected(), INVENTORY_TAB | RELIABILITY_TAB)
            && self.detail.is_none()
        {
            iced::event::listen_with(key_pressed)
        } else {
            Subscription::none()
        };
        let escape = if self.detail.is_some() {
            iced::event::listen_with(escape_pressed)
        } else {
            Subscription::none()
        };
        Subscription::batch([
            Subscription::run_with(connected, connection_changes),
            keys,
            escape,
        ])
    }

    /// Whether the tab indicator or the timeline chart moves.
    pub fn wants_frames(&self, ctx: &AppCtx) -> bool {
        self.tabs.is_animating(&ctx.clock)
            || ctx
                .clock
                .any_active([self.timeline.chart() as &dyn Animate])
    }

    /// Formats the loaded times again after the zone or clock style changed.
    pub fn on_time_settings_changed(&mut self, ctx: &AppCtx) {
        self.timeline
            .refresh_time_settings(&ctx.clock, &ctx.palette());
        self.reliability.refresh_time_settings();
    }

    fn on_connected(&mut self, ctx: &mut AppCtx) -> Task<Message> {
        let _guard = ctx.runtime.enter();
        if let Some(id) = self.subscription.take() {
            self.client.unsubscribe(id);
        }
        self.subscription = self.client.subscribe(OWNER, &Topic::Events);
        self.reload_all()
    }

    fn on_pillar(&mut self, event: PillarEvent) -> Task<Message> {
        if self.subscription != Some(event.subscription) {
            return Task::none();
        }
        match StreamMessage::parse(&event.data) {
            StreamMessage::Event(event) => match event {
                Event::Install(_) => {
                    let data = self.reload_data();
                    Task::batch([data, self.reload_reliability_if_selected()])
                }
                Event::CapabilitiesChanged(capabilities) => {
                    self.capabilities = Some(capabilities);
                    Task::none()
                }
            },
            StreamMessage::Degraded(_) => self.on_unavailable(Failure::NotConnected),
            StreamMessage::Error(failure) if failure.is_unavailable() => {
                self.on_unavailable(failure)
            }
            StreamMessage::Error(_) | StreamMessage::Ignored => Task::none(),
        }
    }

    fn on_unavailable(&mut self, failure: Failure) -> Task<Message> {
        if self.capabilities.is_none() {
            self.availability = Availability::Unavailable(failure.message());
        }
        Task::none()
    }

    fn on_capabilities(
        &mut self,
        result: Result<InstallsCapabilities, Failure>,
        ctx: &AppCtx,
    ) -> Task<Message> {
        match result {
            Ok(capabilities) => {
                if !capabilities.reliability_available && self.timeline.show_reliability() {
                    self.timeline
                        .set_show_reliability(false, &ctx.clock, &ctx.palette());
                }
                self.capabilities = Some(capabilities);
                self.availability = Availability::Ready;
                let data = self.reload_data();
                Task::batch([data, self.reload_reliability_if_selected()])
            }
            Err(failure) if failure.is_unavailable() => {
                self.availability = Availability::Unavailable(failure.message());
                Task::none()
            }
            Err(failure) => {
                self.availability = Availability::Error(failure.message());
                Task::none()
            }
        }
    }

    fn reliability_available(&self) -> bool {
        self.capabilities
            .as_ref()
            .is_some_and(|c| c.reliability_available)
    }

    fn reliability_unavailable_text(&self) -> String {
        unavailable_description(self.capabilities.as_ref())
    }

    fn open_activated(&mut self, outcome: Outcome) -> Task<Message> {
        if let Outcome::Activated(row) = outcome {
            if let Some(event) = self.reliability.event_at_row(row) {
                return self.open_detail(Detail::Reliability(event.clone()));
            }
        }
        Task::none()
    }

    /// Opens the dialog and checks whether the record's executable folder exists.
    fn open_detail(&mut self, detail: Detail) -> Task<Message> {
        self.detail_path_available = false;
        let check = detail.exe_path().map(str::to_owned).map(|path| {
            Task::perform(Reveal::is_available_async(path.clone()), move |available| {
                Message::ExePathChecked {
                    path: path.clone(),
                    available,
                }
            })
        });
        self.detail = Some(detail);
        check.unwrap_or_else(Task::none)
    }

    fn copy(&self, text: String, ctx: &mut AppCtx) -> Task<Message> {
        let copied = Copied(text);
        ctx.toast(copied.toast());
        copied.write()
    }

    fn reload_reliability_if_selected(&mut self) -> Task<Message> {
        if self.tabs.selected() == RELIABILITY_TAB {
            self.load_reliability_tab()
        } else {
            Task::none()
        }
    }

    /// Reads the reliability history for the tab's own range. Nothing is requested while no
    /// source is readable; the tab explains why instead.
    fn load_reliability_tab(&mut self) -> Task<Message> {
        if !self.reliability_available() {
            self.reliability_load = Load::Ready;
            return Task::none();
        }
        self.reliability_generation += 1;
        let generation = self.reliability_generation;
        let range = self.reliability.preset().window_ending_at(now());
        Task::perform(self.client.clone().reliability(range), move |result| {
            Message::ReliabilityTabLoaded { generation, result }
        })
    }

    /// Re-reads capabilities, which on success re-reads the data.
    fn reload_all(&mut self) -> Task<Message> {
        Task::perform(
            self.client.clone().capabilities(),
            Message::CapabilitiesLoaded,
        )
    }

    fn reload_data(&mut self) -> Task<Message> {
        self.inventory_generation += 1;
        let generation = self.inventory_generation;
        let inventory = Task::perform(self.client.clone().inventory(), move |result| {
            Message::InventoryLoaded { generation, result }
        });
        self.timeline.refresh_range(now());
        Task::batch([inventory, self.load_timeline()])
    }

    fn load_timeline(&mut self) -> Task<Message> {
        self.timeline_generation += 1;
        let generation = self.timeline_generation;
        let range = self.timeline.range();
        let events = Task::perform(self.client.clone().events(range), move |result| {
            Message::EventsLoaded { generation, result }
        });
        Task::batch([events, self.load_reliability()])
    }

    fn load_reliability(&mut self) -> Task<Message> {
        if !(self.reliability_available() && self.timeline.show_reliability()) {
            return Task::none();
        }
        let generation = self.timeline_generation;
        Task::perform(
            self.client.clone().reliability(self.timeline.range()),
            move |result| Message::ReliabilityLoaded { generation, result },
        )
    }
}

fn now() -> i64 {
    now_unix_ms()
}

fn key_pressed(
    event: iced::Event,
    status: iced::event::Status,
    _window: iced::window::Id,
) -> Option<Message> {
    if status == iced::event::Status::Captured {
        return None;
    }
    match event {
        iced::Event::Keyboard(keyboard::Event::KeyPressed { key, .. }) => {
            TableKey::from_key(&key).map(Message::TableKey)
        }
        _ => None,
    }
}

fn escape_pressed(
    event: iced::Event,
    _status: iced::event::Status,
    _window: iced::window::Id,
) -> Option<Message> {
    match event {
        iced::Event::Keyboard(keyboard::Event::KeyPressed { key, .. })
            if modal::is_escape(&key) =>
        {
            Some(Message::Escape)
        }
        _ => None,
    }
}

/// Emits the connection state once when the subscription starts and again whenever it flips.
fn connection_changes(connected: &bool) -> impl Stream<Item = Message> + use<> {
    stream::once(std::future::ready(Message::Connection(*connected))).chain(stream::pending())
}

#[cfg(test)]
mod tests {
    use iced::advanced::subscription::into_recipes;
    use tokio::runtime::Runtime;
    use uplink_proto::installs::InstallEventKind;

    use super::lib::fixtures::{event, reliability};
    use super::*;

    fn state_with_records() -> (Runtime, AppCtx, State) {
        let runtime = Runtime::new().expect("runtime");
        let mut ctx = AppCtx::detached(runtime.handle().clone());
        let mut state = State::new(&ctx);
        let ts = now();
        let _ = state.update(
            Message::EventsLoaded {
                generation: state.timeline_generation,
                result: Ok(vec![event(InstallEventKind::Installed, ts)]),
            },
            &mut ctx,
        );
        state
            .timeline
            .set_reliability(vec![reliability(ts)], &ctx.clock, &ctx.palette());
        (runtime, ctx, state)
    }

    #[test]
    fn opening_and_closing_the_detail() {
        let (_rt, mut ctx, mut state) = state_with_records();
        let _ = state.update(Message::OpenEvent(0), &mut ctx);
        assert!(matches!(state.detail, Some(Detail::Install(_))));
        let _ = state.update(Message::CloseDetail, &mut ctx);
        assert!(state.detail.is_none());

        let _ = state.update(Message::OpenReliability(0), &mut ctx);
        assert!(matches!(state.detail, Some(Detail::Reliability(_))));
        let _ = state.update(Message::Escape, &mut ctx);
        assert!(state.detail.is_none());
    }

    #[test]
    fn an_out_of_range_row_is_ignored() {
        let (_rt, mut ctx, mut state) = state_with_records();
        let _ = state.update(Message::OpenEvent(5), &mut ctx);
        let _ = state.update(Message::OpenReliability(5), &mut ctx);
        assert!(state.detail.is_none());
    }

    #[test]
    fn a_reload_leaves_the_open_detail_unchanged() {
        let (_rt, mut ctx, mut state) = state_with_records();
        let _ = state.update(Message::OpenEvent(0), &mut ctx);
        let before = state.detail.clone();
        let _ = state.update(
            Message::EventsLoaded {
                generation: state.timeline_generation,
                result: Ok(Vec::new()),
            },
            &mut ctx,
        );
        assert_eq!(state.timeline.event_count(), 0);
        assert_eq!(state.detail, before);
    }

    fn ready(state: &mut State, reliability_available: bool) {
        state.availability = Availability::Ready;
        state.capabilities = Some(InstallsCapabilities {
            reliability_available,
            ..Default::default()
        });
    }

    #[test]
    fn selecting_the_reliability_tab_starts_a_load() {
        let (_rt, mut ctx, mut state) = state_with_records();
        ready(&mut state, true);
        let before = state.reliability_generation;
        let _ = state.update(Message::Tab(RELIABILITY_TAB), &mut ctx);
        assert_eq!(state.reliability_generation, before + 1);
        let _ = state.update(Message::ReliabilityRange(TimeRangePreset::OneDay), &mut ctx);
        assert_eq!(state.reliability_generation, before + 2);
    }

    #[test]
    fn a_stale_reliability_result_is_ignored() {
        let (_rt, mut ctx, mut state) = state_with_records();
        ready(&mut state, true);
        let _ = state.update(Message::RefreshReliability, &mut ctx);
        let stale = state.reliability_generation - 1;
        let _ = state.update(
            Message::ReliabilityTabLoaded {
                generation: stale,
                result: Ok(vec![reliability(1)]),
            },
            &mut ctx,
        );
        assert_eq!(state.reliability.total(), 0);
        assert_eq!(state.reliability_load, Load::Loading);

        let _ = state.update(
            Message::ReliabilityTabLoaded {
                generation: state.reliability_generation,
                result: Ok(vec![reliability(1)]),
            },
            &mut ctx,
        );
        assert_eq!(state.reliability.total(), 1);
        assert_eq!(state.reliability_load, Load::Ready);
    }

    #[test]
    fn an_unreadable_source_loads_nothing_and_explains_why() {
        let (_rt, mut ctx, mut state) = state_with_records();
        ready(&mut state, false);
        let _ = state.update(Message::Tab(RELIABILITY_TAB), &mut ctx);
        assert_eq!(state.reliability_generation, 0);
        assert_eq!(state.reliability_load, Load::Ready);
        assert!(!state.reliability_unavailable_text().is_empty());
    }

    #[test]
    fn activating_a_reliability_row_opens_its_detail() {
        let (_rt, mut ctx, mut state) = state_with_records();
        ready(&mut state, true);
        state.reliability.set_events(vec![reliability(5)]);
        let _ = state.open_activated(Outcome::Activated(0));
        assert!(matches!(state.detail, Some(Detail::Reliability(_))));
        let _ = state.update(Message::Escape, &mut ctx);
        let _ = state.open_activated(Outcome::Activated(4));
        assert!(state.detail.is_none());
    }

    #[test]
    fn the_escape_subscription_runs_only_while_open() {
        let (_rt, mut ctx, mut state) = state_with_records();
        let idle = into_recipes(state.subscription(&ctx)).len();
        let _ = state.update(Message::OpenEvent(0), &mut ctx);
        assert_eq!(into_recipes(state.subscription(&ctx)).len(), idle + 1);
    }
}
