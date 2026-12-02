//! Rendering for the network screen.

use std::fmt;
use std::time::Duration;

use iced::widget::{button, column, pick_list, row, scrollable, space, text};
use iced::{Alignment, Element, Length};
use uplink_proto::network::{AppRef, FlowStat};

use super::history::Status;
use super::home::HomeLocationPrompt;
use super::lib::live_activity::stale_label;
use super::new_apps::format_time_of_day;
use super::{
    Message, State, HISTORY_TAB, HOSTS_TAB, LIVE_INTERVAL_MS, LIVE_TAB, MAP_TAB, NEW_APPS_TAB,
};
use crate::kit::badge::{Badge, Tone};
use crate::kit::empty_state::EmptyState;
use crate::kit::last_updated::{now_ms, LastUpdated};
use crate::kit::panel::Panel;
use crate::kit::range_picker::{RangePicker, TimeRangePreset};
use crate::kit::tabs::Tabs;
use crate::shell::ctx::ViewCtx;
use crate::theme::{ButtonKind, Palette};

/// Five live ticks: a much tighter stale threshold than the generic default, since this page's
/// own cadence is known.
const STALE_AFTER: Duration = Duration::from_millis(LIVE_INTERVAL_MS as u64 * 5);
const CHART_HEIGHT: f32 = 260.0;

pub fn screen<'a>(state: &'a State, ctx: &ViewCtx) -> Element<'a, Message> {
    let p = ctx.palette;
    let mut content = column![header(state, p)].spacing(12);
    if HomeLocationPrompt::is_visible(ctx.config) {
        content = content.push(state.home.view(p));
    }
    if state.feed.is_stale() {
        content = content.push(
            Badge::new(stale_label(state.feed.problem()))
                .tone(Tone::Warning)
                .view(p),
        );
    }
    let availability = state.availability();
    if availability.byte_counts_label.is_some() || availability.visibility_label.is_some() {
        let mut badges = row![].spacing(8);
        for label in [
            availability.byte_counts_label,
            availability.visibility_label,
        ]
        .into_iter()
        .flatten()
        {
            badges = badges.push(Badge::new(label).tone(Tone::Warning).view(p));
        }
        content = content.push(badges);
    }
    content = content
        .push(Tabs::new(&state.tab_items, &state.tabs, Message::Tab).view(p, ctx.clock))
        .push(body(state, ctx));
    scrollable(content.padding(16).width(Length::Fill))
        .style(p.scrollable())
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

fn header<'a>(state: &'a State, p: Palette) -> Element<'a, Message> {
    let mut updated = LastUpdated::new(state.feed.received_ms(), now_ms()).stale_after(STALE_AFTER);
    if let Some(view) = state.feed.view() {
        updated = updated.sampled_at(u64::try_from(view.ts_unix_ms).ok());
    }
    row![
        text("Network").size(22).color(p.text),
        space().width(Length::Fill),
        updated.view(p),
    ]
    .align_y(Alignment::Center)
    .into()
}

fn body<'a>(state: &'a State, ctx: &ViewCtx) -> Element<'a, Message> {
    let p = ctx.palette;
    match state.tabs.selected() {
        LIVE_TAB => live_tab(state, p),
        HOSTS_TAB => hosts_tab(state, p),
        HISTORY_TAB => history_tab(state, ctx),
        MAP_TAB => {
            let flows: &[FlowStat] = state.feed.view().map_or(&[], |v| v.flows.as_slice());
            state
                .map
                .view(ctx, flows, ctx.config.home_location)
                .map(Message::Map)
        }
        NEW_APPS_TAB => new_apps_tab(state, p),
        _ => space().into(),
    }
}

fn live_tab<'a>(state: &'a State, p: Palette) -> Element<'a, Message> {
    if state.feed.view().is_none() {
        let problem = state.feed.problem();
        let mut empty = EmptyState::new(if problem.is_some() {
            "Live traffic unavailable"
        } else {
            "Loading live traffic..."
        });
        if let Some(problem) = problem {
            empty = empty.description(problem);
        }
        return empty.view(p);
    }
    let mut tab = column![state.live.view(p)].spacing(12);
    if let Some(selected) = state.live.selected_row() {
        tab = tab.push(detail(
            format!("Endpoints - {}", selected.name),
            state.live_detail.view(p),
            Message::CloseLiveDetail,
            p,
        ));
    }
    tab.into()
}

