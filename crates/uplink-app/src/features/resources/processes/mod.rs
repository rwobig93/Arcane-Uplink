//! Processes tab: a virtualised, sortable table of the agent's process list, flat or as a tree.
//!
//! The list is fetched on demand (the live snapshot feed leaves processes out) and refreshed on
//! a timer that only runs while the tab is on screen.

mod actions;
mod columns;
mod listing;
mod sort;
mod tree;

use std::fmt;
use std::time::Duration;

use iced::event::{self, Event, Status as EventStatus};
use iced::keyboard;
use iced::widget::{column, container, row, space, text};
use iced::{Alignment, Element, Length, Subscription, Task};
use uplink_proto::resources::{
    Command, ProcessIoScope, ProcessSort, ProcessStats, ReadCommand, Response, MAX_PROCESS_LIMIT,
    PILLAR,
};

use self::actions::{ProcessMenu, ProcessMenuAction};
use self::columns::{flat_columns, tree_columns, tree_info, ColumnBasis, ProcessRow};
use self::listing::Listing;
use super::live::client::{Failure, ResourcesClient};
use crate::entity::{
    EntityActionFlow, EntityActions, EntityFacts, EntityTarget, EntityVerb, FlowMessage,
};
use crate::features::FeatureMessage;
use crate::kit::empty_state::EmptyState;
use crate::kit::form::{chip, small_button};
use crate::kit::search_field::SearchField;
use crate::kit::table::{table, Column, Outcome, TableKey, TableMessage, TableState, TreeInfo};
use crate::kit::toast::ToastOptions;
use crate::kit::tooltip::Tooltip;
use crate::motion::MotionClock;
use crate::shell::app::Message as ShellMessage;
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::shell::entity_menu::EntityMenuRequest;
use crate::shell::selection::{position_of_name, Progress, Selection as DeepSelection};
use crate::theme::ButtonKind;

/// Far slower than the 1 s live feed: a full process enumeration is the costliest sample.
const REFRESH: Duration = Duration::from_secs(5);

/// The sort chips; the I/O chip's label depends on the operating system and is set in `view`.
const SORTS: [(ProcessSort, &str); 4] = [
    (ProcessSort::Cpu, "CPU"),
    (ProcessSort::Memory, "Memory"),
    (ProcessSort::DiskIo, ""),
    (ProcessSort::Gpu, "GPU"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
enum Status {
    Loading,
    Ready,
    Unavailable(String),
    Failed(String),
}

#[derive(Debug, Clone)]
pub enum Message {
    Refresh,
    Loaded {
        generation: u64,
        result: Result<Loaded, Failure>,
    },
    Search(String),
    Sort(ProcessSort),
    ToggleTree,
    Table(TableMessage),
    Key(TableKey),
    /// A change chosen in the row menu, to confirm and run.
    Run {
        target: EntityTarget,
        verb: EntityVerb,
    },
    Flow(FlowMessage),
    FlowEscape,
    Facts(Box<EntityFacts>),
}

/// One answer of the agent: the process list and, when asked, what the I/O counters cover.
#[derive(Debug, Clone)]
pub struct Loaded {
    processes: Vec<ProcessStats>,
    io: Option<ProcessIoScope>,
}

pub struct State {
    client: ResourcesClient,
    visible: bool,
    listing: Listing,
    rows: Vec<ProcessRow>,
    status: Status,
    /// Why the latest refresh failed while older rows are still shown.
    stale_reason: Option<String>,
    table: TableState,
    basis: ColumnBasis,
    /// Whether the I/O scope is read again with the next listing.
    read_scope: bool,
    flat_columns: Vec<Column<ProcessRow, Message>>,
    tree_columns: Vec<Column<ProcessRow, Message>>,
    flow: EntityActionFlow,
    generation: u64,
    in_flight: bool,
}

impl fmt::Debug for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("State")
            .field("visible", &self.visible)
            .field("status", &self.status)
            .field("rows", &self.rows.len())
            .finish_non_exhaustive()
    }
}

impl State {
    /// An action on a process is open.
    pub fn blocks_restart(&self) -> bool {
        self.flow.is_open()
    }

    pub fn new(ctx: &AppCtx) -> Self {
        let basis = ColumnBasis::default();
        let mut table = TableState::default();
        table.set_row_context(true);
        Self {
            client: ResourcesClient::new(ctx.host.clone()),
            visible: false,
            listing: Listing::default(),
            rows: Vec::new(),
            status: Status::Loading,
            stale_reason: None,
            table,
            basis,
            read_scope: true,
            flat_columns: flat_columns(basis),
            tree_columns: tree_columns(basis),
            flow: EntityActionFlow::new(EntityActions::new(ctx.host.clone())),
            generation: 0,
            in_flight: false,
        }
    }

