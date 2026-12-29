//! Overview layout: tile grid and the two recent-activity panels.

use iced::widget::{column, row, scrollable, space, text};
use iced::{Alignment, Element, Length};

use uplink_proto::events::{Criticality, EventRecord};

use super::recent::{
    install_kind_label, take_recent_alerts, RECENT_ALERTS_LIMIT, RECENT_EVENTS_LIMIT,
    RECENT_INSTALLS_LIMIT, ZEN_RECENT_LIMIT,
};
use super::tiles::Feed;
use super::{Message, State};
use crate::copy::{event_kind_label, CriticalityLabels};
use crate::features::alerts::format::{
    alert_summary, format_date_time, severity_label, severity_tone,
};
use crate::features::Route;
use crate::kit::badge::{Badge, Tone};
use crate::kit::empty_state::EmptyState;
use crate::kit::focus_button::focus_button;
use crate::kit::form::switch;
use crate::kit::panel::Panel;
use crate::kit::skeleton::Skeleton;
use crate::shell::ctx::ViewCtx;
use crate::theme::{ButtonKind, Palette};

pub fn screen<'a>(state: &'a State, ctx: &ViewCtx) -> Element<'a, Message> {
    let p = ctx.palette;
    let clock = ctx.clock;
    let zen = state.zen;
    let gap = if zen { 8 } else { 12 };

    let open = |tile: &'a super::tile::Tile| tile.view(p, clock, zen).map(Message::Open);
    let first = row![open(&state.cpu), open(&state.memory), open(&state.disk)].spacing(gap);
    let second = row![
        open(&state.network_tile),
        open(&state.reachability),
        open(&state.space),
    ]
    .spacing(gap);

    let title = row![
        text("Overview").size(22).color(p.text),
        space().width(Length::Fill),
        switch(p, "Zen", zen, Message::Zen),
    ]
    .align_y(Alignment::Center);
    let body = column![
        title,
        column![first, second].spacing(gap),
        alerts_panel(state, p, ctx),
        events_panel(state, p, ctx),
        installs_panel(state, p, ctx),
    ];
    let body = if zen {
        body.spacing(8).padding(10)
    } else {
        body.spacing(16).padding(20)
    };
    scrollable(body).height(Length::Fill).into()
}

fn link<'a>(label: &'static str, route: Route, p: Palette) -> Element<'a, Message> {
    focus_button(p, text(label).size(13))
        .padding(0)
        .on_press(Message::Open(route))
        .style(p.button(ButtonKind::Text))
        .into()
}

/// What a panel shows for its feed: the rows, or a placeholder in the compact layout.
enum Body<'a, T> {
    Rows(&'a [T]),
    Placeholder(&'static str),
}

/// Rows when there are any, else the placeholder: unavailable, loading or empty.
fn resolve<'a, T>(
    feed: &'a Feed<Vec<T>>,
    unavailable: &'static str,
    loading: &'static str,
    empty: &'static str,
) -> Body<'a, T> {
    if feed.degraded.is_some() {
        return Body::Placeholder(unavailable);
    }
    match feed.data.as_deref() {
        Some(items) if !items.is_empty() => Body::Rows(items),
        _ if feed.loading => Body::Placeholder(loading),
        _ => Body::Placeholder(empty),
    }
}

/// Skeleton while loading, a labelled placeholder when unavailable or empty, else the rows.
fn list_body<'a, T>(
    feed: &'a Feed<Vec<T>>,
    unavailable: &str,
    loading: &str,
    empty: &str,
    p: Palette,
    ctx: &ViewCtx,
    rows: impl FnOnce(&'a [T]) -> Element<'a, Message>,
) -> Element<'a, Message> {
    if let Some(reason) = &feed.degraded {
        return EmptyState::new(unavailable.to_owned())
            .description(reason.clone())
            .view(p);
    }
    match feed.data.as_deref() {
        Some(items) if !items.is_empty() => rows(items),
        _ if feed.loading => column![
            text(loading.to_owned()).size(13).color(p.text_secondary),
            Skeleton::text(3).view(p, ctx.clock),
        ]
        .spacing(8)
        .into(),
        _ => EmptyState::new(empty.to_owned()).view(p),
    }
}

fn entry<'a>(badge: Badge, when: i64, summary: String, p: Palette) -> Element<'a, Message> {
    row![
        badge.view(p),
        text(format_date_time(Some(when)))
            .size(12)
            .color(p.text_muted),
        text(summary).size(13).color(p.text),
    ]
    .spacing(8)
    .align_y(Alignment::Center)
    .into()
}

/// Compact card: the panel title inline, then the newest item or a one-line placeholder.
fn zen_panel<'a>(
    title: &'static str,
    content: Element<'a, Message>,
    p: Palette,
) -> Element<'a, Message> {
    let line = row![text(title).size(12).color(p.text_secondary), content]
        .spacing(12)
        .align_y(Alignment::Center);
    Panel::new(line).padding(6).view(p)
}

