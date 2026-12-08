//! Resources screen: live Overview, Temperatures and Pressure tabs, plus the History and
//! Processes tabs hosted from their own modules.

pub mod history;
pub mod live;
pub mod processes;

use std::time::Instant;

use iced::futures::{stream, Stream, StreamExt};
use iced::widget::{column, row, space, text};
use iced::{Alignment, Element, Length, Subscription, Task};
use uplink_proto::client::ConnectionStatus;

use crate::features::Route;
use crate::kit::last_updated::{now_ms, ticks, LastUpdated};
use crate::kit::scroll::ScrollPage;
use crate::kit::tabs::{TabItem, Tabs, TabsState};
use crate::motion::frames;
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::shell::pillar::PillarEvent;
use crate::theme::Palette;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Overview,
    History,
    Processes,
    Temperatures,
    /// Linux only; offered when the service reports pressure stall data.
    Pressure,
}

impl Tab {
    const fn label(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::History => "History",
            Self::Processes => "Processes",
            Self::Temperatures => "Temperatures",
            Self::Pressure => "Waiting",
        }
    }

    fn offered(pressure_available: bool) -> Vec<Self> {
        let mut tabs = vec![
            Self::Overview,
            Self::History,
            Self::Processes,
            Self::Temperatures,
        ];
        if pressure_available {
            tabs.push(Self::Pressure);
        }
        tabs
    }
}

#[derive(Debug)]
pub struct State {
    live: live::State,
    history: history::State,
    processes: processes::State,
    tabs: TabsState,
    offered: Vec<Tab>,
    tab_items: Vec<TabItem>,
}

#[derive(Debug, Clone)]
pub enum Message {
    /// The live feed should run (`true`): connected, screen shown and window visible.
    Activity(bool),
    Frame(Instant),
    Tick(Instant),
    Tab(usize),
    Live(live::Message),
    History(history::Message),
    Processes(processes::Message),
}

impl State {
    pub fn new(ctx: &AppCtx) -> Self {
        let offered = Tab::offered(false);
        Self {
            live: live::State::new(ctx),
            history: history::State::new(ctx),
            processes: processes::State::new(ctx),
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
                Task::batch([pressure, self.sync_visibility(ctx)])
            }
            Message::Frame(_) | Message::Tick(_) => Task::none(),
            Message::Tab(index) => {
                let select = self.select(index, ctx);
                Task::batch([select, self.sync_visibility(ctx)])
            }
            Message::Live(message) => {
                let task = self.live.update(message, ctx).map(Message::Live);
                self.sync_tabs(ctx);
                Task::batch([task, self.sync_visibility(ctx)])
            }
            Message::History(message) => self.history.update(message, ctx).map(Message::History),
            Message::Processes(message) => {
                self.processes.update(message, ctx).map(Message::Processes)
            }
        }
    }

    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        let p = ctx.palette;
        let sampled = self
            .live
            .snapshot()
            .and_then(|s| u64::try_from(s.ts_unix_ms).ok());
        let updated = LastUpdated::new(self.live.received_ms(), now_ms())
            .sampled_at(sampled)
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

    pub fn subscription(&self, ctx: &AppCtx) -> Subscription<Message> {
        let active = Self::feed_wanted(ctx);
        let animating = self.tabs.is_animating(&ctx.clock)
            || self.live.is_animating(&ctx.clock)
            || self.history.is_animating(&ctx.clock)
            || self.processes.is_animating(&ctx.clock);
        Subscription::batch([
            Subscription::run_with(active, activity_changes).map(Message::Activity),
            ctx.pillars
                .subscription_for(live::OWNER)
                .map(|event: PillarEvent| Message::Live(live::Message::Pillar(event))),
            frames(animating).map(Message::Frame),
            if active {
                ticks().map(Message::Tick)
            } else {
                Subscription::none()
            },
            self.processes.subscription().map(Message::Processes),
        ])
    }

    /// The live feed only runs while somebody can see it and the agent can answer.
    fn feed_wanted(ctx: &AppCtx) -> bool {
        matches!(ctx.connection, ConnectionStatus::Connected { .. })
            && ctx.route == Route::Resources
            && ctx.main_visible
    }

    /// Tells the History and Processes tabs which of them is on screen.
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

    /// Adds or removes the Pressure tab as the agent's capabilities change; a selection that
    /// disappears falls back to Overview.
    fn sync_tabs(&mut self, ctx: &AppCtx) {
        let offered = Tab::offered(self.live.pressure_available());
        if offered == self.offered {
            return;
        }
        let selected = self.selected();
        self.offered = offered;
        self.tab_items = items(&self.offered);
        let index = self
            .offered
            .iter()
            .position(|tab| *tab == selected)
            .unwrap_or(0);
        self.tabs.select(index, &ctx.clock);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pressure_tab_is_offered_only_with_capability() {
        assert_eq!(Tab::offered(false).len(), 4);
        assert_eq!(Tab::offered(true).last(), Some(&Tab::Pressure));
    }

    #[test]
    fn tab_order_matches_the_screen() {
        let labels: Vec<_> = Tab::offered(true).into_iter().map(Tab::label).collect();
        assert_eq!(
            labels,
            [
                "Overview",
                "History",
                "Processes",
                "Temperatures",
                "Waiting"
            ]
        );
    }
}
