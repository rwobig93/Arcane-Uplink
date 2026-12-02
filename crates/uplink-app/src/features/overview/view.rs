//! Overview layout: tile grid and the two recent-activity panels.

use iced::widget::{button, column, row, scrollable, text};
use iced::{Alignment, Element, Length};

use super::recent::{
    install_kind_label, take_recent_alerts, RECENT_ALERTS_LIMIT, RECENT_INSTALLS_LIMIT,
};
use super::tiles::Feed;
use super::{Message, State};
use crate::features::alerts::format::{format_date_time, severity_label, severity_tone};
use crate::features::Route;
use crate::kit::badge::{Badge, Tone};
use crate::kit::empty_state::EmptyState;
use crate::kit::focus_button::focus_button;
use crate::kit::panel::Panel;
use crate::kit::skeleton::Skeleton;
use crate::shell::ctx::ViewCtx;
use crate::theme::Palette;

pub fn screen<'a>(state: &'a State, ctx: &ViewCtx) -> Element<'a, Message> {
    let p = ctx.palette;
    let clock = ctx.clock;

    let open = |tile: &'a super::tile::Tile| tile.view(p, clock).map(Message::Open);
    let first = row![open(&state.cpu), open(&state.memory), open(&state.disk)].spacing(12);
    let second = row![
        open(&state.network_tile),
        open(&state.reachability),
        open(&state.space),
    ]
    .spacing(12);

    let body = column![
        text("Overview").size(22).color(p.text),
        column![first, second].spacing(12),
        alerts_panel(state, p, ctx),
        installs_panel(state, p, ctx),
    ]
    .spacing(16)
    .padding(20);
    scrollable(body).height(Length::Fill).into()
}

fn link<'a>(label: &'static str, route: Route, p: Palette) -> Element<'a, Message> {
    focus_button(p, text(label).size(13))
        .padding(0)
        .on_press(Message::Open(route))
        .style(move |_, status| button::Style {
            background: None,
            text_color: match status {
                button::Status::Hovered | button::Status::Pressed => p.accent2,
                _ => p.accent,
            },
            ..button::Style::default()
        })
        .into()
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

fn alerts_panel<'a>(state: &'a State, p: Palette, ctx: &ViewCtx) -> Element<'a, Message> {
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
                    .map(|alert| {
                        entry(
                            Badge::new(severity_label(alert.severity))
                                .tone(severity_tone(alert.severity)),
                            alert.fired_unix_ms,
                            alert.context.summary.clone(),
                            p,
                        )
                    }),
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

fn installs_panel<'a>(state: &'a State, p: Palette, ctx: &ViewCtx) -> Element<'a, Message> {
    let content = list_body(
        &state.installs,
        "Installs unavailable",
        "Loading installs...",
        "No recent installs",
        p,
        ctx,
        |events| {
            column(
                events
                    .iter()
                    .take(RECENT_INSTALLS_LIMIT as usize)
                    .map(|event| {
                        entry(
                            Badge::new(install_kind_label(&event.kind)).tone(Tone::Neutral),
                            event.ts_unix_ms,
                            event.package.name.clone(),
                            p,
                        )
                    }),
            )
            .spacing(6)
            .into()
        },
    );
    Panel::new(content)
        .title("Recent installs")
        .footer(link("View all installs", Route::Installs, p))
        .view(p)
}
