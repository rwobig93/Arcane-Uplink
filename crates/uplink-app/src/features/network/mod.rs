//! Network screen: live per-app bandwidth, per-host aggregation, per-app history, the endpoint
//! map and the "new app first seen" feed.

mod actions;
mod client;
mod geoip;
mod grid;
mod history;
mod history_entries;
mod home;
pub mod lib;
pub mod map;
mod new_apps;
mod retained;
mod row_menu;
mod rows;
mod shared_feed;
mod view;

use std::time::Instant;

use iced::event::Status;
use iced::futures::stream::{self, Stream};
use iced::futures::StreamExt;
use iced::{Element, Event, Subscription, Task};
use uplink_host::shell_actions::ServiceGui;
use uplink_proto::agent::GeoIpView;
use uplink_proto::network::{
    AppRef, Event as NetworkEvent, FlowTable, GeoIpStatus, NetworkCapabilities, Topic,
    TrafficHistory,
};
use uplink_proto::query::{TimeRange, UnixMs};

use self::actions::NetworkAction;
pub use self::client::LIVE_INTERVAL_MS;
use self::client::{stream_source, Failure, FirstSeenHistory, NetworkClient, StreamMessage};
use self::geoip::{database_missing, GeoIp};
use self::grid::Grid;
use self::history::History;
pub use self::history::HistoryScope;
use self::history_entries::{HistoryEntries, Slot};
use self::home::HomeLocationPrompt;
use self::lib::degraded_labels::NetworkDataAvailability;
use self::new_apps::{NewAppFeed, HISTORY_LIMIT};
use self::row_menu::{PendingMenu, RowSource};
use self::rows::{EndpointRow, HostRow, LiveRow};
#[cfg(test)]
pub(crate) use self::shared_feed::tests::live_view as live_view_fixture;
pub use self::shared_feed::{LiveSnapshot, SharedLiveFeed};
pub use self::view::AppChoice;
use crate::config::{HomeLocation, NetworkRateUnit, UiConfig};
use crate::features::Route;
use crate::kit::combobox::ComboboxMessage;
use crate::kit::context_area::ContextTrigger;
use crate::kit::last_updated::{now_ms, ticks};
use crate::kit::range_picker::TimeRangePreset;
use crate::kit::search_field::matches;
use crate::kit::table::{TableKey, TableMessage};
use crate::kit::tabs::{TabItem, TabsState};
use crate::motion::Animate;
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::shell::pillar::PillarEvent;
use crate::shell::selection::{Progress, Selection as DeepSelection};
use uplink_core::time::now_unix_ms;

pub(crate) const OWNER: &str = "network";
const LIVE_TAB: usize = 0;
const HOSTS_TAB: usize = 1;
const HISTORY_TAB: usize = 2;
const MAP_TAB: usize = 3;
const NEW_APPS_TAB: usize = 4;
/// Deep-link names of the tabs, in tab order.
pub const TAB_SLUGS: [&str; 5] = ["live", "hosts", "history", "map", "new-apps"];
const TABLE_HEIGHT: f32 = 360.0;
const DETAIL_HEIGHT: f32 = 240.0;

#[derive(Debug)]
pub struct State {
    client: NetworkClient,
    tabs: TabsState,
    tab_items: Vec<TabItem>,
    /// What `shared` showed after this screen last wrote to it; views borrow from it.
    feed: LiveSnapshot,
    /// The live feed this screen fills, shared with the network map widgets.
    shared: SharedLiveFeed,
    capabilities: Option<NetworkCapabilities>,
    live_sub: Option<u64>,
    activity_sub: Option<u64>,
    unit: NetworkRateUnit,
    live: Grid<LiveRow>,
    live_detail: Grid<EndpointRow>,
    hosts: Grid<HostRow>,
    host_detail: Grid<EndpointRow>,
    history: History,
    history_entries: HistoryEntries,
    new_apps: NewAppFeed,
    home: HomeLocationPrompt,
    geoip: GeoIp,
    map: map::State,
    /// Filter query of the Live, Remote servers and New apps tabs; cleared when the tab changes.
    filter: String,
    /// The filter hides every live app, so the table shows "No matches" instead of its empty text.
    live_filtered_out: bool,
    /// Installed Linux service managers, found once.
    service_guis: Vec<ServiceGui>,
    guis_probed: bool,
}

