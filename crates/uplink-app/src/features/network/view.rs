//! Rendering for the network screen.

use std::fmt;
use std::time::Duration;

use iced::widget::{column, container, row, scrollable, space, text, toggler};
use iced::{Alignment, Element, Length, Rectangle};
use uplink_proto::network::{AppRef, FlowStat};

use super::geoip::{database_missing, Hint};
use super::history::Status;
use super::home::HomeLocationPrompt;
use super::lib::live_activity::stale_label;
use super::new_apps::{format_time_of_day, NewApp, LIST_LIMIT as NEW_APPS_LIST_LIMIT};
use super::{
    Message, State, HISTORY_TAB, HOSTS_TAB, LIVE_INTERVAL_MS, LIVE_TAB, MAP_TAB, NEW_APPS_TAB,
};
use crate::format::time::LocalOffset;
use crate::kit::badge::{Badge, Tone};
use crate::kit::combobox::Combobox;
use crate::kit::context_area::ContextTrigger;
use crate::kit::context_row::ContextRow;
use crate::kit::empty_state::EmptyState;
use crate::kit::focus_button::focus_button;
use crate::kit::form::small_button;
use crate::kit::last_updated::{now_ms, LastUpdated};
use crate::kit::panel::{Panel, Section};
use crate::kit::range_picker::{RangePicker, TimeRangePreset};
use crate::kit::search_field::{matches, SearchField};
use crate::kit::tabs::Tabs;
use crate::kit::timeline::group_by_day;
use crate::kit::tooltip::Tooltip;
use crate::shell::ctx::ViewCtx;
use crate::theme::{ButtonKind, Palette};

/// Five live ticks: a much tighter stale threshold than the generic default, since this page's
/// own cadence is known.
const STALE_AFTER: Duration = Duration::from_millis(LIVE_INTERVAL_MS as u64 * 5);
const CHART_HEIGHT: f32 = 260.0;
const NEW_APPS_CHART_HEIGHT: f32 = 200.0;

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
    content =
        content.push(Tabs::new(&state.tab_items, &state.tabs, Message::Tab).view(p, ctx.clock));
    // Below the tab strip so a notice appearing or going never moves the tabs.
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
    content = content.push(body(state, ctx));
    scrollable(content.padding(16).width(Length::Fill))
        .style(p.scrollable())
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

fn header<'a>(state: &'a State, p: Palette) -> Element<'a, Message> {
    let mut updated = LastUpdated::new(state.feed.fresh_ms(), now_ms()).stale_after(STALE_AFTER);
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
        MAP_TAB => map_tab(state, ctx),
        NEW_APPS_TAB => new_apps_tab(state, ctx),
        _ => space().into(),
    }
}

/// The map, with the GeoIP guidance above a historical map none of whose endpoints has a position.
fn map_tab<'a>(state: &'a State, ctx: &ViewCtx) -> Element<'a, Message> {
    let live: &[FlowStat] = state.feed.view().map_or(&[], |v| v.flows.as_slice());
    let map = state
        .map
        .view(ctx, live, ctx.config.home_location)
        .map(Message::Map);
    let flows = state.map.flows(live);
    let unplaced = !flows.is_empty()
        && flows.iter().all(|flow| {
            flow.remote
                .geo
                .as_ref()
                .is_none_or(|geo| geo.coordinates().is_none())
        });
    let hint = (state.map.is_historical() && unplaced && database_missing(state.geoip_status()))
        .then(|| state.geoip.hint(state.geoip_status()))
        .flatten();
    match hint {
        Some(hint) => column![geoip_hint(hint, ctx.palette), map]
            .spacing(12)
            .into(),
        None => map,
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
    let table: Element<'a, Message> = if state.live_filtered_out {
        EmptyState::new("No matches")
            .description("No app matches the filter.")
            .view(p)
    } else {
        state.live.view(p)
    };
    let mut tab = column![
        SearchField::new("Filter by app or service", &state.filter, Message::Filter).view(p),
        table,
    ]
    .spacing(12);
    if let Some(selected) = state.live.selected_row() {
        tab = tab.push(detail(
            format!("Connections - {}", selected.name),
            state.live_detail.view(p),
            Message::CloseLiveDetail,
            p,
        ));
    }
    tab.into()
}

fn hosts_tab<'a>(state: &'a State, p: Palette) -> Element<'a, Message> {
    let mut tab = column![].spacing(12);
    if let Some(hint) = state.geoip.hint(state.geoip_status()) {
        tab = tab.push(geoip_hint(hint, p));
    }
    tab = tab.push(SearchField::new("Filter by host", &state.filter, Message::Filter).view(p));
    tab = tab.push(state.hosts.view(p));
    if let Some(selected) = state.hosts.selected_row() {
        tab = tab.push(detail(
            format!("Apps connected to {}", selected.host),
            state.host_detail.view(p),
            Message::CloseHostDetail,
            p,
        ));
    }
    tab.into()
}

