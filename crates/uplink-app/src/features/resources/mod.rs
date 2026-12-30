//! Resources screen: live Overview, Temperatures and Pressure tabs, plus the History and
//! Processes tabs hosted from their own modules.

pub mod history;
pub mod live;
pub mod memory;
pub mod processes;
pub mod storage;

use std::time::{Duration, Instant};

use iced::futures::{stream, Stream, StreamExt};
use iced::widget::{column, row, space, text};
use iced::{Alignment, Element, Length, Subscription, Task};
use uplink_proto::client::ConnectionStatus;
use uplink_proto::resources::MAX_SAMPLE_INTERVAL_MS;

use crate::features::Route;
use crate::kit::last_updated::{now_ms, ticks, LastUpdated};
use crate::kit::scroll::ScrollPage;
use crate::kit::tabs::{TabItem, Tabs, TabsState};
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::shell::selection::{Progress, Selection as DeepSelection};
use crate::theme::Palette;

/// Live values count as stale once a sample at the longest interval is overdue by half of it.
const LIVE_STALE_AFTER: Duration = Duration::from_millis(MAX_SAMPLE_INTERVAL_MS as u64 * 3 / 2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Overview,
    History,
    Processes,
    Temperatures,
    /// Where RAM goes: apps, services, system, kernel, cache and free.
    Memory,
    /// Volumes, scans and what uses the space; works without the agent.
    Storage,
    /// Pressure stall information on Linux, counter-based estimates on Windows.
    Pressure,
}

impl Tab {
    /// Every tab in display order; Pressure is always offered; the tab itself says when the agent has no data.
    pub const ALL: [Tab; 7] = [
        Tab::Overview,
        Tab::History,
        Tab::Processes,
        Tab::Temperatures,
        Tab::Memory,
        Tab::Storage,
        Tab::Pressure,
    ];

    /// Stable lowercase name used by deep links; unlike the label it never changes wording.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Overview => "overview",
            Self::History => "history",
            Self::Processes => "processes",
            Self::Temperatures => "temperatures",
            Self::Memory => "memory",
            Self::Storage => "storage",
            Self::Pressure => "pressure",
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::History => "History",
            Self::Processes => "Processes",
            Self::Temperatures => "Temperatures",
            Self::Memory => "Memory",
            Self::Storage => "Storage",
            Self::Pressure => "Waiting",
        }
    }

    fn offered() -> Vec<Self> {
        Self::ALL.to_vec()
    }
}

#[derive(Debug)]
pub struct State {
    live: live::State,
    history: history::State,
    processes: processes::State,
    memory: memory::State,
    storage: storage::State,
    tabs: TabsState,
    offered: Vec<Tab>,
    tab_items: Vec<TabItem>,
}

#[derive(Debug, Clone)]
pub enum Message {
    /// The live feed should run (`true`): connected, screen shown and window visible.
    Activity(bool),
    Tick(Instant),
    Tab(usize),
    Live(live::Message),
    History(history::Message),
    Processes(processes::Message),
    Memory(memory::Message),
    Storage(storage::Message),
    /// The Storage tab can be seen (screen shown, window visible), connected or not.
    StorageShown(bool),
}

impl State {
    /// An open dialog, an action on a process or file, or a sensor repair.
    pub fn blocks_restart(&self) -> bool {
        self.processes.blocks_restart()
            || self.storage.blocks_restart()
            || self.live.blocks_restart()
    }

    pub fn new(ctx: &AppCtx) -> Self {
        let offered = Tab::offered();
        Self {
            live: live::State::new(ctx),
            history: history::State::new(ctx),
            processes: processes::State::new(ctx),
            memory: memory::State::new(ctx),
            storage: storage::State::new(ctx),
            tabs: TabsState::new(0),
            tab_items: items(&offered),
            offered,
        }
    }

