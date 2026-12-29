//! Software screen: the package inventory, the install timeline and the reliability history.

pub(crate) mod client;
mod detail;
mod detail_cause;
mod inventory;
pub mod lib;
mod menu_state;
mod reliability;
mod timeline;
mod view;

use iced::futures::{stream, Stream, StreamExt};
use iced::keyboard;
use iced::{Element, Subscription, Task};
use uplink_host::shell_actions::{Outcome as RevealOutcome, ShellActionError, ShellActions};
use uplink_proto::client::ConnectionStatus;
use uplink_proto::installs::{
    Event, InstallEvent, InstallsCapabilities, PackageRecord, PackageSourceKind, ReliabilityEvent,
    ReliabilityKind, Topic,
};
use uplink_proto::query::TimeRange;

use self::client::{Failure, InstallsClient, StreamMessage};
use self::detail::Detail;
use self::inventory::InventoryState;
use self::lib::menus::{MenuFacts, PageAction};
use self::lib::scope::{ScopeRange, TimelineScope};
use self::menu_state::{MenuReady, MenuTarget};
use self::reliability::{unavailable_description, ReliabilityState};
use self::timeline::TimelineState;
use crate::features::Route;
use crate::format::ExportFormat;
use crate::kit::command_block::Copied;
use crate::kit::context_area::ContextTrigger;
use crate::kit::export::{save_export, ExportOutcome};
use crate::kit::modal;
use crate::kit::range_picker::TimeRangePreset;
use crate::kit::table::{Outcome, TableKey, TableMessage};
use crate::kit::tabs::{TabItem, TabsState};
use crate::kit::toast::ToastOptions;
use crate::kit::uninstall_dialog::{UninstallAction, UninstallDialog, UninstallMessage};
use crate::motion::Animate;
use crate::platform::uninstall::{SystemEnv, UninstallEntry, UninstallError};
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::shell::entity_menu::{EntityMenuRequest, LookupLabels};
use crate::shell::pillar::PillarEvent;
use crate::shell::selection::{Progress, Selection as DeepSelection};
use uplink_core::time::now_unix_ms;

pub(crate) const OWNER: &str = "installs";
const INVENTORY_TAB: usize = 0;
const TIMELINE_TAB: usize = 1;
const RELIABILITY_TAB: usize = 2;
/// Deep-link names of the tabs, in tab order.
pub const TAB_SLUGS: [&str; 3] = ["inventory", "timeline", "reliability"];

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
    /// Whether each file the open record points at (executable, dump, report, core file)
    /// exists, keyed by display path. Absent until checked.
    detail_paths: std::collections::HashMap<String, bool>,
    /// The uninstall dialog chosen from a package menu.
    uninstall: Option<UninstallDialog>,
    /// Exports whose save dialog or write has not ended.
    exports: u32,
    /// An install event arrived while the page was off-route; the data is re-read on show.
    data_stale: bool,
    /// An inventory read is in flight.
    reload_in_flight: bool,
    /// An install event arrived while a read was in flight; one more read follows it.
    reload_pending: bool,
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
    /// Opens the timeline narrowed to one package, on the range that holds `at_unix_ms`.
    ShowScope {
        key: String,
        at_unix_ms: Option<i64>,
    },
    ClearScope,
    ToggleSeries(usize),
    Export(ExportTarget, ExportFormat),
    Exported(ExportOutcome),
    OpenEvent(usize),
    OpenReliability(usize),
    CloseDetail,
    Escape,
    CopyDetails,
    CopyCommand,
    CopyCoredumpCommand,
    /// Shows one of the record's files in the file manager.
    RevealPath(String),
    PathRevealed(Result<RevealOutcome, ShellActionError>),
    PathChecked {
        path: String,
        available: bool,
    },
    OpenEventViewer,
    EventViewerOpened(Result<(), ShellActionError>),
    SearchWeb,
    SearchOpened(Result<(), ShellActionError>),
    /// A right click or the menu key on a timeline install row.
    EventMenu(usize, ContextTrigger),
    /// A right click on a timeline reliability row.
    ReliabilityMenu(usize, ContextTrigger),
    /// A right click on a label and value row of the detail dialog.
    FieldMenu {
        label: String,
        value: String,
        trigger: ContextTrigger,
    },
    /// The availability checks of a menu finished.
    MenuReady(Box<MenuReady>),
    /// An item of a menu was chosen that this screen handles.
    Menu {
        target: Box<MenuTarget>,
        action: PageAction,
    },
    Uninstall(UninstallMessage),
    UninstallLaunched(Result<(), UninstallError>),
}