fn geoip_hint<'a>(hint: Hint, p: Palette) -> Element<'a, Message> {
    let text_block = column![
        text(hint.headline).size(14).color(p.text),
        text(hint.detail).size(12).color(p.text_secondary),
    ]
    .spacing(2)
    .width(Length::Fill);
    let mut line = row![text_block].spacing(16).align_y(Alignment::Center);
    if let Some(controls) = hint.controls {
        let toggle = controls.toggle;
        line = line.push(
            toggler(controls.automatic)
                .label("Automatic download")
                .size(18)
                .text_size(13)
                .on_toggle(toggle)
                .style(p.toggler()),
        );
        line = line.push(
            focus_button(p, text(controls.refresh_label).size(12))
                .padding([4, 12])
                .style(p.button(ButtonKind::Primary))
                .on_press_maybe(controls.refresh),
        );
    }
    Panel::new(line).width(Length::Fill).view(p)
}

fn detail<'a>(
    title: String,
    table: Element<'a, Message>,
    close: Message,
    p: Palette,
) -> Element<'a, Message> {
    let close = focus_button(p, text("Close").size(12))
        .padding([3, 10])
        .style(p.button(ButtonKind::Ghost))
        .on_press(close);
    Section::new(title, table)
        .header(close)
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
    let picker = row![
        text("App").size(13).color(p.text_secondary),
        container(
            Combobox::new(state.history.picker(), "All apps - or type to search")
                .view(p)
                .map(Message::HistoryApp)
        )
        .width(260),
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    let picker = if state.history.selected_app().is_some() {
        picker.push(
            Tooltip::new(
                small_button(
                    p,
                    "Reset",
                    ButtonKind::Ghost,
                    Some(Message::HistoryResetScope),
                ),
                "Show traffic of all apps",
            )
            .view(p),
        )
    } else {
        picker
    };
    let mut picker = column![picker].spacing(4);
    if state.history.scope_is_empty() {
        picker = picker.push(
            text(format!(
                "No traffic recorded for {} in this range",
                state.history.selected_name()
            ))
            .size(12)
            .color(p.text_secondary),
        );
    }
    if let Some(reason) = state.history.apps_error() {
        picker = picker.push(
            text(format!(
                "App list unavailable: {reason} - the chart still works for all apps"
            ))
            .size(12)
            .color(p.text_secondary),
        );
    }

    let chart_body: Element<'a, Message> = match state.history.status() {
        Status::Ready if !state.history.chart().data().xs.is_empty() => column![
            state
                .history
                .chart()
                .view(ctx.clock, &p)
                .height(CHART_HEIGHT)
                .on_select(Message::HistoryBrush)
                .on_hover(Message::HistoryHover),
            state.history.chart().legend(p, Message::HistoryLegend),
        ]
        .spacing(8)
        .into(),
        Status::Ready | Status::Idle => EmptyState::new("No traffic recorded in this range")
            .description("Choose a longer range or another app.")
            .view(p),
        Status::Loading => EmptyState::new("Loading...").view(p),
        Status::Unavailable(reason) => EmptyState::new(reason.clone()).view(p),
        Status::Failed(reason) => EmptyState::new("History unavailable")
            .description(reason.clone())
            .view(p),
    };

    let range = RangePicker::new(
        TimeRangePreset::UP_TO_30_DAYS,
        state.history.preset(),
        p,
        Message::HistoryPreset,
    );
    let unit = state.history.unit_label(ctx.config.network_rate_unit);
    let chart = Panel::new(chart_body)
        .title(format!(
            "Traffic history - {} ({unit})",
            state.history.selected_name()
        ))
        .footer(range.view())
        .width(Length::Fill)
        .view(p);

    let mut content = column![picker, chart].spacing(12);
    if matches!(state.history.status(), Status::Ready)
        && !state.history.chart().data().xs.is_empty()
    {
        content = content.push(state.history_entries.view(p));
    }
    Panel::new(content)
        .title("Traffic history by app")
        .width(Length::Fill)
        .view(p)
}