    pub fn update(&mut self, message: Message, ctx: &mut AppCtx) -> Task<Message> {
        match message {
            Message::Activity(active) => {
                self.live.set_active(active, ctx);
                let pressure = if active && self.selected() == Tab::Pressure {
                    self.live.load_pressure().map(Message::Live)
                } else {
                    Task::none()
                };
                let settings = if active {
                    self.live.load_settings().map(Message::Live)
                } else {
                    Task::none()
                };
                Task::batch([pressure, settings, self.sync_visibility(ctx)])
            }
            Message::Tick(_) => Task::none(),
            Message::Tab(index) => {
                let select = self.select(index, ctx);
                Task::batch([select, self.sync_visibility(ctx)])
            }
            Message::Live(message) => {
                let task = self.live.update(message, ctx).map(Message::Live);
                self.history
                    .set_pressure_estimate(self.live.pressure_is_estimate());
                Task::batch([task, self.sync_visibility(ctx)])
            }
            Message::History(message) => self.history.update(message, ctx).map(Message::History),
            Message::Processes(message) => {
                self.processes.update(message, ctx).map(Message::Processes)
            }
            Message::Memory(message) => self.memory.update(message, ctx).map(Message::Memory),
            Message::Storage(message) => self.storage.update(message, ctx).map(Message::Storage),
            Message::StorageShown(_) => self.sync_visibility(ctx),
        }
    }

    /// Applies a deep link's selection: `select=<process name>` highlights that row on the
    /// Processes tab.
    pub fn apply_selection(
        &mut self,
        selection: &DeepSelection,
        ctx: &mut AppCtx,
    ) -> Progress<Message> {
        if self.selected() != Tab::Processes {
            return Progress::done(Task::none());
        }
        self.processes
            .apply_selection(selection, ctx)
            .map(Message::Processes)
    }

    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        let p = ctx.palette;
        let sampled = self
            .live
            .snapshot()
            .and_then(|s| u64::try_from(s.ts_unix_ms).ok());
        let updated = LastUpdated::new(self.live.received_ms(), now_ms())
            .sampled_at(sampled)
            .stale_after(LIVE_STALE_AFTER)
            .view(p);
        let header = row![
            text("Resources").size(22).color(p.text),
            space().width(Length::Fill),
            updated,
        ]
        .align_y(Alignment::Center);