#[derive(Debug, Clone)]
pub enum Message {
    Pillar(PillarEvent),
    /// The topics the screen should keep open changed.
    Active(Topics),
    /// Once a second while the screen is shown: keeps relative ages fresh. Off the screen, only
    /// while a wanted live topic has yet to open.
    Tick(Instant),
    Key(TableKey),
    Tab(usize),
    Filter(String),
    Live(TableMessage),
    LiveDetail(TableMessage),
    Hosts(TableMessage),
    HostDetail(TableMessage),
    CloseLiveDetail,
    CloseHostDetail,
    HistoryApp(ComboboxMessage<AppChoice>),
    /// Opens the History tab scoped to one app.
    OpenHistory(HistoryScope),
    /// Drops the app scope and the entries filter; the range stays.
    HistoryResetScope,
    HistoryApps {
        generation: u64,
        result: Result<Vec<AppRef>, Failure>,
    },
    HistoryPreset(TimeRangePreset),
    HistoryBrush(TimeRange),
    HistoryLegend(usize),
    HistoryLoaded {
        generation: u64,
        result: Result<TrafficHistory, Failure>,
    },
    HistoryTable(TableMessage),
    HistoryFilter(String),
    /// The chart point under the pointer, or `None` once it leaves the plot.
    HistoryHover(Option<UnixMs>),
    /// A debounce for the entries table elapsed.
    HistoryEntriesSettled {
        generation: u64,
        slot: Slot,
    },
    HistoryEntriesLoaded {
        generation: u64,
        slot: Slot,
        result: Result<FlowTable, Failure>,
    },
    HomeLocate,
    HomeLocated(Result<HomeLocation, String>),
    HomeIgnore,
    HomeCoordinates(String),
    HomeSubmit,
    HomeOpenHelp,
    HomeCloseHelp,
    Map(map::Message),
    NewAppsLoaded(Result<FirstSeenHistory, Failure>),
    NewAppsPreset(TimeRangePreset),
    NewAppsBrush(TimeRange),
    NewAppsClearSelection,
    GeoipLoaded(Result<GeoIpView, Failure>),
    /// Switches unattended GeoIP downloads on or off.
    GeoipDownload(bool),
    GeoipRefresh,
    GeoipSettled(Result<GeoIpView, Failure>),
    /// A menu item that stays on this screen was chosen.
    Action(NetworkAction),
    ActionDone(Result<(), String>),
    /// A row menu is ready to open.
    MenuReady(Box<PendingMenu>),
    ServiceGuisFound(Vec<ServiceGui>),
    /// A New apps row asked for its menu.
    NewAppMenu {
        key: String,
        trigger: ContextTrigger,
    },
}

impl State {
    /// The home location prompt holds typed text or its help dialog.
    pub fn blocks_restart(&self, config: &UiConfig) -> bool {
        self.home.blocks_restart(config)
    }

    pub fn new(ctx: &AppCtx) -> Self {
        let client = NetworkClient::new(ctx.host.clone());
        Self {
            client,
            tabs: TabsState::new(LIVE_TAB),
            tab_items: ["Live", "Remote servers", "History", "Map", "New apps"]
                .into_iter()
                .map(TabItem::new)
                .collect(),
            feed: ctx.network_live.snapshot(),
            shared: ctx.network_live.clone(),
            capabilities: None,
            live_sub: None,
            activity_sub: None,
            unit: ctx.ui.network_rate_unit,
            live: Grid::new(
                LiveRow::columns(),
                LiveRow::key,
                Message::Live,
                TABLE_HEIGHT,
                "No apps are using the network right now",
            )
            .with_row_context(),
            live_detail: Grid::new(
                EndpointRow::columns(),
                EndpointRow::key,
                Message::LiveDetail,
                DETAIL_HEIGHT,
                "No connections yet",
            )
            .with_row_context(),
            hosts: Grid::new(
                HostRow::columns(),
                HostRow::key,
                Message::Hosts,
                TABLE_HEIGHT,
                "No remote servers yet",
            )
            .with_row_context(),
            host_detail: Grid::new(
                EndpointRow::columns(),
                EndpointRow::key,
                Message::HostDetail,
                DETAIL_HEIGHT,
                "No connections yet",
            )
            .with_row_context(),
            history: History::default(),
            history_entries: HistoryEntries::default(),
            new_apps: NewAppFeed::new(now_unix_ms()),
            home: HomeLocationPrompt::default(),
            geoip: GeoIp::default(),
            map: map::State::new(),
            filter: String::new(),
            live_filtered_out: false,
            service_guis: Vec::new(),
            guis_probed: false,
        }
    }