    pub fn update(&mut self, message: Message, ctx: &mut AppCtx) -> Task<Message> {
        let task = match message {
            Message::Refresh => {
                if self.visible && !self.in_flight {
                    self.request()
                } else {
                    Task::none()
                }
            }
            Message::Loaded { generation, result } => {
                self.on_loaded(generation, result);
                Task::none()
            }
            Message::Search(query) => {
                self.listing.search = query;
                self.rebuild();
                Task::none()
            }
            Message::Sort(sort) => {
                self.listing.sort = sort;
                self.table.set_sort(None);
                self.rebuild();
                self.request()
            }
            Message::ToggleTree => {
                self.listing.tree_view = !self.listing.tree_view;
                if self.listing.tree_view {
                    self.listing.expand_all();
                }
                self.table.set_sort(None);
                self.rebuild();
                Task::none()
            }
            Message::Table(message) => {
                let columns = if self.listing.tree_mode() {
                    &self.tree_columns
                } else {
                    &self.flat_columns
                };
                let context = match &message {
                    TableMessage::Context { row, trigger } => Some((*row, *trigger)),
                    _ => None,
                };
                let outcome = self.table.update(message, &self.rows, columns);
                self.on_outcome(outcome);
                if let Some((row, trigger)) = context {
                    self.open_menu(row, trigger, ctx);
                }
                Task::none()
            }
            Message::Key(key) => {
                let outcome = self.table.navigate(key);
                self.on_outcome(outcome);
                Task::none()
            }
            Message::Run { target, verb } => match self.flow.open(ctx, target, verb) {
                Ok(task) => task.map(Message::Flow),
                Err(busy) => {
                    ctx.toast(ToastOptions::info(busy.to_string()));
                    Task::none()
                }
            },
            Message::Flow(message) => {
                let (task, outcome) = self.flow.update(message, ctx);
                let refresh = match outcome {
                    Some(outcome) if outcome.result.is_ok() => self.refresh_now(),
                    _ => Task::none(),
                };
                Task::batch([task.map(Message::Flow), refresh])
            }
            Message::FlowEscape => match self.flow.escape() {
                Some(message) => self.update(Message::Flow(message), ctx),
                None => Task::none(),
            },
            Message::Facts(facts) => {
                self.flow.actions_mut().apply(*facts);
                Task::none()
            }
        };
        Task::batch([task, self.table.scroll_task()])
    }

    /// Selects the row of the process a deep link names (`select=<process name>`) once the
    /// listing has loaded. Only the selection changes; no menu or action opens.
    pub fn apply_selection(
        &mut self,
        selection: &DeepSelection,
        _ctx: &mut AppCtx,
    ) -> Progress<Message> {
        let Some(name) = selection.get("select") else {
            return Progress::done(Task::none());
        };
        if self.status == Status::Loading || self.rows.is_empty() {
            return Progress::waiting();
        }
        let Some(row) = position_of_name(self.rows.iter().map(|row| row.stats.name.as_str()), name)
        else {
            tracing::info!(select = name, "a deep link names no process in the listing");
            return Progress::done(Task::none());
        };
        self.table.select(Some(row));
        if let Some(position) = self.table.order().iter().position(|&index| index == row) {
            self.table.scroll_to_position(position);
        }
        Progress::done(self.table.scroll_task())
    }

    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        let p = ctx.palette;

        let search = SearchField::new(
            "Filter by name or location",
            &self.listing.search,
            Message::Search,
        )
        .width(280)
        .view(p);
        let sorts = row(SORTS.iter().map(|&(sort, label)| {
            let io = sort == ProcessSort::DiskIo;
            let label = if io {
                self.basis.io_sort_label()
            } else {
                label
            };
            let chip = chip(p, label, self.listing.sort == sort, Message::Sort(sort));
            match self.basis.io_help().filter(|_| io) {
                Some(help) => Tooltip::new(chip, help).view(p),
                None => chip,
            }
        }))
        .spacing(4);
        let tree_toggle = small_button(
            p,
            if self.listing.tree_view {
                "Show as tree"
            } else {
                "Show as list"
            },
            if self.listing.tree_view {
                ButtonKind::Primary
            } else {
                ButtonKind::Ghost
            },
            Some(Message::ToggleTree),
        );

