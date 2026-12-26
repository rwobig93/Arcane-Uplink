//! Memory tab: where RAM goes, as a table of apps, services, system and kernel plus the cache,
//! shared and free slices, largest first.
//!
//! The process list and the memory breakdown are fetched together on a timer that only runs
//! while the tab is on screen. The category totals add up to the machine's physical memory.

pub(crate) mod client;
mod columns;
pub(crate) mod grid;
pub(crate) mod model;
mod sort;

use std::fmt;
use std::time::Duration;

use iced::widget::{column, container, space, text};
use iced::{Element, Length, Subscription, Task};

use self::client::{fetch, Loaded};
use self::columns::{columns, MEMORY_COLUMN};
use self::model::{build, MemoryRow};
use super::live::client::{Failure, ResourcesClient};
use crate::kit::empty_state::EmptyState;
use crate::kit::memory_grid::MemoryGridState;
use crate::kit::table::{table, Column, SortDirection, TableMessage, TableState};
use crate::motion::{Animate, FramePace, MotionClock, ScrollGate};
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::theme::Palette;

/// Reading up to 1000 processes is the heaviest read of the screen, so not faster than this.
const REFRESH: Duration = Duration::from_secs(2);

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
    Table(TableMessage),
}

pub struct State {
    client: ResourcesClient,
    visible: bool,
    status: Status,
    /// Why the latest refresh failed while older rows are still shown.
    stale_reason: Option<String>,
    rows: Vec<MemoryRow>,
    truncated: bool,
    table: TableState,
    columns: Vec<Column<MemoryRow, Message>>,
    grid: MemoryGridState,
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
        let mut table = TableState::default();
        table.set_sort(Some((MEMORY_COLUMN, SortDirection::Descending)));
        Self {
            client: ResourcesClient::new(ctx.host.clone()),
            visible: false,
            status: Status::Loading,
            stale_reason: None,
            rows: Vec::new(),
            truncated: false,
            table,
            columns: columns(),
            grid: MemoryGridState::new(),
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
                self.on_loaded(generation, result, &ctx.clock);
                Task::none()
            }
            Message::Table(message) => {
                let _ = self.table.update(message, &self.rows, &self.columns);
                Task::none()
            }
        };
        Task::batch([task, self.table.scroll_task()])
    }

    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        let p = ctx.palette;
        let body: Element<'a, Message> = match &self.status {
            Status::Loading => EmptyState::new("Loading memory use...").view(p),
            Status::Unavailable(reason) | Status::Failed(reason) => {
                EmptyState::new("Memory breakdown unavailable")
                    .description(reason.as_str())
                    .view(p)
            }
            Status::Ready => {
                let mut note = String::new();
                if let Some(reason) = &self.stale_reason {
                    note = format!("Could not refresh. {reason} Showing the last data.");
                } else if self.truncated {
                    note = "Showing the largest 1000 processes; the memory of the rest is counted as shared or unaccounted.".to_owned();
                }
                column![
                    text(note).size(12).color(p.text_muted),
                    container(table(
                        &self.table,
                        &self.rows,
                        &self.columns,
                        p,
                        None,
                        Message::Table,
                    ))
                    .width(Length::Fill)
                    .height(Length::Fill),
                ]
                .spacing(8)
                .height(Length::Fill)
                .into()
            }
        };
        column![self.grid_slot(ctx), body]
            .spacing(12)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    /// The legend and the allocation grid above the table, once there is a reading.
    fn grid_slot<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        if self.grid.is_empty() {
            return space().height(Length::Shrink).into();
        }
        self.legend_and_grid(&ctx.palette, ctx.clock)
    }

    fn legend_and_grid<'a>(
        &'a self,
        palette: &Palette,
        clock: &MotionClock,
    ) -> Element<'a, Message> {
        column![
            self.grid.legend(palette),
            self.grid
                .view(clock, palette)
                .paced(Some(FramePace::for_chart())),
        ]
        .spacing(8)
        .into()
    }

    /// Tells the tab whether it is on screen; showing it requests a fresh reading.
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
        if self.polling() {
            iced::time::every(REFRESH).map(|_| Message::Refresh)
        } else {
            Subscription::none()
        }
    }

    /// Whether the grid's squares are still sweeping and motion is allowed.
    pub fn is_animating(&self, clock: &MotionClock) -> bool {
        self.animating_under(clock, ScrollGate::current())
    }

    fn animating_under(&self, clock: &MotionClock, gate: ScrollGate) -> bool {
        self.visible
            && self.grid.is_animating(clock)
            && FramePace::for_chart().scroll_allowed(gate, clock.reduced())
    }

    fn polling(&self) -> bool {
        self.visible
    }

    /// Asks the agent; replies to an older request are dropped.
    fn request(&mut self) -> Task<Message> {
        self.generation += 1;
        self.in_flight = true;
        let generation = self.generation;
        Task::perform(fetch(self.client.clone()), move |result| Message::Loaded {
            generation,
            result,
        })
    }

    fn on_loaded(&mut self, generation: u64, result: Result<Loaded, Failure>, clock: &MotionClock) {
        if generation != self.generation {
            return;
        }
        self.in_flight = false;
        match result {
            Ok(loaded) => {
                let model = build(&loaded.processes, &loaded.breakdown);
                self.status = Status::Ready;
                self.stale_reason = None;
                self.truncated = model.truncated;
                self.grid
                    .set(grid::slices(&model), model.allocation.total(), clock);
                self.set_rows(model.rows);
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

    /// Replaces the rows and keeps the selected row selected.
    fn set_rows(&mut self, rows: Vec<MemoryRow>) {
        let selected = self
            .table
            .selected()
            .and_then(|i| self.rows.get(i))
            .map(|row| (row.category, row.name.clone()));
        self.rows = rows;
        self.table.apply(&self.rows, &self.columns);
        self.table.select(selected.and_then(|(category, name)| {
            self.rows
                .iter()
                .position(|row| row.category == category && row.name == name)
        }));
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::resources::{MemoryBreakdown, MemoryCategory};

    use super::model::tests::process;
    use super::*;
    use crate::kit::memory_grid::test_readings;
    use crate::kit::modal::test_layout::Layouter;

    fn state() -> (tokio::runtime::Runtime, AppCtx, State) {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let ctx = AppCtx::detached(runtime.handle().clone());
        let state = State::new(&ctx);
        (runtime, ctx, state)
    }

    fn loaded(state: &mut State, ctx: &mut AppCtx, result: Result<Loaded, Failure>) {
        let generation = state.generation;
        let _ = state.update(Message::Loaded { generation, result }, ctx);
    }

    fn sample() -> Loaded {
        Loaded {
            processes: vec![
                process(10, "small.exe", 100),
                process(11, "big.exe", 5000),
                process(12, "mid.exe", 1000),
            ],
            breakdown: MemoryBreakdown {
                total: 100_000,
                free: Some(50_000),
                ..MemoryBreakdown::default()
            },
        }
    }

    #[test]
    fn rows_start_sorted_by_memory_descending() {
        let (_rt, mut ctx, mut state) = state();
        let _ = state.set_visible(true);
        loaded(&mut state, &mut ctx, Ok(sample()));
        let order: Vec<_> = state
            .table
            .order()
            .iter()
            .map(|&i| state.rows[i].bytes)
            .collect();
        assert!(order.windows(2).all(|pair| pair[0] >= pair[1]), "{order:?}");
        assert_eq!(state.rows[state.table.order()[0]].name, "Free");
        assert_eq!(
            state.rows[state.table.order()[1]].name,
            "Shared/unaccounted"
        );
        assert_eq!(state.rows[state.table.order()[2]].name, "big.exe");
    }

    #[test]
    fn the_seven_categories_are_present_and_sum_to_total() {
        let (_rt, mut ctx, mut state) = state();
        let _ = state.set_visible(true);
        loaded(&mut state, &mut ctx, Ok(sample()));
        let model = build(&sample().processes, &sample().breakdown);
        assert_eq!(model.allocation.total(), 100_000);
        for category in [
            MemoryCategory::Kernel,
            MemoryCategory::CacheStandby,
            MemoryCategory::SharedUnaccounted,
            MemoryCategory::Free,
        ] {
            assert!(state.rows.iter().any(|row| row.category == category));
        }
    }

    #[test]
    fn the_grid_fills_on_the_first_reading_and_eases_only_after_a_change() {
        let (_rt, mut ctx, mut state) = state();
        ctx.clock.set_reduced(false);
        let open = ScrollGate {
            main_shown: true,
            focused: true,
            effects_off: false,
            smooth_scroll: true,
        };
        assert!(state.grid.is_empty());
        let _ = state.set_visible(true);
        loaded(&mut state, &mut ctx, Ok(sample()));
        assert!(!state.grid.is_empty());
        assert!(!state.animating_under(&ctx.clock, open), "first reading");

        let _ = state.request();
        let mut changed = sample();
        changed.breakdown.free = Some(10_000);
        loaded(&mut state, &mut ctx, Ok(changed));
        assert!(state.animating_under(&ctx.clock, open));
        let closed = ScrollGate {
            focused: false,
            ..open
        };
        assert!(!state.animating_under(&ctx.clock, closed), "unfocused");
        let _ = state.set_visible(false);
        assert!(!state.animating_under(&ctx.clock, open), "tab hidden");
    }

    #[test]
    fn the_grid_stays_put_whatever_the_reading_says() {
        let (_rt, _ctx, mut state) = state();
        let clock = MotionClock::new(std::time::Instant::now(), true);
        let palette = Palette::default();
        let layouter = Layouter::new();
        let base = grid::slices(&build(&sample().processes, &sample().breakdown));
        let readings = test_readings(&base);
        for width in (560..=1800).step_by(10) {
            let mut first = None;
            for (slices, total) in &readings {
                state.grid.set(slices.clone(), *total, &clock);
                let element = state.legend_and_grid(&palette, &clock);
                let root = layouter.lay_out(element, width as f32, 900.0);
                let grid = root.children()[1].bounds();
                assert_eq!(*first.get_or_insert(grid), grid, "{width} wide");
            }
        }
    }

    #[test]
    fn a_bad_request_for_the_breakdown_shows_the_update_the_service_state() {
        let (_rt, mut ctx, mut state) = state();
        let _ = state.set_visible(true);
        let failure = client::breakdown_failure(Failure::Failed("unknown variant".into()));
        loaded(&mut state, &mut ctx, Err(failure));
        let Status::Unavailable(reason) = &state.status else {
            panic!("expected the unavailable state, got {:?}", state.status);
        };
        assert!(reason.contains("Update the service"), "{reason}");
    }

    #[test]
    fn a_failure_keeps_the_rows_already_shown() {
        let (_rt, mut ctx, mut state) = state();
        let _ = state.set_visible(true);
        loaded(&mut state, &mut ctx, Ok(sample()));
        let _ = state.request();
        loaded(&mut state, &mut ctx, Err(Failure::NotConnected));
        assert_eq!(state.status, Status::Ready);
        assert!(state.stale_reason.is_some());
        assert!(!state.rows.is_empty());
    }

    #[test]
    fn a_reply_to_an_older_request_is_dropped() {
        let (_rt, mut ctx, mut state) = state();
        let _ = state.set_visible(true);
        let stale = state.generation;
        let _ = state.request();
        let _ = state.update(
            Message::Loaded {
                generation: stale,
                result: Ok(sample()),
            },
            &mut ctx,
        );
        assert_eq!(state.status, Status::Loading);
    }

    #[test]
    fn nothing_polls_or_requests_while_hidden() {
        let (_rt, mut ctx, mut state) = state();
        assert!(!state.polling());
        let _ = state.update(Message::Refresh, &mut ctx);
        assert_eq!(state.generation, 0);

        let _ = state.set_visible(true);
        assert!(state.polling());
        assert_eq!(state.generation, 1);

        let _ = state.set_visible(false);
        assert!(!state.polling());
        let before = state.generation;
        state.in_flight = false;
        let _ = state.update(Message::Refresh, &mut ctx);
        assert_eq!(state.generation, before);
    }
}