    pub fn update(&mut self, message: Message, ctx: &mut AppCtx) -> Task<Message> {
        match message {
            Message::Pillar(event) => self.on_pillar(event, ctx),
            Message::Active(active) => self.set_active(active, ctx),
            Message::Tick(_) => {
                let load = self.ensure_subscribed(Self::topics(ctx), ctx);
                self.sync_unit(ctx);
                let map = if Self::topics(ctx).activity {
                    self.tick_map()
                } else {
                    Task::none()
                };
                Task::batch([load, map])
            }
            Message::Key(key) => self.on_key(key, ctx),
            Message::Tab(index) => self.select_tab(index, ctx),
            Message::OpenHistory(scope) => {
                self.history
                    .select_app(scope.app_identity_id, scope.display_name);
                self.select_tab(HISTORY_TAB, ctx)
            }
            Message::HistoryResetScope => {
                self.history.clear_scope();
                self.history_entries.set_filter(String::new());
                self.load_history_if_needed(ctx)
            }
            Message::Filter(query) => {
                self.filter = query;
                self.rebuild(ctx);
                Task::none()
            }
            Message::Live(message) => {
                let menu = self.row_menu(RowSource::Live, &message);
                let task = self.live.update(message);
                self.rebuild_details(ctx);
                Task::batch([task, menu])
            }
            Message::Hosts(message) => {
                let menu = self.row_menu(RowSource::Hosts, &message);
                let task = self.hosts.update(message);
                self.rebuild_details(ctx);
                Task::batch([task, menu])
            }
            Message::LiveDetail(message) => {
                let menu = self.row_menu(RowSource::LiveDetail, &message);
                Task::batch([self.live_detail.update(message), menu])
            }
            Message::HostDetail(message) => {
                let menu = self.row_menu(RowSource::HostDetail, &message);
                Task::batch([self.host_detail.update(message), menu])
            }
            Message::CloseLiveDetail => {
                self.live.clear_selection();
                self.rebuild_details(ctx);
                Task::none()
            }
            Message::CloseHostDetail => {
                self.hosts.clear_selection();
                self.rebuild_details(ctx);
                Task::none()
            }
            Message::HistoryApp(message) => {
                self.history.update_picker(message);
                self.load_history_if_needed(ctx)
            }
            Message::HistoryApps { generation, result } => {
                self.history.on_apps(generation, result);
                Task::none()
            }
            Message::HistoryPreset(preset) => {
                self.history.select_preset(preset);
                self.history.clear();
                let apps = self.history.load_apps(&self.client, now_unix_ms());
                Task::batch([self.load_history_if_needed(ctx), apps])
            }
            Message::HistoryBrush(window) => {
                self.history.brush(window, &ctx.clock);
                self.history_entries.schedule_range()
            }
            Message::HistoryLegend(index) => {
                self.history.chart_mut().toggle_series(index, &ctx.clock);
                Task::none()
            }
            Message::HistoryLoaded { generation, result } => {
                let applied = self.history.on_loaded(
                    generation,
                    result,
                    ctx.ui.network_rate_unit,
                    now_unix_ms(),
                    &ctx.clock,
                );
                if applied {
                    self.sync_history_entries(ctx);
                    self.history_entries.schedule_range()
                } else {
                    Task::none()
                }
            }
            Message::HistoryTable(message) => {
                let menu = self.row_menu(RowSource::History, &message);
                Task::batch([self.history_entries.update(message), menu])
            }
            Message::HistoryFilter(query) => {
                self.history_entries.set_filter(query);
                Task::none()
            }
            Message::HistoryHover(point) => self
                .history_entries
                .on_hover(point, self.history.selected_app()),
            Message::HistoryEntriesSettled { generation, slot } => {
                let window = self.history.visible_range(now_unix_ms());
                self.history_entries.on_settled(
                    generation,
                    slot,
                    &self.client,
                    window,
                    self.history.selected_app(),
                )
            }
            Message::HistoryEntriesLoaded {
                generation,
                slot,
                result,
            } => {
                self.history_entries.on_loaded(
                    generation,
                    slot,
                    result,
                    self.history.selected_app(),
                );
                Task::none()
            }
            Message::HomeLocate => self.home.locate(),
            Message::HomeLocated(result) => {
                self.home.located(result, ctx);
                Task::none()
            }
            Message::HomeIgnore => {
                self.home.ignore(ctx);
                Task::none()
            }
            Message::HomeCoordinates(text) => {
                self.home.set_coordinates(text);
                Task::none()
            }
            Message::HomeOpenHelp => {
                self.home.open_help();
                Task::none()
            }
            Message::HomeCloseHelp => {
                self.home.close_help();
                Task::none()
            }
            Message::HomeSubmit => {
                self.home.submit(ctx);
                Task::none()
            }
            Message::Map(message) => {
                let menu = match &message {
                    map::Message::Table(table) => self.row_menu(RowSource::Map, table),
                    map::Message::MarkerMenu {
                        id: Some(id),
                        position,
                        geo,
                    } => self.marker_menu(id, *position, *geo, ctx),
                    _ => Task::none(),
                };
                let task = self
                    .map
                    .update(message, &self.client, ctx)
                    .map(Message::Map);
                self.sync_map(ctx, false);
                Task::batch([task, menu])
            }
            Message::NewAppsLoaded(result) => {
                match result {
                    // A reply for a range the user has since left must not replace the list.
                    Ok(history) if self.new_apps.expects(history.range) => {
                        self.new_apps
                            .on_history(&history.records, history.recorded, &ctx.clock);
                    }
                    Ok(_) => {}
                    Err(failure) => self.new_apps.set_load_error(failure.message()),
                }
                Task::none()
            }
            Message::NewAppsPreset(preset) => {
                self.new_apps.select_preset(preset);
                self.load_new_apps()
            }
            Message::NewAppsBrush(window) => {
                self.new_apps.brush(window);
                Task::none()
            }
            Message::NewAppsClearSelection => {
                self.new_apps.clear_selection();
                Task::none()
            }
            Message::GeoipLoaded(result) => {
                self.geoip.loaded(result);
                self.rebuild(ctx);
                Task::none()
            }
            Message::GeoipDownload(enabled) => {
                self.geoip.begin();
                Task::perform(
                    self.client.clone().set_geoip_download(enabled),
                    Message::GeoipSettled,
                )
            }
            Message::GeoipRefresh => {
                self.geoip.begin();
                Task::perform(self.client.clone().refresh_geoip(), Message::GeoipSettled)
            }
            Message::GeoipSettled(result) => {
                if let Some(failure) = self.geoip.settled(result) {
                    ctx.toast_failure("GeoIP database", &failure);
                    if failure == Failure::Unconfirmed {
                        return Task::perform(self.client.clone().geoip(), Message::GeoipLoaded);
                    }
                } else if let Some(status) = self.geoip.reported_status() {
                    // The refresh reply says Updating before the capabilities stream does.
                    if let Some(capabilities) = &mut self.capabilities {
                        capabilities.geoip = status.clone();
                    }
                }
                self.rebuild(ctx);
                Task::none()
            }
            Message::Action(action) => self.run_action(action, ctx),
            Message::ActionDone(result) => {
                Self::action_done(result, ctx);
                Task::none()
            }
            Message::MenuReady(pending) => {
                self.open_menu(*pending, ctx);
                Task::none()
            }
            Message::ServiceGuisFound(found) => {
                self.service_guis = found;
                Task::none()
            }
            Message::NewAppMenu { key, trigger } => {
                let Some(entry) = self.new_apps.entry(&key) else {
                    return Task::none();
                };
                let (app, host) = (entry.app_target.clone(), entry.host_target.clone());
                self.request_menu(actions::Surface::NewApps, Some(app), host, trigger)
            }
        }
    }