fn hosts_tab<'a>(state: &'a State, p: Palette) -> Element<'a, Message> {
    let mut tab = column![state.hosts.view(p)].spacing(12);
    if let Some(selected) = state.hosts.selected_row() {
        tab = tab.push(detail(
            format!("Apps talking to {}", selected.host),
            state.host_detail.view(p),
            Message::CloseHostDetail,
            p,
        ));
    }
    tab.into()
}

fn detail<'a>(
    title: String,
    table: Element<'a, Message>,
    close: Message,
    p: Palette,
) -> Element<'a, Message> {
    let close = button(text("Close").size(12))
        .padding([3, 10])
        .style(p.button(ButtonKind::Ghost))
        .on_press(close);
    Panel::new(column![row![space().width(Length::Fill), close], table].spacing(8))
        .title(title)
        .width(Length::Fill)
        .view(p)
}

/// App entry of the history picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppChoice {
    pub id: String,
    pub name: String,
}

impl From<&AppRef> for AppChoice {
    fn from(app: &AppRef) -> Self {
        Self {
            id: app.app_identity_id.clone(),
            name: app.display_name.clone(),
        }
    }
}

impl fmt::Display for AppChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)
    }
}

fn history_tab<'a>(state: &'a State, ctx: &ViewCtx) -> Element<'a, Message> {
    let p = ctx.palette;
    let apps = state
        .feed
        .view()
        .map_or(&[][..], |view| view.apps.as_slice());
    let Some(app) = state.history.effective_app(apps) else {
        return Panel::new(EmptyState::new("No apps to chart yet").view(p))
            .title("Per-app traffic history")
            .width(Length::Fill)
            .view(p);
    };

    let choices: Vec<AppChoice> = apps.iter().map(|a| AppChoice::from(&a.app)).collect();
    let picker = row![
        text("App").size(13).color(p.text_secondary),
        pick_list(choices, Some(AppChoice::from(app)), Message::HistoryApp)
            .text_size(13)
            .padding([4, 10])
            .style(p.pick_list())
            .menu_style(p.menu()),
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    let chart_body: Element<'a, Message> = match state.history.status() {
        Status::Ready if !state.history.chart().data().xs.is_empty() => column![
            state
                .history
                .chart()
                .view(ctx.clock, &p)
                .height(CHART_HEIGHT)
                .on_select(Message::HistoryBrush),
            state.history.chart().legend(p, Message::HistoryLegend),
        ]
        .spacing(8)
        .into(),
        Status::Ready | Status::Idle => EmptyState::new("No data").view(p),
        Status::Loading => EmptyState::new("Loading...").view(p),
        Status::Unavailable(reason) => EmptyState::new(reason.clone()).view(p),
        Status::Failed(_) => EmptyState::new("History unavailable").view(p),
    };

    let range = RangePicker::new(
        TimeRangePreset::UP_TO_30_DAYS,
        state.history.preset(),
        p,
        Message::HistoryPreset,
    );
    let unit = state.history.unit_label(ctx.config.network_rate_unit);
    let chart = Panel::new(chart_body)
        .title(format!("Traffic history - {} ({unit})", app.display_name))
        .footer(range.view())
        .width(Length::Fill)
        .view(p);

    Panel::new(column![picker, chart].spacing(12))
        .title("Per-app traffic history")
        .width(Length::Fill)
        .view(p)
}

fn new_apps_tab<'a>(state: &'a State, p: Palette) -> Element<'a, Message> {
    let feed = &state.new_apps;
    let body: Element<'a, Message> = if let Some(reason) = feed.degraded() {
        EmptyState::new("Requires the agent")
            .description(format!("This feed needs the privileged agent ({reason})."))
            .view(p)
    } else if feed.is_empty() {
        let mut empty = EmptyState::new(feed.empty_title());
        if let Some(description) = feed.empty_description() {
            empty = empty.description(description);
        }
        empty.view(p)
    } else {
        let mut list = column![].spacing(8);
        for entry in feed.entries() {
            list = list.push(
                row![
                    Badge::new(format_time_of_day(entry.ts_unix_ms))
                        .tone(Tone::Info)
                        .view(p),
                    text(entry.app.as_str()).size(13).color(p.text),
                    text(if entry.transport.is_empty() {
                        format!("connected to {}", entry.remote)
                    } else {
                        format!("connected to {} ({})", entry.remote, entry.transport)
                    })
                    .size(13)
                    .color(p.text_secondary),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            );
        }
        list.into()
    };
    Panel::new(body)
        .title("New apps")
        .width(Length::Fill)
        .view(p)
}