        let mut note = String::new();
        if let Some(reason) = &self.stale_reason {
            note = format!("Could not refresh. {reason} Showing the last data.");
        } else if matches!(self.status, Status::Ready) {
            note = format!("{} processes", self.shown_count());
        }
        let controls = row![
            search,
            text("Sort by").size(12).color(p.text_secondary),
            sorts,
            tree_toggle,
            space().width(Length::Fill),
            text(note).size(12).color(p.text_muted),
        ]
        .spacing(12)
        .align_y(Alignment::Center);

        let body: Element<'a, Message> = match &self.status {
            Status::Loading => EmptyState::new("Loading processes...").view(p),
            Status::Unavailable(reason) | Status::Failed(reason) => {
                EmptyState::new("Process list unavailable")
                    .description(reason.as_str())
                    .view(p)
            }
            Status::Ready if self.rows.is_empty() => EmptyState::new("No processes match").view(p),
            Status::Ready => {
                let tree: Option<fn(&ProcessRow) -> TreeInfo> =
                    self.listing.tree_mode().then_some(tree_info);
                container(table(
                    &self.table,
                    &self.rows,
                    self.columns(),
                    p,
                    tree,
                    Message::Table,
                ))
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
            }
        };

        column![controls, body]
            .spacing(12)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    /// The open action dialog, which the shell draws over the whole window.
    pub fn dialog<'a>(&'a self, ctx: &ViewCtx) -> Option<Element<'a, Message>> {
        Some(self.flow.view(ctx)?.map(Message::Flow))
    }

    /// Tells the tab whether it is on screen; showing it requests a fresh listing.
    pub fn set_visible(&mut self, visible: bool) -> Task<Message> {
        if self.visible == visible {
            return Task::none();
        }
        self.visible = visible;
        if !visible && !self.listing.search.is_empty() {
            self.listing.search.clear();
            self.rebuild();
        }
        if visible {
            self.read_scope = true;
            Task::batch([
                self.request(),
                self.flow.actions().refresh().map(Message::Facts),
            ])
        } else {
            Task::none()
        }
    }

    pub fn subscription(&self) -> Subscription<Message> {
        if !self.visible {
            return Subscription::none();
        }
        let keys = if self.flow.is_open() {
            event::listen_with(flow_escape)
        } else {
            event::listen_with(key_message)
        };
        Subscription::batch([iced::time::every(REFRESH).map(|_| Message::Refresh), keys])
    }

    /// Only the action dialog animates (its spinner and progress bar).
    pub fn is_animating(&self, clock: &MotionClock) -> bool {
        self.flow.wants_frames(clock)
    }

    fn columns(&self) -> &[Column<ProcessRow, Message>] {
        if self.listing.tree_mode() {
            &self.tree_columns
        } else {
            &self.flat_columns
        }
    }

    fn shown_count(&self) -> usize {
        if self.listing.tree_mode() {
            self.listing.all.len()
        } else {
            self.rows.len()
        }
    }

    /// Asks the agent for the list; replies to an older request are dropped.
    fn request(&mut self) -> Task<Message> {
        self.generation += 1;
        self.in_flight = true;
        let generation = self.generation;
        let read_scope = std::mem::take(&mut self.read_scope);
        Task::perform(
            fetch(self.client.clone(), self.listing.sort, read_scope),
            move |result| Message::Loaded { generation, result },
        )
    }

    /// A new listing now, replacing a request that is still out.
    fn refresh_now(&mut self) -> Task<Message> {
        if self.visible {
            self.request()
        } else {
            Task::none()
        }
    }

    /// Shows the menu of the row the table just selected.
    fn open_menu(
        &self,
        row: usize,
        trigger: crate::kit::context_area::ContextTrigger,
        ctx: &mut AppCtx,
    ) {
        let Some(row) = self.rows.get(row) else {
            return;
        };
        let actions = self.flow.actions();
        let menu = ProcessMenu::build(
            &row.stats,
            ProcessMenu::kill_mode(actions.is_windows()),
            |target, verb| actions.plan(target, verb),
        )
        .map(|action| match action {
            ProcessMenuAction::Shell(action) => ShellMessage::EntityAction(action),
            ProcessMenuAction::Run { target, verb } => ShellMessage::Feature(Box::new(
                FeatureMessage::Resources(super::Message::Processes(Message::Run { target, verb })),
            )),
        });
        ctx.request_entity_menu(EntityMenuRequest::custom(menu, trigger));
    }

    fn on_loaded(&mut self, generation: u64, result: Result<Loaded, Failure>) {
        if generation != self.generation {
            return;
        }
        self.in_flight = false;
        match result {
            Ok(loaded) => {
                if let Some(io) = loaded.io {
                    self.basis.io = io;
                }
                self.listing.all = loaded.processes;
                self.status = Status::Ready;
                self.stale_reason = None;
                self.rebuild();
            }
            Err(failure) if self.status == Status::Ready => {
                self.stale_reason = Some(failure.message());
            }
            Err(failure) if failure.is_unavailable() => {
                self.status = Status::Unavailable(failure.message());
            }
            Err(failure) => self.status = Status::Failed(failure.message()),
        }
    }

    fn on_outcome(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Toggled(index) | Outcome::Activated(index) if self.listing.tree_mode() => {
                if let Some(row) = self.rows.get(index) {
                    self.listing.expanded.toggle(u64::from(row.stats.pid));
                    self.rebuild();
                }
            }
            _ => {}
        }
    }

    /// Recomputes the rows and keeps the selected process selected.
    fn rebuild(&mut self) {
        let selected = self
            .table
            .selected()
            .and_then(|i| self.rows.get(i))
            .map(|r| r.stats.pid);
        self.rows = self.listing.rows();
        let basis = ColumnBasis::for_rows(self.basis.io, &self.listing.all);
        if basis != self.basis {
            self.basis = basis;
            self.flat_columns = flat_columns(basis);
            self.tree_columns = tree_columns(basis);
            self.table.set_sort(None);
        }
        let columns = if self.listing.tree_mode() {
            &self.tree_columns
        } else {
            &self.flat_columns
        };
        self.table.apply(&self.rows, columns);
        self.table
            .select(selected.and_then(|pid| self.rows.iter().position(|r| r.stats.pid == pid)));
    }
}