    /// Opens the History tab on the app a deep link names (`scope=<app name>`) once the app list
    /// has loaded.
    pub fn apply_selection(
        &mut self,
        selection: &DeepSelection,
        ctx: &mut AppCtx,
    ) -> Progress<Message> {
        let Some(name) = selection.get("scope") else {
            return Progress::done(Task::none());
        };
        if !self.history.apps_listed() {
            return Progress::waiting();
        }
        let Some(app) = self.history.app_named(name).cloned() else {
            tracing::info!(
                scope = name,
                "a deep link names no app with traffic history"
            );
            return Progress::done(Task::none());
        };
        let scope = HistoryScope {
            app_identity_id: app.id,
            display_name: app.name,
        };
        Progress::done(self.update(Message::OpenHistory(scope), ctx))
    }

    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        view::screen(self, ctx)
    }

    pub fn dialog<'a>(&'a self, ctx: &ViewCtx) -> Option<Element<'a, Message>> {
        self.home.help_dialog(ctx.palette)
    }

    #[cfg(test)]
    pub fn open_test_dialog(&mut self) -> Message {
        self.home.open_help();
        Message::HomeCloseHelp
    }

    pub fn subscription(&self, ctx: &AppCtx) -> Subscription<Message> {
        let topics = Self::topics(ctx);
        let shown = topics.activity;
        // Off the page the ticks only retry a live topic that failed to open.
        let retry = topics.live && self.live_sub.is_none();
        Subscription::batch([
            Subscription::run_with(topics, topic_changes).map(Message::Active),
            if shown || retry {
                ticks().map(Message::Tick)
            } else {
                Subscription::none()
            },
            if shown {
                iced::event::listen_with(key_event)
            } else {
                Subscription::none()
            },
            self.map.subscription(ctx).map(Message::Map),
        ])
    }

    /// Whether the tab indicator, a chart or, while the map tab shows, its timeline moves.
    pub fn wants_frames(&self, ctx: &AppCtx) -> bool {
        let shown = Self::topics(ctx).activity;
        self.tabs.is_animating(&ctx.clock)
            || self.history.chart().is_animating(&ctx.clock)
            || self.new_apps.chart().is_animating(&ctx.clock)
            || (shown && self.tabs.selected() == MAP_TAB && self.map.is_animating(ctx))
    }

    fn topics(ctx: &AppCtx) -> Topics {
        wanted(ctx.route, ctx.main_visible, ctx.network_map_widgets > 0)
    }

    /// Opens and closes the pillar subscriptions to match `topics`.
    fn set_active(&mut self, topics: Topics, ctx: &AppCtx) -> Task<Message> {
        let closing = [
            (!topics.live).then(|| self.live_sub.take()),
            (!topics.activity).then(|| self.activity_sub.take()),
        ];
        for id in closing.into_iter().flatten().flatten() {
            self.client.unsubscribe(id);
        }
        // Frames that arrived while the page was hidden only updated the shared feed.
        if topics.activity {
            self.rebuild(ctx);
        }
        let guis = if topics.activity {
            self.probe_service_guis()
        } else {
            Task::none()
        };
        Task::batch([self.ensure_subscribed(topics, ctx), guis])
    }

    /// Refreshes the map timeline's bounds and bar series while the Map tab is selected.
    fn tick_map(&mut self) -> Task<Message> {
        if self.tabs.selected() != MAP_TAB {
            return Task::none();
        }
        self.map
            .on_tick(&self.client, now_unix_ms())
            .map(Message::Map)
    }

    /// Loads recorded first-seen events; a failure keeps the live entries and is shown on the tab.
    fn load_new_apps(&mut self) -> Task<Message> {
        let range = self.new_apps.begin_load(now_unix_ms());
        Task::perform(
            self.client.clone().first_seen_history(range, HISTORY_LIMIT),
            Message::NewAppsLoaded,
        )
    }

    /// The live capabilities' GeoIP state, else what the last agent reply said.
    fn geoip_status(&self) -> Option<&GeoIpStatus> {
        self.capabilities
            .as_ref()
            .map(|capabilities| &capabilities.geoip)
            .or_else(|| self.geoip.reported_status())
    }

    fn availability(&self) -> NetworkDataAvailability {
        NetworkDataAvailability::derive(self.capabilities.as_ref())
    }

    /// Opens whichever wanted topics are not open yet; a failed attempt is retried on the next
    /// tick. Reloads the first-seen history whenever the activity topic is newly opened.
    fn ensure_subscribed(&mut self, topics: Topics, ctx: &AppCtx) -> Task<Message> {
        let _guard = ctx.runtime.enter();
        if topics.live && self.live_sub.is_none() {
            self.live_sub = self.client.subscribe(
                OWNER,
                &Topic::Live {
                    interval_ms: LIVE_INTERVAL_MS,
                },
            );
        }
        if topics.activity && self.activity_sub.is_none() {
            self.activity_sub = self.client.subscribe(OWNER, &Topic::Activity);
            if self.activity_sub.is_some() {
                return self.load_new_apps();
            }
        }
        Task::none()
    }

    fn on_pillar(&mut self, event: PillarEvent, ctx: &mut AppCtx) -> Task<Message> {
        if event.is_resync() {
            // Live snapshots are replaced by the next one; only the activity feed has gaps.
            return if self.activity_sub.is_some() && Self::topics(ctx).activity {
                self.load_new_apps()
            } else {
                Task::none()
            };
        }
        let is_live = Some(event.subscription) == self.live_sub;
        let is_activity = Some(event.subscription) == self.activity_sub;
        if !is_live && !is_activity {
            return Task::none();
        }
        self.sync_unit(ctx);
        let source = stream_source(&event.data);
        match StreamMessage::parse(&event.data) {
            StreamMessage::Event(event) => match event {
                NetworkEvent::Live(view) if is_live => {
                    self.capabilities = Some(view.capabilities.clone());
                    self.shared.on_event(source, view, now_ms());
                    self.feed = self.shared.snapshot();
                    // Kept open for a map widget only: the tables catch up when the page shows.
                    if !Self::topics(ctx).activity {
                        return Task::none();
                    }
                    self.rebuild(ctx);
                    self.load_history_if_needed(ctx)
                }
                NetworkEvent::Activity(activity) if is_activity => {
                    self.new_apps.on_activity(&activity, &ctx.clock);
                    Task::none()
                }
                NetworkEvent::CapabilitiesChanged(capabilities) => {
                    self.capabilities = Some(capabilities);
                    self.rebuild(ctx);
                    Task::none()
                }
                NetworkEvent::Live(_) | NetworkEvent::Activity(_) => Task::none(),
            },
            StreamMessage::Ignored => Task::none(),
            StreamMessage::Degraded(_) => {
                let reason = Failure::NotConnected.message();
                if is_live {
                    self.shared.on_degraded(reason);
                    self.feed = self.shared.snapshot();
                } else {
                    self.new_apps.set_degraded(Some(reason));
                }
                Task::none()
            }
            StreamMessage::Error(failure) => {
                if is_live {
                    self.shared.on_error(failure.message());
                    self.feed = self.shared.snapshot();
                } else {
                    self.new_apps.set_degraded(Some(failure.message()));
                }
                Task::none()
            }
        }
    }

    fn on_key(&mut self, key: TableKey, ctx: &AppCtx) -> Task<Message> {
        let task = match self.tabs.selected() {
            LIVE_TAB => self.live.navigate(key),
            HOSTS_TAB => self.hosts.navigate(key),
            HISTORY_TAB => return self.history_entries.navigate(key),
            MAP_TAB => return self.map.navigate(key).map(Message::Map),
            _ => return Task::none(),
        };
        self.rebuild_details(ctx);
        task
    }

    /// Rebuilds every table when the rate unit setting changed, so the switch applies at once.
    fn sync_unit(&mut self, ctx: &AppCtx) {
        if ctx.ui.network_rate_unit == self.unit {
            return;
        }
        self.rebuild(ctx);
        self.history
            .refresh_unit(self.unit, now_unix_ms(), &ctx.clock);
    }

    fn rebuild(&mut self, ctx: &AppCtx) {
        self.unit = ctx.ui.network_rate_unit;
        let availability = self.availability();
        // Rows already shown stay when there is no view; only a feed that never had
        // one starts empty.
        if let Some(view) = self.feed.view() {
            let mut rows = LiveRow::build(&view.apps, &view.flows, &availability, self.unit);
            let total = rows.len();
            rows.retain(|row| matches(&self.filter, &row.search_text()));
            self.live_filtered_out = total > 0 && rows.is_empty();
            self.live.set_rows(rows);
            let hosts = lib::aggregate_by_host::aggregate_flows_by_host(&view.flows);
            let mut rows = HostRow::build(&hosts, &availability);
            rows.retain(|row| matches(&self.filter, &row.host));
            self.hosts.set_rows(rows);
        }
        self.rebuild_details(ctx);
        self.sync_map(ctx, true);
        self.sync_history_entries(ctx);
    }

    /// Brings the History entries table's row inputs in line with the current settings.
    fn sync_history_entries(&mut self, ctx: &AppCtx) {
        self.history_entries.set_inputs(map::EntryInputs {
            availability: self.availability(),
            unit: ctx.ui.network_rate_unit,
            geoip_missing: database_missing(self.geoip_status()),
        });
    }

    /// Brings the map's entries table in line with the flows it shows; `live_changed` says the
    /// live flows were replaced since the last call.
    fn sync_map(&mut self, ctx: &AppCtx, live_changed: bool) {
        if self.tabs.selected() != MAP_TAB {
            return;
        }
        let inputs = map::EntryInputs {
            availability: self.availability(),
            unit: ctx.ui.network_rate_unit,
            geoip_missing: database_missing(self.geoip_status()),
        };
        let live = self
            .feed
            .view()
            .map_or(&[][..], |view| view.flows.as_slice());
        self.map.sync(live, inputs, live_changed);
    }

    /// Endpoint detail tables for the selected app and the selected host.
    fn rebuild_details(&mut self, ctx: &AppCtx) {
        let unit = ctx.ui.network_rate_unit;
        let availability = self.availability();
        let geoip_missing = database_missing(self.geoip_status());
        let flows = self
            .feed
            .view()
            .map_or(&[][..], |view| view.flows.as_slice());

        let app = self.live.selected_key();
        self.live_detail.set_rows(EndpointRow::build(
            flows
                .iter()
                .filter(|flow| app == Some(flow.app.app_identity_id.as_str())),
            &availability,
            unit,
            geoip_missing,
        ));
        let host = self.hosts.selected_key();
        self.host_detail.set_rows(EndpointRow::build(
            flows
                .iter()
                .filter(|flow| host.is_some_and(|host| flow.remote.ip.to_string() == host)),
            &availability,
            unit,
            geoip_missing,
        ));
    }

    fn select_tab(&mut self, index: usize, ctx: &mut AppCtx) -> Task<Message> {
        self.tabs.select(index, &ctx.clock);
        if !self.filter.is_empty() {
            self.filter.clear();
            self.rebuild(ctx);
        }
        let new_apps = if index == NEW_APPS_TAB {
            self.load_new_apps()
        } else {
            Task::none()
        };
        let apps = if index == HISTORY_TAB {
            self.history.load_apps(&self.client, now_unix_ms())
        } else {
            Task::none()
        };
        let geoip = if index == HOSTS_TAB && self.geoip.needs_load() {
            Task::perform(self.client.clone().geoip(), Message::GeoipLoaded)
        } else {
            Task::none()
        };
        let map = self.tick_map();
        self.sync_map(ctx, true);
        Task::batch([self.load_history_if_needed(ctx), new_apps, apps, geoip, map])
    }

    /// Loads the history chart when its tab is shown and it is not showing the effective app.
    fn load_history_if_needed(&mut self, _ctx: &AppCtx) -> Task<Message> {
        if self.tabs.selected() != HISTORY_TAB {
            return Task::none();
        }
        if !self.history.needs_load() {
            return Task::none();
        }
        self.history.load(&self.client, now_unix_ms())
    }
}

