//! Rendering for the events screen.

use iced::widget::{
    column, container, mouse_area, row, scrollable, space, text, text_input, toggler,
};
use iced::{Alignment, Background, Border, Color, Element, Length, Theme};
use uplink_proto::events::{Criticality, EventRecord};

use super::lib::{is_unread, kind_icon, KindGroup};
use super::{detail, Availability, Message, State, LOG_TAB};
use crate::copy::{service_needed, CriticalityLabels};
use crate::kit::badge::{Badge, Tone};
use crate::kit::empty_state::EmptyState;
use crate::kit::focus_button::focus_button;
use crate::kit::last_updated::{format_relative_age, now_ms};
use crate::kit::list::ListRow;
use crate::kit::tabs::Tabs;
use crate::motion::MotionClock;
use crate::shell::ctx::ViewCtx;
use crate::theme::color::with_alpha;
use crate::theme::style::alpha;
use crate::theme::{ButtonKind, Palette};

/// Fill strength of the flash on a freshly arrived row at full highlight.
const HIGHLIGHT_ALPHA: f32 = 0.3;

pub fn screen<'a>(state: &'a State, ctx: &ViewCtx) -> Element<'a, Message> {
    let p = ctx.palette;
    let body = if state.tabs.selected() == LOG_TAB {
        log_tab(state, p, ctx.clock)
    } else {
        state.types.view(p, ctx.config).map(Message::Types)
    };
    let page = column![
        header(state, p),
        Tabs::new(&state.tab_items, &state.tabs, Message::Tab).view(p, ctx.clock),
        body,
    ]
    .spacing(12)
    .padding(16)
    .width(Length::Fill)
    .height(Length::Fill);

    match state.detail.as_ref() {
        Some(open) => {
            let record = state.log.get(open.id).unwrap_or(&open.record);
            detail::view(page.into(), record, open, p)
        }
        None => page.into(),
    }
}

fn header(state: &State, p: Palette) -> Element<'_, Message> {
    let unread = state.log.unread();
    let mut title = row![text("Events").size(22).color(p.text)]
        .spacing(12)
        .align_y(Alignment::Center);
    if unread > 0 {
        title = title.push(
            Badge::new(format!("{unread} unread"))
                .tone(Tone::Info)
                .view(p),
        );
    }
    let mark_all = focus_button(p, text("Mark all as read").size(13))
        .padding([6, 12])
        .style(p.button(ButtonKind::Primary))
        .on_press_maybe((unread > 0).then_some(Message::MarkAll));
    row![title, space().width(Length::Fill), mark_all]
        .align_y(Alignment::Center)
        .into()
}

fn log_tab<'a>(state: &'a State, p: Palette, clock: &MotionClock) -> Element<'a, Message> {
    column![filters(state, p), log_body(state, p, clock)]
        .spacing(12)
        .height(Length::Fill)
        .into()
}

fn chip(
    label: &'static str,
    selected: bool,
    message: Message,
    p: Palette,
) -> Element<'static, Message> {
    let kind = if selected {
        ButtonKind::Primary
    } else {
        ButtonKind::Ghost
    };
    focus_button(p, text(label).size(12))
        .padding([3, 10])
        .style(p.button(kind))
        .on_press(message)
        .into()
}

fn filters(state: &State, p: Palette) -> Element<'_, Message> {
    let filter = &state.filter;
    let mut groups = row![].spacing(6).align_y(Alignment::Center);
    for group in KindGroup::ALL {
        groups = groups.push(chip(
            group.label(),
            filter.groups.contains(&group),
            Message::ToggleGroup(group),
            p,
        ));
    }

    let levels = [
        ("All", None),
        ("Event and above", Some(Criticality::Event)),
        ("Notify and above", Some(Criticality::Notify)),
        ("Alerts only", Some(Criticality::Alert)),
    ];
    let mut criticality = row![text("Show").size(12).color(p.text_secondary)]
        .spacing(6)
        .align_y(Alignment::Center);
    for (label, level) in levels {
        criticality = criticality.push(chip(
            label,
            filter.min_criticality == level,
            Message::MinCriticality(level),
            p,
        ));
    }

    let search = text_input("Search events", &filter.search)
        .on_input(Message::Search)
        .size(13)
        .padding([6, 10])
        .width(260)
        .style(p.text_input());
    let unread_only = toggler(filter.unread_only)
        .label("Unread only")
        .size(18)
        .text_size(13)
        .on_toggle(Message::UnreadOnly)
        .style(p.toggler());

    let mut second = row![search, criticality, unread_only]
        .spacing(18)
        .align_y(Alignment::Center);
    if filter.is_active() {
        second = second.push(
            focus_button(p, text("Clear filters").size(12))
                .padding([3, 10])
                .style(p.button(ButtonKind::Ghost))
                .on_press(Message::ClearFilters),
        );
    }
    column![groups, second].spacing(8).into()
}