fn key_message(event: Event, status: EventStatus, _window: iced::window::Id) -> Option<Message> {
    match event {
        Event::Keyboard(keyboard::Event::KeyPressed { key, .. })
            if status == EventStatus::Ignored =>
        {
            TableKey::from_key(&key).map(Message::Key)
        }
        _ => None,
    }
}

fn flow_escape(event: Event, status: EventStatus, _window: iced::window::Id) -> Option<Message> {
    crate::kit::modal::escape_pressed(&event, status).then_some(Message::FlowEscape)
}

/// The listing, plus what the I/O counters cover when `read_scope` asks; a failed capability
/// read leaves the previous scope in place.
async fn fetch(
    client: ResourcesClient,
    sort: ProcessSort,
    read_scope: bool,
) -> Result<Loaded, Failure> {
    let command = Command::Read(ReadCommand::Processes {
        sort,
        limit: MAX_PROCESS_LIMIT,
    });
    let processes = match client.call(command).await? {
        Response::Processes(processes) => processes,
        other => return Err(Failure::unexpected(PILLAR, &other)),
    };
    let io = if read_scope {
        match client.call(Command::Read(ReadCommand::Snapshot)).await {
            Ok(Response::Snapshot(snapshot)) => Some(snapshot.capabilities.process_io),
            _ => None,
        }
    } else {
        None
    };
    Ok(Loaded { processes, io })
}

#[cfg(test)]
mod tests {
    use super::sort::tests::process;
    use super::*;

    fn state() -> (tokio::runtime::Runtime, AppCtx, State) {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let ctx = AppCtx::detached(runtime.handle().clone());
        let state = State::new(&ctx);
        (runtime, ctx, state)
    }

    #[test]
    fn a_deep_link_selects_the_named_process_once_the_listing_loaded() {
        let (_rt, mut ctx, mut state) = state();
        let selection = DeepSelection::parse("select=Chrome");
        assert!(!state.apply_selection(&selection, &mut ctx).done);
        assert_eq!(state.table.selected(), None);

        let named = |pid, name: &str| ProcessStats {
            name: name.into(),
            ..process(pid)
        };
        let _ = state.update(
            Message::Loaded {
                generation: state.generation,
                result: Ok(Loaded {
                    processes: vec![named(1, "init"), named(2, "chrome.exe"), named(3, "Chrome")],
                    io: None,
                }),
            },
            &mut ctx,
        );
        assert!(state.apply_selection(&selection, &mut ctx).done);
        let row = state.table.selected().expect("a row is selected");
        assert_eq!(state.rows[row].stats.name, "Chrome");
    }

    #[test]
    fn a_deep_link_naming_no_process_finishes_with_nothing_selected() {
        let (_rt, mut ctx, mut state) = state();
        let _ = state.update(
            Message::Loaded {
                generation: state.generation,
                result: Ok(Loaded {
                    processes: vec![process(1)],
                    io: None,
                }),
            },
            &mut ctx,
        );
        let applied = state.apply_selection(&DeepSelection::parse("select=zzz"), &mut ctx);
        assert!(applied.done);
        assert_eq!(state.table.selected(), None);
    }
}