fn key_event(event: Event, status: Status, _window: iced::window::Id) -> Option<Message> {
    if status != Status::Ignored {
        return None;
    }
    match event {
        Event::Keyboard(iced::keyboard::Event::KeyPressed { key, .. }) => {
            TableKey::from_key(&key).map(Message::Key)
        }
        _ => None,
    }
}

fn topic_changes(topics: &Topics) -> impl Stream<Item = Topics> + use<> {
    stream::once(std::future::ready(*topics)).chain(stream::pending())
}

/// The pillar topics the Network screen keeps open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Topics {
    /// Live traffic, which also feeds the network map widgets.
    live: bool,
    /// New-app activity; only while the screen itself is on show, which it also stands for.
    activity: bool,
}

/// Live runs while the screen shows in a visible main window or a map widget shows; activity
/// only with the screen.
fn wanted(route: Route, main_visible: bool, map_widgets_open: bool) -> Topics {
    let shown = route == Route::Network && main_visible;
    Topics {
        live: shown || map_widgets_open,
        activity: shown,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use uplink_host::ipc::RouteMode;
    use uplink_proto::network::{
        AppRef, AppTraffic, CollectionMode, LiveView, NetworkCapabilities,
    };

    use super::*;

    fn live_view(names: &[&str], ts: i64) -> LiveView {
        LiveView {
            ts_unix_ms: ts,
            window_ms: 1000,
            apps: names
                .iter()
                .map(|name| AppTraffic {
                    app: AppRef {
                        app_identity_id: format!("id-{name}"),
                        display_name: (*name).into(),
                        exe_path: None,
                        pid: None,
                        services: vec![],
                        systemd_unit: None,
                        system_process: false,
                    },
                    tx_bps: Some(1.0),
                    rx_bps: Some(1.0),
                    bytes_sent: Some(1),
                    bytes_recv: Some(1),
                    active_flows: 1,
                })
                .collect(),
            flows: vec![],
            capabilities: NetworkCapabilities {
                mode: CollectionMode::Full,
                byte_counts_available: true,
                all_processes_visible: true,
                dns_names_available: true,
                service_attribution_available: true,
                events_lost: 0,
                degraded_reason: None,
                geoip: Default::default(),
            },
        }
    }

    #[test]
    fn the_live_filter_applies_through_rebuild_and_survives_a_refresh() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let mut ctx = AppCtx::detached(runtime.handle().clone());
        let mut state = State::new(&ctx);
        let names = ["alpha one", "beta two"];
        state
            .shared
            .on_event(RouteMode::Agent, live_view(&names, 1), 10);
        state.feed = state.shared.snapshot();
        state.rebuild(&ctx);
        assert_eq!(state.live.len(), 2);

        let _ = state.update(Message::Filter("one".into()), &mut ctx);
        assert_eq!(state.live.len(), 1);
        assert!(!state.live_filtered_out);

        state
            .shared
            .on_event(RouteMode::Agent, live_view(&names, 2), 20);
        state.feed = state.shared.snapshot();
        state.rebuild(&ctx);
        assert_eq!(state.live.len(), 1);

        let _ = state.update(Message::Filter("nothing".into()), &mut ctx);
        assert!(state.live.is_empty());
        assert!(state.live_filtered_out);

        let _ = state.update(Message::Filter(String::new()), &mut ctx);
        assert_eq!(state.live.len(), 2);
        assert!(!state.live_filtered_out);
    }

    fn topics(live: bool, activity: bool) -> Topics {
        Topics { live, activity }
    }

    #[test]
    fn subscriptions_follow_route_window_visibility_and_map_widgets() {
        assert_eq!(wanted(Route::Network, true, false), topics(true, true));
        assert_eq!(wanted(Route::Network, false, false), topics(false, false));
        assert_eq!(wanted(Route::Overview, true, false), topics(false, false));
        assert_eq!(wanted(Route::Network, true, true), topics(true, true));
        assert_eq!(
            wanted(Route::Overview, true, true),
            topics(true, false),
            "a map widget keeps live traffic off the page, never activity"
        );
        assert_eq!(
            wanted(Route::Network, false, true),
            topics(true, false),
            "and while the main window is hidden"
        );
        assert_eq!(wanted(Route::Overview, false, true), topics(true, false));
    }

    fn live_event(subscription: u64, view: LiveView) -> Message {
        let message = uplink_host::ipc::PillarMessage::Event {
            source: RouteMode::Agent,
            data: serde_json::to_value(NetworkEvent::Live(Arc::new(view))).unwrap(),
        };
        Message::Pillar(PillarEvent {
            subscription,
            data: serde_json::to_value(message).unwrap(),
        })
    }

    #[test]
    fn a_lagged_subscription_reloads_the_activity_feed_only_while_it_is_shown() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let mut ctx = AppCtx::detached(runtime.handle().clone());
        let mut state = State::new(&ctx);
        state.activity_sub = Some(42);
        ctx.route = Route::Network;
        ctx.main_visible = false;
        assert_eq!(state.on_pillar(PillarEvent::resync(), &mut ctx).units(), 0);
        ctx.main_visible = true;
        assert!(state.on_pillar(PillarEvent::resync(), &mut ctx).units() > 0);
    }

    #[test]
    fn a_live_frame_off_the_page_feeds_the_map_widgets_and_the_tables_catch_up_later() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let mut ctx = AppCtx::detached(runtime.handle().clone());
        let mut state = State::new(&ctx);
        ctx.route = Route::Overview;
        ctx.main_visible = false;
        ctx.network_map_widgets = 1;
        state.live_sub = Some(41);

        let _ = state.update(live_event(41, live_view(&["alpha", "beta"], 5)), &mut ctx);
        let shared = ctx.network_live.snapshot();
        assert_eq!(shared.view().map(|v| v.ts_unix_ms), Some(5));
        assert_eq!(state.feed.view().map(|v| v.ts_unix_ms), Some(5));
        assert!(state.live.is_empty(), "hidden tables are not rebuilt");

        let _ = state.update(live_event(99, live_view(&["other"], 6)), &mut ctx);
        assert_eq!(
            ctx.network_live.snapshot().view().map(|v| v.ts_unix_ms),
            Some(5),
            "a frame of another subscription is not applied"
        );

        ctx.route = Route::Network;
        ctx.main_visible = true;
        let _ = state.update(Message::Active(State::topics(&ctx)), &mut ctx);
        assert_eq!(state.live.len(), 2);
    }

    #[test]
    fn closing_the_last_reader_closes_the_live_topic_and_a_map_widget_never_opens_activity() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let mut ctx = AppCtx::detached(runtime.handle().clone());
        let mut state = State::new(&ctx);
        state.live_sub = Some(41);
        state.activity_sub = Some(42);

        let _ = state.update(Message::Active(topics(true, false)), &mut ctx);
        assert_eq!(state.live_sub, Some(41), "the open live topic is kept");
        assert_eq!(state.activity_sub, None);

        let _ = state.update(Message::Active(topics(false, false)), &mut ctx);
        assert_eq!(state.live_sub, None);
        assert_eq!(state.activity_sub, None);
    }

    #[test]
    fn a_live_frame_in_history_mode_keeps_the_map_and_still_feeds_the_tables_and_widgets() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let mut ctx = AppCtx::detached(runtime.handle().clone());
        let mut state = State::new(&ctx);
        ctx.route = Route::Network;
        ctx.main_visible = true;
        state.live_sub = Some(41);
        let now = now_unix_ms();
        let recorded = vec![map::located_flow("9.9.9.9", 10.0, 20.0)];
        state.map.pin_history(now, now - 5 * 60_000, recorded);
        assert!(state.map.is_historical());

        let mut view = live_view(&["alpha"], 7);
        view.flows = vec![map::located_flow("1.1.1.1", 1.0, 2.0)];
        let _ = state.update(live_event(41, view), &mut ctx);

        let live = state.feed.view().expect("live view").flows.clone();
        assert_eq!(live.len(), 1);
        let shown = state.map.flows(&live);
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].remote.ip.to_string(), "9.9.9.9");
        assert_eq!(state.live.len(), 1, "the Live tab keeps updating");
        let widget = ctx.network_live.snapshot();
        let widget_flows = &widget.view().expect("shared view").flows;
        assert_eq!(
            widget_flows[0].remote.ip.to_string(),
            "1.1.1.1",
            "map widgets keep reading the live feed"
        );
    }

    #[test]
    fn the_filter_is_cleared_when_the_tab_changes() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let mut ctx = AppCtx::detached(runtime.handle().clone());
        let mut state = State::new(&ctx);
        let _ = state.update(Message::Filter("example".into()), &mut ctx);
        assert_eq!(state.filter, "example");
        let _ = state.update(Message::Tab(HOSTS_TAB), &mut ctx);
        assert!(state.filter.is_empty());
    }

    #[test]
    fn opening_the_history_scopes_it_and_reset_clears_scope_and_entries_filter() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let mut ctx = AppCtx::detached(runtime.handle().clone());
        let mut state = State::new(&ctx);
        let _ = state.update(Message::Filter("example".into()), &mut ctx);
        let _ = state.update(
            Message::OpenHistory(HistoryScope {
                app_identity_id: "app-1".into(),
                display_name: "Alpha".into(),
            }),
            &mut ctx,
        );
        assert_eq!(state.tabs.selected(), HISTORY_TAB);
        assert_eq!(state.history.selected_app(), Some("app-1"));
        assert_eq!(state.history.selected_name(), "Alpha");
        assert!(state.filter.is_empty());

        let _ = state.update(Message::HistoryFilter("curl".into()), &mut ctx);
        assert_eq!(state.history_entries.filter(), "curl");
        let _ = state.update(Message::HistoryResetScope, &mut ctx);
        assert_eq!(state.history.selected_app(), None);
        assert_eq!(state.history_entries.filter(), "");
        assert_eq!(state.tabs.selected(), HISTORY_TAB);
    }

    #[test]
    fn a_scoped_history_without_traffic_shows_the_notice_and_the_reset_button() {
        use crate::shell::ctx::ViewCtx;
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let mut ctx = AppCtx::detached(runtime.handle().clone());
        let mut state = State::new(&ctx);
        let _ = state.update(
            Message::OpenHistory(HistoryScope {
                app_identity_id: "app-1".into(),
                display_name: "Alpha".into(),
            }),
            &mut ctx,
        );
        let _ = state.update(
            Message::HistoryLoaded {
                generation: state.history.generation(),
                result: Ok(TrafficHistory {
                    app_identity_id: Some("app-1".into()),
                    tx_bps: Vec::new(),
                    rx_bps: Vec::new(),
                }),
            },
            &mut ctx,
        );
        assert!(state.history.scope_is_empty());
        assert_eq!(state.history.selected_name(), "Alpha");
        let view = ViewCtx::new(&ctx);
        let _ = state.view(&view);

        let _ = state.update(Message::HistoryResetScope, &mut ctx);
        assert!(!state.history.scope_is_empty());
    }

    #[test]
    fn an_old_service_reply_hides_the_controls_without_a_toast() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let mut ctx = AppCtx::detached(runtime.handle().clone());
        let mut state = State::new(&ctx);
        let unimplemented = Failure::Rejected {
            code: "Unimplemented".into(),
            message: String::new(),
        };
        let _ = state.update(Message::GeoipSettled(Err(unimplemented)), &mut ctx);
        let hint = state.geoip.hint(Some(&GeoIpStatus::Missing)).expect("hint");
        assert!(hint.controls.is_none());
    }

    #[test]
    fn an_unconfirmed_geoip_change_reads_the_state_again() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let mut ctx = AppCtx::detached(runtime.handle().clone());
        let mut state = State::new(&ctx);
        let mut reads = |failure| {
            let settled = Message::GeoipSettled(Err(failure));
            state.update(settled, &mut ctx).units()
        };
        assert_eq!(reads(Failure::Unconfirmed), 1);
        assert_eq!(reads(Failure::Denied), 0);
    }

    #[test]
    fn a_deep_link_waits_for_the_app_list_then_opens_the_history_on_that_app() {
        use uplink_proto::network::AppRef;
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let mut ctx = AppCtx::detached(runtime.handle().clone());
        let mut state = State::new(&ctx);
        let selection = DeepSelection::parse("scope=woodgrove");
        assert!(!state.apply_selection(&selection, &mut ctx).done);
        assert_eq!(state.history.selected_app(), None);

        let app = |id: &str, name: &str| AppRef {
            app_identity_id: id.into(),
            display_name: name.into(),
            exe_path: None,
            pid: None,
            services: Vec::new(),
            systemd_unit: None,
            system_process: false,
        };
        let _ = state.update(
            Message::HistoryApps {
                generation: state.history.apps_generation(),
                result: Ok(vec![
                    app("a1", "curl.exe"),
                    app("a2", "woodgrove-build.exe"),
                ]),
            },
            &mut ctx,
        );
        assert!(state.apply_selection(&selection, &mut ctx).done);
        assert_eq!(state.tabs.selected(), HISTORY_TAB);
        assert_eq!(state.history.selected_app(), Some("a2"));
        assert_eq!(state.history.selected_name(), "woodgrove-build.exe");
    }
}