fn new_apps_tab<'a>(state: &'a State, ctx: &ViewCtx) -> Element<'a, Message> {
    let p = ctx.palette;
    let feed = &state.new_apps;
    if let Some(reason) = feed.degraded() {
        let body = EmptyState::new("Needs the Arcane Uplink service")
            .description(format!(
                "Install and start the service to see new apps. ({reason})"
            ))
            .view(p);
        return Panel::new(body)
            .title("New apps")
            .width(Length::Fill)
            .view(p);
    }

    let range = RangePicker::new(
        TimeRangePreset::UP_TO_30_DAYS,
        Some(feed.preset()),
        p,
        Message::NewAppsPreset,
    )
    .view();
    let mut sections = column![range].spacing(12);
    if feed.load_error().is_some() {
        sections = sections.push(
            row![
                Badge::new("Could not load new apps")
                    .tone(Tone::Warning)
                    .view(p),
                small_button(
                    p,
                    "Retry",
                    ButtonKind::Ghost,
                    Some(Message::NewAppsPreset(feed.preset())),
                ),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        );
    }

    if feed.is_empty() {
        let mut empty = EmptyState::new(feed.empty_title());
        if let Some(description) = feed.empty_description() {
            empty = empty.description(description);
        }
        sections = sections.push(empty.view(p));
    } else {
        sections = sections.push(
            SearchField::new("Filter by app or server", &state.filter, Message::Filter).view(p),
        );
        sections = sections.push(new_apps_chart(state, ctx));
        sections = sections.push(new_apps_list(state, p));
    }
    Panel::new(sections)
        .title("New apps")
        .width(Length::Fill)
        .view(p)
}

fn new_apps_chart<'a>(state: &'a State, ctx: &ViewCtx) -> Element<'a, Message> {
    let p = ctx.palette;
    let feed = &state.new_apps;
    let chart = feed
        .chart()
        .view(ctx.clock, &p)
        .height(NEW_APPS_CHART_HEIGHT)
        .wheel_zoom(false)
        .on_select(Message::NewAppsBrush);
    let mut column = column![chart].spacing(8);
    if feed.selection().is_some() {
        column = column.push(
            row![
                text("Showing the brushed part of the chart")
                    .size(12)
                    .color(p.text_secondary),
                small_button(
                    p,
                    "Clear selection",
                    ButtonKind::Ghost,
                    Some(Message::NewAppsClearSelection),
                ),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        );
    }
    column.into()
}

fn new_apps_list<'a>(state: &'a State, p: Palette) -> Element<'a, Message> {
    let feed = &state.new_apps;
    let matching: Vec<_> = feed
        .selected_entries()
        .filter(|e| {
            matches(
                &state.filter,
                &format!("{} {} {}", e.app, e.remote, e.transport),
            )
        })
        .collect();
    if matching.is_empty() {
        return EmptyState::new("No matches")
            .description("No new app matches the filter or the selected part of the chart.")
            .view(p);
    }
    let total = matching.len();
    let days = group_by_day(
        matching.into_iter().take(NEW_APPS_LIST_LIMIT),
        |e| e.ts_unix_ms,
        LocalOffset::current(),
    );
    let mut list = column![].spacing(8);
    for day in days {
        list = list.push(text(day.label).size(14).color(p.text));
        for entry in day.items {
            list = list.push(new_app_row(entry, p));
        }
    }
    if total > NEW_APPS_LIST_LIMIT {
        list = list.push(text(capped_list_note(total)).size(12).color(p.text_muted));
    }
    list.into()
}

/// What the capped New apps list says about the rows it leaves out.
fn capped_list_note(total: usize) -> String {
    format!(
        "Showing the newest {NEW_APPS_LIST_LIMIT} of {total} apps. Select part of the chart, filter or choose a shorter time range to see fewer."
    )
}

/// One New apps entry: its time, app and first connection, with a button that opens the row
/// menu for keyboard users. A right press anywhere on the row opens it too.
fn new_app_row<'a>(entry: &'a NewApp, p: Palette) -> Element<'a, Message> {
    let key = entry.key.clone();
    let open = {
        let key = key.clone();
        move |bounds: Rectangle| Message::NewAppMenu {
            key: key.clone(),
            trigger: ContextTrigger::Key(bounds),
        }
    };
    let actions = focus_button(p, text("...").size(13))
        .padding([0, 8])
        .style(p.button(ButtonKind::Ghost))
        // Shown only to enable the button; the bounds-carrying handlers below replace it.
        .on_press(open(Rectangle::default()))
        .on_press_at(open.clone())
        .on_context(open);
    let content = row![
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
        space::horizontal(),
        Tooltip::new(actions, "Row actions").view(p),
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    ContextRow::wrap(content, false, move |trigger| Message::NewAppMenu {
        key: key.clone(),
        trigger,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_capped_list_note_is_one_clean_sentence() {
        let note = capped_list_note(900);
        assert!(!note.contains("  "));
        assert!(note.starts_with(&format!(
            "Showing the newest {NEW_APPS_LIST_LIMIT} of 900 apps."
        )));
    }
}