fn log_body<'a>(state: &'a State, p: Palette, clock: &MotionClock) -> Element<'a, Message> {
    match &state.availability {
        Availability::Unavailable(reason) => {
            return EmptyState::new(service_needed("Events"))
                .description(reason.clone())
                .view(p);
        }
        Availability::Error(message) => {
            return EmptyState::new("Could not load events")
                .description(message.clone())
                .view(p);
        }
        Availability::Loading if state.log.is_empty() => {
            return EmptyState::new("Loading events...").view(p);
        }
        Availability::Loading | Availability::Ready => {}
    }

    if state.visible.is_empty() {
        let empty = if state.filter.is_active() {
            EmptyState::new("No events match your filters").action(
                focus_button(p, text("Clear filters").size(13))
                    .padding([6, 12])
                    .style(p.button(ButtonKind::Ghost))
                    .on_press(Message::ClearFilters),
            )
        } else {
            EmptyState::new("No events yet")
                .description("Installs, new network apps and device changes show up here.")
        };
        return empty.view(p);
    }

    let now = now_ms();
    let mut list = column![].spacing(6).width(Length::Fill);
    for record in state.visible.rows(&state.log) {
        list = list.push(event_row(state, record, p, clock, now));
    }
    if state.has_more {
        let label = if state.loading_more {
            "Loading..."
        } else {
            "Load more"
        };
        list = list.push(
            container(
                focus_button(p, text(label).size(13))
                    .padding([6, 14])
                    .style(p.button(ButtonKind::Ghost))
                    .on_press_maybe((!state.loading_more).then_some(Message::LoadMore)),
            )
            .center_x(Length::Fill)
            .padding(8),
        );
    }
    scrollable(container(list).padding([0, 12]))
        .style(p.scrollable())
        .height(Length::Fill)
        .into()
}

/// Badge and icon tone per level, rising with the level so the four stay
/// apart; the badge text carries the name.
pub(super) fn criticality_tone(criticality: Criticality) -> Tone {
    match criticality {
        Criticality::Log => Tone::Neutral,
        Criticality::Event => Tone::Info,
        Criticality::Notify => Tone::Warning,
        Criticality::Alert => Tone::Danger,
    }
}

fn event_row<'a>(
    state: &'a State,
    record: &'a EventRecord,
    p: Palette,
    clock: &MotionClock,
    now: u64,
) -> Element<'a, Message> {
    let unread = is_unread(record);
    let expanded = state.detail.as_ref().is_some_and(|d| d.id == record.id);
    let highlight = state
        .highlights
        .get(&record.id)
        .map_or(0.0, |animated| animated.value(clock));
    let tone = criticality_tone(record.criticality);

    let dot_color = if unread { p.accent } else { Color::TRANSPARENT };
    let dot = container(space())
        .width(8)
        .height(8)
        .style(move |_: &Theme| container::Style {
            background: Some(Background::Color(dot_color)),
            border: Border {
                radius: 4.0.into(),
                ..Default::default()
            },
            ..Default::default()
        });
    let glyph = container(kind_icon(&record.kind).view(14.0, tone.color(&p)))
        .width(26)
        .height(26)
        .center_x(26)
        .center_y(26)
        .style(move |_: &Theme| container::Style {
            background: Some(Background::Color(with_alpha(
                tone.color(&p),
                alpha::ROW_SELECTED,
            ))),
            border: Border {
                radius: 6.0.into(),
                ..Default::default()
            },
            ..Default::default()
        });

    let title_color = if unread { p.text } else { p.text_secondary };
    let text_column = column![
        text(&record.title).size(14).color(title_color),
        text(&record.summary).size(12).color(p.text_secondary),
    ]
    .spacing(2)
    .width(Length::Fill);
    let received = u64::try_from(record.ts_unix_ms).unwrap_or(0);
    let line = row![
        dot,
        glyph,
        Badge::new(CriticalityLabels::name(record.criticality))
            .tone(tone)
            .view(p),
        text_column,
        text(format_relative_age(received, now))
            .size(12)
            .color(p.text_muted),
    ]
    .spacing(10)
    .align_y(Alignment::Center);

    let list_row = ListRow::new(line)
        .selected(expanded)
        .on_press(Message::Open(record.id))
        .highlight(highlight * HIGHLIGHT_ALPHA)
        .view(p);

    mouse_area(list_row)
        .on_right_press(Message::ToggleRead(record.id))
        .into()
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use tokio::runtime::Runtime;
    use uplink_proto::events::EventKind;

    use super::*;
    use crate::shell::ctx::AppCtx;

    fn record(id: i64, read: bool) -> EventRecord {
        EventRecord {
            id,
            ts_unix_ms: 1_700_000_000_000,
            kind: EventKind::InstallAdded,
            criticality: Criticality::Event,
            title: format!("Title {id}"),
            summary: "Summary".into(),
            details: None,
            source_ref: None,
            dedup_key: None,
            read,
            fields: Vec::new(),
            path: None,
        }
    }

    #[test]
    fn event_row_builds_for_unread_and_read_records() {
        let runtime = Runtime::new().expect("runtime");
        let ctx = AppCtx::detached(runtime.handle().clone());
        let state = State::new(&ctx);
        let clock = MotionClock::new(Instant::now(), false);
        let p = Palette::default();
        for read in [false, true] {
            let record = record(1, read);
            let _ = event_row(&state, &record, p, &clock, now_ms());
        }
    }
}
