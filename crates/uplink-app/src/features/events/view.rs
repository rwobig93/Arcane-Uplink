//! Rendering for the events screen.

use iced::widget::{button, column, container, row, scrollable, space, text, text_input, toggler};
use iced::{Alignment, Background, Border, Element, Length, Shadow, Theme};
use uplink_proto::events::{Criticality, EventRecord};

use super::lib::{criticality_label, is_unread, kind_icon, route_for, KindGroup};
use super::{Availability, Message, State, LOG_TAB};
use crate::kit::badge::{Badge, Tone};
use crate::kit::empty_state::EmptyState;
use crate::kit::last_updated::{format_absolute, format_relative_age, now_ms};
use crate::kit::tabs::Tabs;
use crate::motion::MotionClock;
use crate::shell::ctx::ViewCtx;
use crate::theme::color::with_alpha;
use crate::theme::{ButtonKind, Palette};

pub fn screen<'a>(state: &'a State, ctx: &ViewCtx) -> Element<'a, Message> {
    let p = ctx.palette;
    let body = if state.tabs.selected() == LOG_TAB {
        log_tab(state, p, ctx.clock)
    } else {
        state.types.view(p).map(Message::Types)
    };
    column![
        header(state, p),
        Tabs::new(&state.tab_items, &state.tabs, Message::Tab).view(p, ctx.clock),
        body,
    ]
    .spacing(12)
    .padding(16)
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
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
    let mark_all = button(text("Mark all as read").size(13))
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
    button(text(label).size(12))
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
        ("Any", None),
        ("Event+", Some(Criticality::Event)),
        ("Alert", Some(Criticality::Alert)),
    ];
    let mut criticality = row![text("Minimum").size(12).color(p.text_secondary)]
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
            button(text("Clear filters").size(12))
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
            return EmptyState::new("Event history needs the agent")
                .description(format!("The event log is unavailable: {reason}."))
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

    let visible = state.log.visible(&state.filter, state.expanded);
    if visible.is_empty() {
        let empty = if state.filter.is_active() {
            EmptyState::new("No events match the filters").action(
                button(text("Clear filters").size(13))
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
    for record in visible {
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
                button(text(label).size(13))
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

fn criticality_tone(criticality: Criticality) -> Tone {
    match criticality {
        Criticality::Log => Tone::Neutral,
        Criticality::Event => Tone::Info,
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
    let expanded = state.expanded == Some(record.id);
    let highlight = state
        .highlights
        .get(&record.id)
        .map_or(0.0, |animated| animated.value(clock));
    let tone = criticality_tone(record.criticality);

    let dot_color = if unread {
        p.accent
    } else {
        with_alpha(p.accent, 0.0)
    };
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
            background: Some(Background::Color(with_alpha(tone.color(&p), 0.14))),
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
        Badge::new(criticality_label(record.criticality))
            .tone(tone)
            .view(p),
        text_column,
        text(format_relative_age(received, now))
            .size(12)
            .color(p.text_muted),
    ]
    .spacing(10)
    .align_y(Alignment::Center);

    let base_alpha = if expanded { 0.08 } else { 0.0 };
    let row_button = button(line)
        .width(Length::Fill)
        .padding([8, 10])
        .on_press(Message::ToggleRow(record.id))
        .style(move |_: &Theme, status| {
            let hover = if status == button::Status::Hovered {
                0.08
            } else {
                0.0
            };
            let alpha = f32::max(base_alpha + hover, highlight * 0.3);
            button::Style {
                background: Some(Background::Color(with_alpha(p.accent, alpha))),
                text_color: p.text,
                border: Border {
                    color: with_alpha(p.border, 0.5),
                    width: 1.0,
                    radius: 8.0.into(),
                },
                shadow: Shadow::default(),
                snap: false,
            }
        });

    if !expanded {
        return row_button.into();
    }
    column![row_button, details(record, p)].spacing(4).into()
}

fn details<'a>(record: &'a EventRecord, p: Palette) -> Element<'a, Message> {
    let mut body = column![].spacing(6);
    body = body.push(
        text(record.details.as_deref().unwrap_or("No further details."))
            .size(13)
            .color(p.text),
    );
    let when = u64::try_from(record.ts_unix_ms).unwrap_or(0);
    body = body.push(
        text(format!(
            "{}  |  {}",
            format_absolute(when),
            record.kind.id()
        ))
        .size(12)
        .color(p.text_muted),
    );
    if let Some(route) = record.source_ref.as_ref().and_then(route_for) {
        body = body.push(
            button(text("Open").size(13))
                .padding([4, 12])
                .style(p.button(ButtonKind::Ghost))
                .on_press(Message::Open(route)),
        );
    }
    container(body)
        .padding([8, 14])
        .width(Length::Fill)
        .style(move |_: &Theme| container::Style {
            background: Some(Background::Color(with_alpha(p.base, 0.5))),
            border: Border {
                color: with_alpha(p.border, 0.3),
                width: 1.0,
                radius: 8.0.into(),
            },
            ..Default::default()
        })
        .into()
}