impl State {
    /// An open dialog or a running export.
    pub fn blocks_restart(&self) -> bool {
        self.detail.is_some() || self.uninstall.is_some() || self.exports > 0
    }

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
            detail_paths: std::collections::HashMap::new(),
            uninstall: None,
            exports: 0,
            data_stale: false,
            reload_in_flight: false,
            reload_pending: false,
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
            Message::Pillar(event) => self.on_pillar(event, ctx),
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
                    self.reload_in_flight = false;
                    match result {
                        Ok(records) => {
                            self.inventory.set_records(records);
                            self.inventory_load = Load::Ready;
                        }
                        Err(failure) => self.inventory_load = Load::from_failure(&failure),
                    }
                }
                if self.reload_pending && !self.reload_in_flight {
                    self.reload_pending = false;
                    return self.reload_with_reliability();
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
                let context = match &message {
                    TableMessage::Context { row, trigger } => Some((*row, *trigger)),
                    _ => None,
                };
                let outcome = self.reliability.update_table(message);
                let menu = context
                    .and_then(|(row, trigger)| {
                        let event = self.reliability.event_at_row(row)?;
                        Some(Self::begin_menu(
                            MenuTarget::Reliability(event.clone()),
                            trigger,
                        ))
                    })
                    .unwrap_or_else(Task::none);
                let open = self.open_activated(outcome);
                Task::batch([open, menu, self.reliability.scroll_task()])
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
                let context = match &message {
                    TableMessage::Context { row, trigger } => Some((*row, *trigger)),
                    _ => None,
                };
                let outcome = self.inventory.update_table(message);
                let menu = context
                    .and_then(|(row, trigger)| {
                        let record = self.inventory.record_at_row(row)?;
                        Some(Self::begin_menu(
                            MenuTarget::Package(record.clone()),
                            trigger,
                        ))
                    })
                    .unwrap_or_else(Task::none);
                let open = self.open_package(outcome);
                Task::batch([open, menu, self.inventory.scroll_task()])
            }
            Message::TableKey(key) => match self.tabs.selected() {
                INVENTORY_TAB => {
                    let (outcome, scroll) = self.inventory.navigate(key);
                    let open = self.open_package(outcome);
                    Task::batch([open, scroll])
                }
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
            Message::ShowScope { key, at_unix_ms } => {
                self.tabs.select(TIMELINE_TAB, &ctx.clock);
                let now = now();
                let outside_history = at_unix_ms.is_some_and(|at| {
                    let range = ScopeRange::containing(at, now);
                    self.timeline.set_preset(range.preset, now);
                    range.outside_history
                });
                self.timeline
                    .set_scope(TimelineScope::new(key), outside_history);
                self.reload_scoped_timeline()
            }
            Message::ClearScope => {
                self.timeline.clear_scope();
                self.reload_scoped_timeline()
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
                self.exports += 1;
                Task::perform(
                    save_export(table, target.base_name().to_owned(), format),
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
            Message::Escape if self.uninstall.is_some() => {
                self.uninstall = None;
                Task::none()
            }
            Message::CloseDetail | Message::Escape => {
                self.detail = None;
                self.detail_paths.clear();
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
            Message::CopyCoredumpCommand => match &self.detail {
                Some(Detail::Reliability(event)) => {
                    match detail::reliability_sections(event).coredump_command {
                        Some(command) => self.copy(command, ctx),
                        None => Task::none(),
                    }
                }
                _ => Task::none(),
            },
            Message::PathChecked { path, available } => {
                self.detail_paths.insert(path, available);
                Task::none()
            }
            Message::RevealPath(path) => {
                Task::perform(ShellActions::reveal_async(path), Message::PathRevealed)
            }
            Message::PathRevealed(result) => {
                match result {
                    Ok(RevealOutcome::OpenedParentOnly) => {
                        ctx.toast(ToastOptions::info(
                            "The file manager could not select the file, so its folder was opened.",
                        ));
                    }
                    Ok(RevealOutcome::Done) => {}
                    Err(error) => {
                        tracing::warn!(%error, "could not show the file");
                        ctx.toast(
                            ToastOptions::error(crate::copy::shell_action_failed(&error))
                                .title("Could not open the folder"),
                        );
                    }
                }
                Task::none()
            }
            Message::OpenEventViewer => match self.detail.as_ref().and_then(Detail::event_viewer) {
                Some(action) => Task::perform(
                    ShellActions::open_event_async(action.target()),
                    Message::EventViewerOpened,
                ),
                None => Task::none(),
            },
            Message::EventViewerOpened(result) => {
                if let Err(error) = result {
                    tracing::warn!(%error, "could not open Event Viewer");
                    ctx.toast(
                        ToastOptions::error(crate::copy::shell_action_failed(&error))
                            .title("Could not open Event Viewer"),
                    );
                }
                Task::none()
            }
            Message::SearchWeb => {
                let Some(query) = self.detail.as_ref().and_then(Detail::search_query) else {
                    return Task::none();
                };
                match ctx.url_builder().web_search(&query) {
                    Ok(link) => Task::perform(
                        ShellActions::open_url_async(link.url),
                        Message::SearchOpened,
                    ),
                    Err(error) => {
                        ctx.toast(
                            ToastOptions::error(crate::copy::shell_action_failed(&error))
                                .title("Could not open the browser"),
                        );
                        Task::none()
                    }
                }
            }
            Message::SearchOpened(result) => {
                if let Err(error) = result {
                    tracing::warn!(%error, "could not open the browser");
                    ctx.toast(
                        ToastOptions::error(crate::copy::shell_action_failed(&error))
                            .title("Could not open the browser"),
                    );
                }
                Task::none()
            }
            Message::EventMenu(index, trigger) => match self.timeline.event_at(index) {
                Some(event) => Self::begin_menu(MenuTarget::Install(event.clone()), trigger),
                None => Task::none(),
            },
            Message::ReliabilityMenu(index, trigger) => match self.timeline.reliability_at(index) {
                Some(event) => Self::begin_menu(MenuTarget::Reliability(event.clone()), trigger),
                None => Task::none(),
            },
            Message::FieldMenu {
                label,
                value,
                trigger,
            } => Self::begin_menu(MenuTarget::Field { label, value }, trigger),
            Message::MenuReady(ready) => {
                self.show_menu(*ready, ctx);
                Task::none()
            }
            Message::Menu { target, action } => self.run_menu_action(*target, action, ctx),
            Message::Uninstall(message) => self.update_uninstall(message, ctx),
            Message::UninstallLaunched(result) => {
                match result {
                    Ok(()) => self.uninstall = None,
                    Err(error) => {
                        tracing::warn!(%error, "could not start the uninstaller");
                        ctx.toast(
                            ToastOptions::error(error.to_string())
                                .title("Could not start the uninstaller"),
                        );
                        if let Some(dialog) = self.uninstall.as_mut() {
                            dialog.failed(error.to_string());
                        }
                    }
                }
                Task::none()
            }
        }
    }

    /// Starts the availability checks of a menu; the shell shows it once they finish.
    fn begin_menu(target: MenuTarget, trigger: ContextTrigger) -> Task<Message> {
        let paths = target.paths(&SystemEnv);
        Task::perform(MenuReady::check(target, trigger, paths), |ready| {
            Message::MenuReady(Box::new(ready))
        })
    }

    fn show_menu(&self, ready: MenuReady, ctx: &mut AppCtx) {
        let env = SystemEnv;
        let facts = MenuFacts {
            env: &env,
            paths: ready.paths,
            app_package: ready
                .target
                .app_identity()
                .and_then(|id| self.inventory.package_for_app(id))
                .map(str::to_owned),
            search_provider: LookupLabels::from_builder(&ctx.url_builder()).search,
            privileged: true,
        };
        let menu = ready.target.menu(&facts);
        ctx.request_entity_menu(EntityMenuRequest::custom(menu, ready.trigger));
    }

    fn run_menu_action(
        &mut self,
        target: MenuTarget,
        action: PageAction,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        match action {
            PageAction::Details => match target.detail() {
                Some(detail) => self.open_detail(detail),
                None => Task::none(),
            },
            PageAction::ShowInTimeline { key, at_unix_ms } => {
                self.update(Message::ShowScope { key, at_unix_ms }, ctx)
            }
            PageAction::Uninstall => {
                if let MenuTarget::Package(record) = target {
                    self.uninstall = Some(UninstallDialog::new(
                        record.name.clone(),
                        UninstallEntry::for_record(&record),
                    ));
                }
                Task::none()
            }
        }
    }

    fn update_uninstall(&mut self, message: UninstallMessage, ctx: &mut AppCtx) -> Task<Message> {
        let Some(dialog) = self.uninstall.as_mut() else {
            return Task::none();
        };
        match dialog.update(message) {
            UninstallAction::None => Task::none(),
            UninstallAction::Close => {
                self.uninstall = None;
                Task::none()
            }
            UninstallAction::Copied(copied) => {
                ctx.toast(copied.toast());
                copied.write()
            }
            UninstallAction::Launch(entry) => Task::perform(
                async move {
                    tokio::task::spawn_blocking(move || entry.launch())
                        .await
                        .unwrap_or_else(|error| Err(UninstallError::Launch(error.to_string())))
                },
                Message::UninstallLaunched,
            ),
        }
    }

    /// Applies a deep link's selection to the tab that is showing. Inventory: `open=<package
    /// name>|first` opens the package dialog. Timeline: `open=<package name>|first` opens an
    /// install event, `package=<name>` narrows the timeline to that package. Reliability:
    /// `open=<application name>|first` opens a record.
    pub fn apply_selection(
        &mut self,
        selection: &DeepSelection,
        ctx: &mut AppCtx,
    ) -> Progress<Message> {
        match self.tabs.selected() {
            INVENTORY_TAB => self.select_package(selection),
            TIMELINE_TAB => self.select_in_timeline(selection, ctx),
            RELIABILITY_TAB => self.select_reliability(selection),
            _ => Progress::done(Task::none()),
        }
    }

    /// The wanted name of an `open` selector; `None` for `first`.
    fn open_name(selection: &DeepSelection) -> Option<Option<&str>> {
        let open = selection.get("open")?;
        Some((!selection.wants_first("open")).then_some(open))
    }

    fn select_package(&mut self, selection: &DeepSelection) -> Progress<Message> {
        let Some(name) = Self::open_name(selection) else {
            return Progress::done(Task::none());
        };
        if self.inventory_load == Load::Loading {
            return Progress::waiting();
        }
        let row = match name {
            Some(name) => self.inventory.row_named(name),
            None => Some(0),
        };
        let record = row
            .and_then(|row| self.inventory.record_at_row(row))
            .cloned();
        match record {
            Some(record) => Progress::done(self.open_detail(Detail::Package(record))),
            None => {
                tracing::info!(?name, "a deep link names no package in the inventory");
                Progress::done(Task::none())
            }
        }
    }

    fn select_in_timeline(
        &mut self,
        selection: &DeepSelection,
        ctx: &mut AppCtx,
    ) -> Progress<Message> {
        if selection.get("package").is_none() && selection.get("open").is_none() {
            return Progress::done(Task::none());
        }
        if self.timeline_load == Load::Loading {
            return Progress::waiting();
        }
        if let Some(name) = selection.get("package") {
            let Some(key) = self.timeline.key_for_package(name) else {
                tracing::info!(
                    package = name,
                    "a deep link names no package in the timeline"
                );
                return Progress::done(Task::none());
            };
            let scope = Message::ShowScope {
                key,
                at_unix_ms: None,
            };
            return Progress::done(self.update(scope, ctx));
        }
        let name = Self::open_name(selection).flatten();
        match self.timeline.listed_event(name) {
            Some(index) => Progress::done(self.update(Message::OpenEvent(index), ctx)),
            None => {
                tracing::info!(?name, "a deep link names no event in the timeline");
                Progress::done(Task::none())
            }
        }
    }

    fn select_reliability(&mut self, selection: &DeepSelection) -> Progress<Message> {
        let Some(name) = Self::open_name(selection) else {
            return Progress::done(Task::none());
        };
        if self.reliability_load == Load::Loading {
            return Progress::waiting();
        }
        let row = match name {
            Some(name) => self.reliability.row_for_app(name),
            None => Some(0),
        };
        let event = row
            .and_then(|row| self.reliability.event_at_row(row))
            .cloned();
        match event {
            Some(event) => Progress::done(self.open_detail(Detail::Reliability(event))),
            None => {
                tracing::info!(?name, "a deep link names no reliability record");
                Progress::done(Task::none())
            }
        }
    }

    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        view::screen(self, ctx)
    }

    /// The open dialogs, which the shell draws over the whole window.
    pub fn dialog<'a>(&'a self, ctx: &ViewCtx) -> Option<Element<'a, Message>> {
        view::dialog(self, ctx)
    }

    pub fn subscription(&self, ctx: &AppCtx) -> Subscription<Message> {
        let connected = matches!(ctx.connection, ConnectionStatus::Connected { .. });
        let keys = if self.availability == Availability::Ready
            && matches!(self.tabs.selected(), INVENTORY_TAB | RELIABILITY_TAB)
            && self.detail.is_none()
            && self.uninstall.is_none()
        {
            iced::event::listen_with(key_pressed)
        } else {
            Subscription::none()
        };
        let escape = if self.detail.is_some() || self.uninstall.is_some() {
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

    /// Whether the tab indicator or the timeline chart moves, or events that arrived off-route
    /// wait for a re-read. Nothing moves off-route.
    pub fn wants_frames(&self, ctx: &AppCtx) -> bool {
        ctx.route == Route::Installs
            && (self.data_stale
                || self.tabs.is_animating(&ctx.clock)
                || ctx
                    .clock
                    .any_active([self.timeline.chart() as &dyn Animate]))
    }

    /// Re-reads the data once when the page is shown after install events arrived off-route.
    pub fn on_frame(&mut self, ctx: &AppCtx) -> Task<Message> {
        if ctx.route == Route::Installs && self.data_stale {
            self.data_stale = false;
            return self.request_reload();
        }
        Task::none()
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

    fn on_pillar(&mut self, event: PillarEvent, ctx: &AppCtx) -> Task<Message> {
        if event.is_resync() {
            return self.on_install_event(ctx);
        }
        if self.subscription != Some(event.subscription) {
            return Task::none();
        }
        match StreamMessage::parse(&event.data) {
            StreamMessage::Event(event) => match event {
                Event::Install(_) => self.on_install_event(ctx),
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

    fn on_install_event(&mut self, ctx: &AppCtx) -> Task<Message> {
        if ctx.route != Route::Installs {
            self.data_stale = true;
            return Task::none();
        }
        self.request_reload()
    }

    /// Starts a read, or queues one behind the read in flight so a burst costs two at most.
    fn request_reload(&mut self) -> Task<Message> {
        if self.reload_in_flight {
            self.reload_pending = true;
            return Task::none();
        }
        self.reload_with_reliability()
    }

    fn reload_with_reliability(&mut self) -> Task<Message> {
        let data = self.reload_data();
        Task::batch([data, self.reload_reliability_if_selected()])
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

    fn open_package(&mut self, outcome: Outcome) -> Task<Message> {
        if let Outcome::Activated(row) = outcome {
            if let Some(record) = self.inventory.record_at_row(row) {
                return self.open_detail(Detail::Package(record.clone()));
            }
        }
        Task::none()
    }

    /// Opens the dialog and checks which of the files the record points at still exist.
    fn open_detail(&mut self, detail: Detail) -> Task<Message> {
        self.detail_paths.clear();
        let checks = detail.file_paths().into_iter().map(|path| {
            Task::perform(
                ShellActions::is_available_async(path.clone()),
                move |available| Message::PathChecked {
                    path: path.clone(),
                    available,
                },
            )
        });
        self.detail = Some(detail);
        Task::batch(checks)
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
        self.data_stale = false;
        self.reload_in_flight = true;
        self.inventory_generation += 1;
        let generation = self.inventory_generation;
        let inventory = Task::perform(self.client.clone().inventory(), move |result| {
            Message::InventoryLoaded { generation, result }
        });
        self.timeline.refresh_range(now());
        Task::batch([inventory, self.load_timeline()])
    }

    /// Reads the timeline again after the scope changed; before the screen is ready the first
    /// load picks the scope up.
    fn reload_scoped_timeline(&mut self) -> Task<Message> {
        self.timeline_load = Load::Loading;
        if self.availability == Availability::Ready {
            self.timeline.refresh_range(now());
            self.load_timeline()
        } else {
            Task::none()
        }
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
    status: iced::event::Status,
    _window: iced::window::Id,
) -> Option<Message> {
    modal::escape_pressed(&event, status).then_some(Message::Escape)
}

/// Emits the connection state once when the subscription starts and again whenever it flips.
fn connection_changes(connected: &bool) -> impl Stream<Item = Message> + use<> {
    stream::once(std::future::ready(Message::Connection(*connected))).chain(stream::pending())
}

#[cfg(test)]
impl State {
    /// Opens a dialog and returns the message that closes it.
    pub fn open_test_dialog(&mut self) -> Message {
        self.availability = Availability::Ready;
        self.detail = Some(Detail::Package(lib::fixtures::package("App")));
        Message::CloseDetail
    }
}

#[cfg(test)]
mod tests {
    use iced::advanced::subscription::into_recipes;
    use tokio::runtime::Runtime;
    use uplink_proto::installs::InstallEventKind;

    use super::lib::fixtures::{event, package, reliability};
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
    fn an_install_event_off_route_waits_for_the_page_to_be_shown() {
        let (_rt, mut ctx, mut state) = state_with_records();
        ctx.route = Route::Overview;
        let generation = state.inventory_generation;
        let _ = state.on_install_event(&ctx);
        assert_eq!(state.inventory_generation, generation, "no read off-route");
        assert!(!state.wants_frames(&ctx));
        let _ = state.on_frame(&ctx);
        assert_eq!(state.inventory_generation, generation);

        ctx.route = Route::Installs;
        assert!(state.wants_frames(&ctx));
        let _ = state.on_frame(&ctx);
        assert_eq!(state.inventory_generation, generation + 1);
        assert!(!state.data_stale);
    }

    #[test]
    fn install_events_while_a_read_is_in_flight_coalesce_into_one_more_read() {
        let (_rt, mut ctx, mut state) = state_with_records();
        ctx.route = Route::Installs;
        let generation = state.inventory_generation;
        let _ = state.on_install_event(&ctx);
        let _ = state.on_install_event(&ctx);
        let _ = state.on_install_event(&ctx);
        assert_eq!(state.inventory_generation, generation + 1);
        assert!(state.reload_pending);

        let _ = state.update(
            Message::InventoryLoaded {
                generation: generation + 1,
                result: Ok(Vec::new()),
            },
            &mut ctx,
        );
        assert_eq!(state.inventory_generation, generation + 2);
        assert!(!state.reload_pending);
    }

    #[test]
    fn a_lagged_subscription_reloads_once_on_the_page_and_waits_off_it() {
        let (_rt, mut ctx, mut state) = state_with_records();
        ctx.route = Route::Overview;
        let generation = state.inventory_generation;
        let _ = state.on_pillar(PillarEvent::resync(), &ctx);
        assert_eq!(state.inventory_generation, generation);
        assert!(state.data_stale);

        ctx.route = Route::Installs;
        let _ = state.on_pillar(PillarEvent::resync(), &ctx);
        let _ = state.on_pillar(PillarEvent::resync(), &ctx);
        assert_eq!(state.inventory_generation, generation + 1);
        assert!(state.reload_pending);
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

    fn with_packages(state: &mut State) {
        state
            .inventory
            .set_records(vec![package("Alpha"), package("Beta")]);
    }

    #[test]
    fn activating_an_inventory_row_opens_the_package_detail() {
        let (_rt, mut ctx, mut state) = state_with_records();
        with_packages(&mut state);
        let _ = state.update(Message::Table(TableMessage::Activate(1)), &mut ctx);
        match &state.detail {
            Some(Detail::Package(record)) => assert_eq!(record.name, "Beta"),
            other => panic!("expected the package dialog, got {other:?}"),
        }
        let _ = state.update(Message::Escape, &mut ctx);
        assert!(state.detail.is_none());
    }

    #[test]
    fn an_out_of_range_inventory_row_is_ignored() {
        let (_rt, mut ctx, mut state) = state_with_records();
        with_packages(&mut state);
        let _ = state.update(Message::Table(TableMessage::Activate(9)), &mut ctx);
        assert!(state.detail.is_none());
    }

    #[test]
    fn enter_on_the_selected_inventory_row_opens_the_same_dialog() {
        let (_rt, mut ctx, mut state) = state_with_records();
        with_packages(&mut state);
        assert_eq!(state.tabs.selected(), INVENTORY_TAB);
        let _ = state.update(Message::TableKey(TableKey::Down), &mut ctx);
        let _ = state.update(Message::TableKey(TableKey::Enter), &mut ctx);
        assert!(matches!(state.detail, Some(Detail::Package(_))));
    }

    #[test]
    fn a_reload_with_fewer_records_leaves_the_open_package_dialog_unchanged() {
        let (_rt, mut ctx, mut state) = state_with_records();
        with_packages(&mut state);
        let _ = state.update(Message::Table(TableMessage::Activate(0)), &mut ctx);
        let before = state.detail.clone();
        state.inventory.set_records(Vec::new());
        assert_eq!(state.detail, before);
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
    fn showing_a_scope_selects_the_timeline_and_reloads_it() {
        let (_rt, mut ctx, mut state) = state_with_records();
        ready(&mut state, false);
        let before = state.timeline_generation;
        let at = now() - 3 * 86_400_000;
        let _ = state.update(
            Message::ShowScope {
                key: "Widget".into(),
                at_unix_ms: Some(at),
            },
            &mut ctx,
        );
        assert_eq!(state.tabs.selected(), TIMELINE_TAB);
        assert_eq!(state.timeline_generation, before + 1);
        assert_eq!(state.timeline.preset(), TimeRangePreset::SevenDays);
        assert!(state.timeline.scope().is_some());
        assert!(!state.timeline.outside_history());
        assert_eq!(state.timeline_load, Load::Loading);
    }

    #[test]
    fn a_moment_older_than_the_history_flags_the_scope() {
        let (_rt, mut ctx, mut state) = state_with_records();
        let _ = state.update(
            Message::ShowScope {
                key: "Widget".into(),
                at_unix_ms: Some(now() - 45 * 86_400_000),
            },
            &mut ctx,
        );
        assert_eq!(state.timeline.preset(), TimeRangePreset::ThirtyDays);
        assert!(state.timeline.outside_history());
    }

    #[test]
    fn clearing_the_scope_keeps_the_range_and_reloads() {
        let (_rt, mut ctx, mut state) = state_with_records();
        ready(&mut state, false);
        let _ = state.update(
            Message::ShowScope {
                key: "Widget".into(),
                at_unix_ms: Some(now() - 3 * 86_400_000),
            },
            &mut ctx,
        );
        let generation = state.timeline_generation;
        let _ = state.update(Message::ClearScope, &mut ctx);
        assert!(state.timeline.scope().is_none());
        assert_eq!(state.timeline.preset(), TimeRangePreset::SevenDays);
        assert_eq!(state.timeline_generation, generation + 1);
    }

    #[test]
    fn a_scoped_load_keeps_only_the_package_and_its_records() {
        let (_rt, mut ctx, mut state) = state_with_records();
        let ts = now();
        let _ = state.update(
            Message::ShowScope {
                key: "Widget".into(),
                at_unix_ms: None,
            },
            &mut ctx,
        );
        let mut other = event(InstallEventKind::Installed, ts);
        other.package.key = uplink_proto::installs::PackageKey("Other".into());
        let _ = state.update(
            Message::EventsLoaded {
                generation: state.timeline_generation,
                result: Ok(vec![event(InstallEventKind::Installed, ts), other]),
            },
            &mut ctx,
        );
        assert_eq!(state.timeline.event_count(), 1);
        assert_eq!(state.timeline.scope().map(|s| s.label()), Some("Widget"));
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

    fn shown_menu(
        ctx: &mut AppCtx,
    ) -> crate::kit::context_menu::ContextMenu<crate::shell::app::Message> {
        ctx.take_entity_menu_request()
            .and_then(|request| request.prebuilt)
            .expect("the page asked the shell for a menu")
    }

    fn menu_ready(target: MenuTarget) -> Message {
        Message::MenuReady(Box::new(MenuReady {
            target,
            trigger: ContextTrigger::Pointer(iced::Point::ORIGIN),
            paths: std::collections::HashMap::new(),
        }))
    }

    fn index_of(
        menu: &crate::kit::context_menu::ContextMenu<crate::shell::app::Message>,
        label: &str,
    ) -> usize {
        use crate::kit::context_menu::MenuEntry;
        menu.entries()
            .iter()
            .position(|e| matches!(e, MenuEntry::Item(item) if item.label == label))
            .unwrap_or_else(|| panic!("no item {label}"))
    }

    #[test]
    fn a_ready_menu_is_handed_to_the_shell() {
        let (_rt, mut ctx, mut state) = state_with_records();
        let _ = state.update(menu_ready(MenuTarget::Package(package("Alpha"))), &mut ctx);
        assert!(!shown_menu(&mut ctx).is_empty());
        assert!(ctx.take_entity_menu_request().is_none());
    }

    #[test]
    fn a_menu_on_an_out_of_range_row_does_nothing() {
        let (_rt, mut ctx, mut state) = state_with_records();
        with_packages(&mut state);
        let none = state.update(
            Message::EventMenu(9, ContextTrigger::Pointer(iced::Point::ORIGIN)),
            &mut ctx,
        );
        assert_eq!(none.units(), 0);
        let none = state.update(
            Message::ReliabilityMenu(9, ContextTrigger::Pointer(iced::Point::ORIGIN)),
            &mut ctx,
        );
        assert_eq!(none.units(), 0);
        let none = state.update(
            Message::Table(TableMessage::Context {
                row: 9,
                trigger: ContextTrigger::Pointer(iced::Point::ORIGIN),
            }),
            &mut ctx,
        );
        // Only the scroll task of the table remains.
        let _ = none;
        assert!(ctx.take_entity_menu_request().is_none());
    }

    #[test]
    fn choosing_show_details_dispatches_the_page_message_once() {
        use crate::features::FeatureMessage;
        use crate::shell::app::Message as ShellMessage;
        let (_rt, mut ctx, mut state) = state_with_records();
        let _ = state.update(menu_ready(MenuTarget::Package(package("Alpha"))), &mut ctx);
        let menu = shown_menu(&mut ctx);
        let chosen = menu
            .action(index_of(&menu, "Show details"))
            .cloned()
            .expect("enabled");
        let ShellMessage::Feature(feature) = chosen else {
            panic!("a page action must come back to the page");
        };
        let FeatureMessage::Installs(message) = *feature else {
            panic!("wrong page");
        };
        let _ = state.update(message, &mut ctx);
        assert!(matches!(&state.detail, Some(Detail::Package(r)) if r.name == "Alpha"));
    }

    #[test]
    fn shell_items_run_in_the_shell_not_on_the_page() {
        use crate::shell::app::Message as ShellMessage;
        let (_rt, mut ctx, mut state) = state_with_records();
        let _ = state.update(menu_ready(MenuTarget::Package(package("Alpha"))), &mut ctx);
        let menu = shown_menu(&mut ctx);
        let chosen = menu
            .action(index_of(&menu, "Copy name"))
            .cloned()
            .expect("enabled");
        assert!(matches!(chosen, ShellMessage::EntityAction(_)));
    }

    #[test]
    fn uninstall_opens_a_dialog_that_escape_closes_before_the_detail() {
        let (_rt, mut ctx, mut state) = state_with_records();
        let _ = state.update(Message::OpenEvent(0), &mut ctx);
        let _ = state.update(
            Message::Menu {
                target: Box::new(MenuTarget::Package(package("vim"))),
                action: PageAction::Uninstall,
            },
            &mut ctx,
        );
        assert!(state.uninstall.is_some());
        let _ = state.update(Message::Escape, &mut ctx);
        assert!(state.uninstall.is_none());
        assert!(state.detail.is_some());
    }

    #[test]
    fn a_failed_uninstaller_keeps_the_dialog_and_toasts() {
        let (_rt, mut ctx, mut state) = state_with_records();
        let _ = state.update(
            Message::Menu {
                target: Box::new(MenuTarget::Package(package("vim"))),
                action: PageAction::Uninstall,
            },
            &mut ctx,
        );
        let _ = state.update(
            Message::UninstallLaunched(Err(UninstallError::Launch("denied".into()))),
            &mut ctx,
        );
        assert!(state.uninstall.is_some());
        assert_eq!(ctx.toasts.options().count(), 1);
        let _ = state.update(Message::UninstallLaunched(Ok(())), &mut ctx);
        assert!(state.uninstall.is_none());
    }

    #[test]
    fn showing_a_package_in_the_timeline_goes_through_the_scope() {
        let (_rt, mut ctx, mut state) = state_with_records();
        ready(&mut state, false);
        let _ = state.update(
            Message::Menu {
                target: Box::new(MenuTarget::Package(package("Widget"))),
                action: PageAction::ShowInTimeline {
                    key: "Widget".into(),
                    at_unix_ms: None,
                },
            },
            &mut ctx,
        );
        assert_eq!(state.tabs.selected(), TIMELINE_TAB);
        assert!(state.timeline.scope().is_some());
    }

    #[test]
    fn a_deep_link_waits_for_the_inventory_then_opens_the_named_package() {
        let (_rt, mut ctx, mut state) = state_with_records();
        let selection = DeepSelection::parse("open=beta");
        assert!(!state.apply_selection(&selection, &mut ctx).done);
        assert!(state.detail.is_none());

        let _ = state.update(
            Message::InventoryLoaded {
                generation: state.inventory_generation,
                result: Ok(vec![package("Alpha"), package("Beta")]),
            },
            &mut ctx,
        );
        assert!(state.apply_selection(&selection, &mut ctx).done);
        match &state.detail {
            Some(Detail::Package(record)) => assert_eq!(record.name, "Beta"),
            other => panic!("expected the package dialog, got {other:?}"),
        }
    }

    #[test]
    fn a_deep_link_to_a_missing_package_finishes_without_a_dialog() {
        let (_rt, mut ctx, mut state) = state_with_records();
        let _ = state.update(
            Message::InventoryLoaded {
                generation: state.inventory_generation,
                result: Ok(vec![package("Alpha")]),
            },
            &mut ctx,
        );
        assert!(
            state
                .apply_selection(&DeepSelection::parse("open=zzz"), &mut ctx)
                .done
        );
        assert!(state.detail.is_none());
    }

    #[test]
    fn a_deep_link_opens_the_first_reliability_record_once_the_tab_loaded() {
        let (_rt, mut ctx, mut state) = state_with_records();
        ready(&mut state, true);
        let _ = state.update(Message::Tab(RELIABILITY_TAB), &mut ctx);
        let selection = DeepSelection::parse("open=first");
        assert!(!state.apply_selection(&selection, &mut ctx).done);

        let _ = state.update(
            Message::ReliabilityTabLoaded {
                generation: state.reliability_generation,
                result: Ok(vec![reliability(now())]),
            },
            &mut ctx,
        );
        assert!(state.apply_selection(&selection, &mut ctx).done);
        assert!(matches!(state.detail, Some(Detail::Reliability(_))));
    }

    #[test]
    fn a_deep_link_opens_a_timeline_event_or_scopes_the_timeline_to_a_package() {
        let (_rt, mut ctx, mut state) = state_with_records();
        let _ = state.update(Message::Tab(TIMELINE_TAB), &mut ctx);
        assert!(
            state
                .apply_selection(&DeepSelection::parse("open=first"), &mut ctx)
                .done
        );
        assert!(matches!(state.detail, Some(Detail::Install(_))));
        let _ = state.update(Message::CloseDetail, &mut ctx);

        assert!(
            state
                .apply_selection(&DeepSelection::parse("package=widget"), &mut ctx)
                .done
        );
        assert!(state.timeline.scope().is_some());
        assert!(state.detail.is_none());
    }
}