        let body: Element<'a, Message> = match self.selected() {
            Tab::Overview => live_tab(self.live.overview(p, ctx).map(Message::Live), p),
            Tab::Temperatures => live_tab(self.live.temperatures(p).map(Message::Live), p),
            Tab::Pressure => live_tab(self.live.pressure(p, ctx.clock).map(Message::Live), p),
            Tab::History => self.history.view(ctx).map(Message::History),
            Tab::Processes => self.processes.view(ctx).map(Message::Processes),
            Tab::Memory => self.memory.view(ctx).map(Message::Memory),
            Tab::Storage => self.storage.view(ctx).map(Message::Storage),
        };
        column![
            header,
            Tabs::new(&self.tab_items, &self.tabs, Message::Tab).view(p, ctx.clock),
            body,
        ]
        .spacing(12)
        .padding(16)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }

    /// The action dialog of the shown tab, which the shell draws over the whole window.
    pub fn dialog<'a>(&'a self, ctx: &ViewCtx) -> Option<Element<'a, Message>> {
        Some(match self.selected() {
            Tab::Processes => self.processes.dialog(ctx)?.map(Message::Processes),
            Tab::Temperatures => self.live.dialog(ctx.palette)?.map(Message::Live),
            Tab::Storage => self.storage.dialog(ctx)?.map(Message::Storage),
            _ => return None,
        })
    }

    /// Opens a dialog of the shown tab and returns the message that closes it.
    #[cfg(test)]
    pub fn open_test_dialog(&mut self) -> Message {
        match self.selected() {
            Tab::Temperatures => Message::Live(self.live.open_test_dialog()),
            _ => Message::Storage(self.storage.open_test_dialog()),
        }
    }

    pub fn subscription(&self, ctx: &AppCtx) -> Subscription<Message> {
        let active = Self::feed_wanted(ctx);
        Subscription::batch([
            Subscription::run_with(active, activity_changes).map(Message::Activity),
            if active {
                ticks().map(Message::Tick)
            } else {
                Subscription::none()
            },
            self.processes.subscription().map(Message::Processes),
            self.memory.subscription().map(Message::Memory),
            Subscription::run_with(Self::storage_wanted(ctx), storage_wanted_changes)
                .map(Message::StorageShown),
            self.storage.subscription().map(Message::Storage),
        ])
    }

    /// Whether the tab indicator or anything on the live, History or Processes tabs moves.
    pub fn wants_frames(&self, ctx: &AppCtx) -> bool {
        self.tabs.is_animating(&ctx.clock)
            || self.live.is_animating(&ctx.clock)
            || self.history.is_animating(&ctx.clock)
            || self.processes.is_animating(&ctx.clock)
            || self.memory.is_animating(&ctx.clock)
            || self.storage.is_animating(&ctx.clock)
    }

    /// The live feed only runs while somebody can see it and the agent can answer.
    fn feed_wanted(ctx: &AppCtx) -> bool {
        matches!(ctx.connection, ConnectionStatus::Connected { .. })
            && ctx.route == Route::Resources
            && ctx.main_visible
    }

    /// Storage scans on this machine, so it needs no agent: only the screen and window matter.
    fn storage_wanted(ctx: &AppCtx) -> bool {
        ctx.route == Route::Resources && ctx.main_visible
    }

    /// Tells the History, Processes, Memory and Storage tabs which of them is on screen.
    fn sync_visibility(&mut self, ctx: &AppCtx) -> Task<Message> {
        let shown = Self::feed_wanted(ctx);
        let selected = self.selected();
        Task::batch([
            self.history
                .set_visible(shown && selected == Tab::History)
                .map(Message::History),
            self.processes
                .set_visible(shown && selected == Tab::Processes)
                .map(Message::Processes),
            self.memory
                .set_visible(shown && selected == Tab::Memory)
                .map(Message::Memory),
            self.storage
                .set_visible(Self::storage_wanted(ctx) && selected == Tab::Storage)
                .map(Message::Storage),
        ])
    }

    fn selected(&self) -> Tab {
        self.offered
            .get(self.tabs.selected())
            .copied()
            .unwrap_or(Tab::Overview)
    }

    fn select(&mut self, index: usize, ctx: &AppCtx) -> Task<Message> {
        if index >= self.offered.len() {
            return Task::none();
        }
        self.tabs.select(index, &ctx.clock);
        if self.selected() == Tab::Pressure {
            self.live.load_pressure().map(Message::Live)
        } else {
            Task::none()
        }
    }
}

fn items(offered: &[Tab]) -> Vec<TabItem> {
    offered
        .iter()
        .map(|tab| TabItem::new(tab.label()))
        .collect()
}

fn live_tab(content: Element<'_, Message>, p: Palette) -> Element<'_, Message> {
    ScrollPage::new(content).view(p)
}

fn activity_changes(active: &bool) -> impl Stream<Item = bool> + use<> {
    stream::once(std::future::ready(*active)).chain(stream::pending())
}

/// Separate from [`activity_changes`] so the two subscriptions never share an identity.
fn storage_wanted_changes(wanted: &bool) -> impl Stream<Item = bool> + use<> {
    stream::once(std::future::ready(*wanted)).chain(stream::pending())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pressure_tab_is_always_offered() {
        assert_eq!(Tab::offered().len(), 7);
        assert_eq!(Tab::offered().last(), Some(&Tab::Pressure));
    }

    #[test]
    fn memory_tab_has_its_slug_and_label() {
        assert_eq!(Tab::Memory.slug(), "memory");
        assert_eq!(Tab::Memory.label(), "Memory");
    }

    #[test]
    fn tab_order_matches_the_screen() {
        let labels: Vec<_> = Tab::offered().into_iter().map(Tab::label).collect();
        assert_eq!(
            labels,
            [
                "Overview",
                "History",
                "Processes",
                "Temperatures",
                "Memory",
                "Storage",
                "Waiting"
            ]
        );
    }
}