fn placeholder<'a>(message: &'static str, p: Palette) -> Element<'a, Message> {
    text(message).size(13).color(p.text_muted).into()
}

fn alert_entry<'a>(
    alert: &'a uplink_proto::alerts::AlertRecord,
    p: Palette,
) -> Element<'a, Message> {
    entry(
        Badge::new(severity_label(alert.severity)).tone(severity_tone(alert.severity)),
        alert.fired_unix_ms,
        alert_summary(alert, None).into_owned(),
        p,
    )
}

/// Badge tone per level, rising with the level.
fn criticality_tone(criticality: Criticality) -> Tone {
    match criticality {
        Criticality::Log => Tone::Neutral,
        Criticality::Event => Tone::Info,
        Criticality::Notify => Tone::Warning,
        Criticality::Alert => Tone::Danger,
    }
}

fn event_entry<'a>(record: &'a EventRecord, p: Palette) -> Element<'a, Message> {
    entry(
        Badge::new(CriticalityLabels::name(record.criticality))
            .tone(criticality_tone(record.criticality)),
        record.ts_unix_ms,
        format!("{} - {}", event_kind_label(&record.kind), record.summary),
        p,
    )
}

fn install_entry<'a>(
    event: &'a uplink_proto::installs::InstallEvent,
    p: Palette,
) -> Element<'a, Message> {
    entry(
        Badge::new(install_kind_label(&event.kind)).tone(Tone::Neutral),
        event.ts_unix_ms,
        event.package.name.clone(),
        p,
    )
}

fn alerts_panel<'a>(state: &'a State, p: Palette, ctx: &ViewCtx) -> Element<'a, Message> {
    if state.zen {
        let content = match resolve(
            &state.alerts,
            "Alerts unavailable",
            "Loading alerts...",
            "No recent alerts",
        ) {
            Body::Rows(alerts) => column(
                take_recent_alerts(alerts, ZEN_RECENT_LIMIT)
                    .iter()
                    .map(|alert| alert_entry(alert, p)),
            )
            .into(),
            Body::Placeholder(message) => placeholder(message, p),
        };
        return zen_panel("Recent alerts", content, p);
    }
    let content = list_body(
        &state.alerts,
        "Alerts unavailable",
        "Loading alerts...",
        "No recent alerts",
        p,
        ctx,
        |alerts| {
            column(
                take_recent_alerts(alerts, RECENT_ALERTS_LIMIT)
                    .iter()
                    .map(|alert| alert_entry(alert, p)),
            )
            .spacing(6)
            .into()
        },
    );
    Panel::new(content)
        .title("Recent alerts")
        .footer(link("View all alerts", Route::Alerts, p))
        .view(p)
}

fn events_panel<'a>(state: &'a State, p: Palette, ctx: &ViewCtx) -> Element<'a, Message> {
    if state.zen {
        let content = match resolve(
            &state.events,
            "Events unavailable",
            "Loading events...",
            "No recent events",
        ) {
            Body::Rows(records) => column(
                records
                    .iter()
                    .take(ZEN_RECENT_LIMIT)
                    .map(|record| event_entry(record, p)),
            )
            .into(),
            Body::Placeholder(message) => placeholder(message, p),
        };
        return zen_panel("Recent events", content, p);
    }
    let content = list_body(
        &state.events,
        "Events unavailable",
        "Loading events...",
        "No recent events",
        p,
        ctx,
        |records| {
            column(
                records
                    .iter()
                    .take(RECENT_EVENTS_LIMIT as usize)
                    .map(|record| event_entry(record, p)),
            )
            .spacing(6)
            .into()
        },
    );
    Panel::new(content)
        .title("Recent events")
        .footer(link("View all events", Route::Events, p))
        .view(p)
}

fn installs_panel<'a>(state: &'a State, p: Palette, ctx: &ViewCtx) -> Element<'a, Message> {
    if state.zen {
        let content = match resolve(
            &state.installs,
            "Software unavailable",
            "Loading software...",
            "No recent software changes",
        ) {
            Body::Rows(events) => column(
                events
                    .iter()
                    .take(ZEN_RECENT_LIMIT)
                    .map(|event| install_entry(event, p)),
            )
            .into(),
            Body::Placeholder(message) => placeholder(message, p),
        };
        return zen_panel("Recent software changes", content, p);
    }
    let content = list_body(
        &state.installs,
        "Software unavailable",
        "Loading software...",
        "No recent software changes",
        p,
        ctx,
        |events| {
            column(
                events
                    .iter()
                    .take(RECENT_INSTALLS_LIMIT as usize)
                    .map(|event| install_entry(event, p)),
            )
            .spacing(6)
            .into()
        },
    );
    Panel::new(content)
        .title("Recent software changes")
        .footer(link("View all software", Route::Installs, p))
        .view(p)
}
