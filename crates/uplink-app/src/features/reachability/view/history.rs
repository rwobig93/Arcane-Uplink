//! History tab: round-trip latency and loss for the selected target, plus one hop's history.

use iced::widget::{column, pick_list, row, scrollable, space, text};
use iced::{Alignment, Element, Length};

use super::super::{HopChoice, Loadable, Message, State};
use super::target_picker;
use crate::kit::chart::ChartState;
use crate::kit::empty_state::EmptyState;
use crate::kit::export::ExportButtons;
use crate::kit::panel::Section;
use crate::kit::range_picker::{RangePicker, TimeRangePreset};
use crate::shell::ctx::ViewCtx;
use crate::theme::Palette;

const CHART_HEIGHT: f32 = 180.0;

pub fn tab<'a>(state: &'a State, p: Palette, ctx: &ViewCtx) -> Element<'a, Message> {
    let header = row![
        target_picker(state, p),
        space().width(Length::Fill),
        RangePicker::new(
            TimeRangePreset::UP_TO_30_DAYS,
            Some(state.history_range),
            p,
            Message::HistoryRange
        )
        .view(),
        ExportButtons::new(p, Message::ExportHistory)
            .enabled(!state.history_is_empty())
            .view(),
    ]
    .spacing(12)
    .align_y(Alignment::Center);

    if state.selected.is_none() {
        return column![header, super::no_targets(p, false)]
            .spacing(12)
            .into();
    }

    let mut body = column![
        titled(
            p,
            "Round-trip latency",
            chart_or_empty(
                &state.latency_chart,
                &state.latency,
                state.latency.ready().is_some_and(|v| !v.is_empty()),
                p,
                ctx
            )
        ),
        titled(
            p,
            "Packet loss",
            chart_or_empty(
                &state.loss_chart,
                &state.runs,
                !state.loss_points.is_empty(),
                p,
                ctx
            )
        ),
    ]
    .spacing(8)
    .padding([0, 12]);

    if state.hop_choices.is_empty() {
        body = body.push(EmptyState::new("No hop data yet to chart per-hop history").view(p));
    } else {
        let picker = pick_list(
            state.hop_choices.as_slice(),
            state.history_hop,
            |choice: HopChoice| Message::HistoryHop(choice),
        )
        .placeholder("Choose a hop")
        .text_size(13)
        .padding([6, 10])
        .style(p.pick_list())
        .menu_style(p.menu())
        .width(Length::Fixed(260.0));
        body = body.push(
            row![
                text("Per-hop history").size(13).color(p.text_secondary),
                picker
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        );
        if let Some(hop) = state.history_hop {
            body = body
                .push(titled(
                    p,
                    format!("Hop {} latency", hop.ttl),
                    hop_chart(
                        &state.hop_latency_chart,
                        &state.runs,
                        state.hop_latency_points,
                        p,
                        ctx,
                    ),
                ))
                .push(titled(
                    p,
                    format!("Hop {} loss", hop.ttl),
                    hop_chart(
                        &state.hop_loss_chart,
                        &state.runs,
                        state.hop_loss_points,
                        p,
                        ctx,
                    ),
                ));
        }
    }

    column![
        header,
        scrollable(body).style(p.scrollable()).height(Length::Fill),
    ]
    .spacing(12)
    .into()
}

fn titled<'a>(
    p: Palette,
    title: impl Into<String>,
    content: Element<'a, Message>,
) -> Element<'a, Message> {
    Section::new(title, content).view(p)
}

fn chart<'a>(chart: &'a ChartState, p: Palette, ctx: &ViewCtx) -> Element<'a, Message> {
    chart
        .view::<Message>(ctx.clock, &p)
        .height(CHART_HEIGHT)
        .wheel_zoom(false)
        .into()
}

/// The chart once its data is in; otherwise why it is not.
fn chart_or_empty<'a, T>(
    state: &'a ChartState,
    source: &Loadable<T>,
    has_points: bool,
    p: Palette,
    ctx: &ViewCtx,
) -> Element<'a, Message> {
    match source {
        Loadable::Ready(_) if has_points => chart(state, p, ctx),
        Loadable::Ready(_) => EmptyState::new("No samples in this range").view(p),
        Loadable::Unavailable(reason) => EmptyState::new("History unavailable")
            .description(reason.clone())
            .view(p),
        Loadable::Failed(message) => EmptyState::new("History unavailable")
            .description(message.clone())
            .view(p),
        Loadable::Idle | Loadable::Loading => EmptyState::new("Loading...").view(p),
    }
}

fn hop_chart<'a>(
    state: &'a ChartState,
    runs: &Loadable<Vec<uplink_proto::reachability::ProbeRun>>,
    points: usize,
    p: Palette,
    ctx: &ViewCtx,
) -> Element<'a, Message> {
    if matches!(runs, Loadable::Ready(_)) && points == 0 {
        return EmptyState::new("No data for this hop in range").view(p);
    }
    chart_or_empty(state, runs, points > 0, p, ctx)
}
