//! Processes tab: a virtualised, sortable table of the agent's process list, flat or as a tree.
//!
//! The list is fetched on demand (the live snapshot feed leaves processes out) and refreshed on
//! a timer that only runs while the tab is on screen.

mod columns;
mod listing;
mod sort;
mod tree;

use std::fmt;
use std::time::Duration;

use iced::event::{self, Event, Status as EventStatus};
use iced::keyboard;
use iced::widget::{button, column, container, row, space, text, text_input};
use iced::{Alignment, Element, Length, Subscription, Task};
use uplink_proto::resources::{
    Command, ProcessSort, ProcessStats, ReadCommand, Response, MAX_PROCESS_LIMIT, PILLAR,
};

use self::columns::{flat_columns, tree_columns, tree_info, ProcessRow};
use self::listing::Listing;
use super::live::client::{Failure, ResourcesClient};
use crate::kit::empty_state::EmptyState;
use crate::kit::table::{table, Column, Outcome, TableKey, TableMessage, TableState, TreeInfo};
use crate::motion::MotionClock;
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::theme::ButtonKind;

/// Far slower than the 1 s live feed: a full process enumeration is the costliest sample.
const REFRESH: Duration = Duration::from_secs(5);

const SORTS: [(ProcessSort, &str); 4] = [
    (ProcessSort::Cpu, "CPU"),
    (ProcessSort::Memory, "Memory"),
    (ProcessSort::DiskIo, "Disk IO"),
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
        result: Result<Vec<ProcessStats>, Failure>,
    },
    Search(String),
    Sort(ProcessSort),
    ToggleTree,
    Table(TableMessage),
    Key(TableKey),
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
    flat_columns: Vec<Column<ProcessRow, Message>>,
    tree_columns: Vec<Column<ProcessRow, Message>>,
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
    pub fn new(ctx: &AppCtx) -> Self {
        Self {
            client: ResourcesClient::new(ctx.host.clone()),
            visible: false,
            listing: Listing::default(),
            rows: Vec::new(),
            status: Status::Loading,
            stale_reason: None,
            table: TableState::default(),
            flat_columns: flat_columns(),
            tree_columns: tree_columns(),
            generation: 0,
            in_flight: false,
        }
    }

    pub fn update(&mut self, message: Message, _ctx: &mut AppCtx) -> Task<Message> {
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
                let outcome = self.table.update(message, &self.rows, columns);
                self.on_outcome(outcome);
                Task::none()
            }
            Message::Key(key) => {
                let outcome = self.table.navigate(key);
                self.on_outcome(outcome);
                Task::none()
            }
        };
        Task::batch([task, self.table.scroll_task()])
    }

    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        let p = ctx.palette;

        let search = text_input("Filter by name or path", &self.listing.search)
            .on_input(Message::Search)
            .size(13)
            .padding([6, 10])
            .width(280)
            .style(p.text_input());
        let sorts = row(SORTS.iter().map(|&(sort, label)| {
            let kind = if self.listing.sort == sort {
                ButtonKind::Primary
            } else {
                ButtonKind::Ghost
            };
            Element::from(
                button(text(label).size(12))
                    .padding([3, 10])
                    .style(p.button(kind))
                    .on_press(Message::Sort(sort)),
            )
        }))
        .spacing(4);
        let tree_toggle = button(
            text(if self.listing.tree_view {
                "Tree view"
            } else {
                "Flat view"
            })
            .size(12),
        )
        .padding([3, 10])
        .style(p.button(if self.listing.tree_view {
            ButtonKind::Primary
        } else {
            ButtonKind::Ghost
        }))
        .on_press(Message::ToggleTree);

        let mut note = String::new();
        if let Some(reason) = &self.stale_reason {
            note = format!("Refresh failed: {reason}");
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

    /// Tells the tab whether it is on screen; showing it requests a fresh listing.
    pub fn set_visible(&mut self, visible: bool) -> Task<Message> {
        if self.visible == visible {
            return Task::none();
        }
        self.visible = visible;
        if visible {
            self.request()
        } else {
            Task::none()
        }
    }

    pub fn subscription(&self) -> Subscription<Message> {
        if !self.visible {
            return Subscription::none();
        }
        Subscription::batch([
            iced::time::every(REFRESH).map(|_| Message::Refresh),
            event::listen_with(key_message),
        ])
    }

    /// The table has no animations.
    pub fn is_animating(&self, _clock: &MotionClock) -> bool {
        false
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
        Task::perform(
            fetch(self.client.clone(), self.listing.sort),
            move |result| Message::Loaded { generation, result },
        )
    }

    fn on_loaded(&mut self, generation: u64, result: Result<Vec<ProcessStats>, Failure>) {
        if generation != self.generation {
            return;
        }
        self.in_flight = false;
        match result {
            Ok(processes) => {
                self.listing.all = processes;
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

async fn fetch(client: ResourcesClient, sort: ProcessSort) -> Result<Vec<ProcessStats>, Failure> {
    let command = Command::Read(ReadCommand::Processes {
        sort,
        limit: MAX_PROCESS_LIMIT,
    });
    match client.call(command).await? {
        Response::Processes(processes) => Ok(processes),
        other => Err(Failure::unexpected(PILLAR, &other)),
    }
}
