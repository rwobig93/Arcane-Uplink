//! Path and hops tab: the path graph above the mtr-style hop table for the selected target.

use iced::widget::{column, container, row, space};
use iced::{Alignment, Element, Length};

use super::super::model::incident_events::latest_path_change;
use super::super::{Loadable, Message, State};
use super::target_picker;
use crate::kit::badge::{Badge, Tone};
use crate::kit::empty_state::EmptyState;
use crate::kit::focus_button::focus_button;
use crate::kit::form::{action_button, muted_text, warning_text};
use crate::kit::last_updated::format_absolute;
use crate::kit::panel::Section;
use crate::kit::table::table;
use crate::shell::ctx::ViewCtx;
use crate::theme::{ButtonKind, Palette};

const GRAPH_HEIGHT: f32 = 330.0;

pub fn tab<'a>(state: &'a State, p: Palette, ctx: &ViewCtx) -> Element<'a, Message> {
    let mut header = row![target_picker(state, p), space().width(Length::Fill)]
        .spacing(12)
        .align_y(Alignment::Center);
    if let Some(problem) = &state.live_problem {
        header = header.push(warning_text(p, format!("Live updates paused: {problem}")));
    } else if state.runs_sub.is_some() {
        header = header.push(Badge::new("Live").tone(Tone::Success).view(p));
    }

    let Some(target_id) = state.selected.as_deref() else {
        return column![
            header,
            EmptyState::new("Select a target to see its live hop table and path graph").view(p)
        ]
        .spacing(12)
        .into();
    };

    if state.hop_rows.is_empty() {
        let empty = match &state.rolling_hops {
            Loadable::Unavailable(reason) => super::needs_service(p, "Route details", reason),
            Loadable::Loading => EmptyState::new("Loading...").view(p),
            _ => EmptyState::new("No trace data yet")
                .description("The route appears after the first route check finishes.")
                .view(p),
        };
        return column![header, empty].spacing(12).into();
    }

    let mut context = row![].spacing(8).align_y(Alignment::Center);
    if let Some(blamed) = state.hop_rows.iter().find(|r| r.blamed) {
        context = context.push(
            Badge::new(format!(
                "Likely cause: hop {} ({})",
                blamed.ttl, blamed.host
            ))
            .tone(Tone::Danger)
            .view(p),
        );
    }
    if let Some(change) = latest_path_change(state.context.records(), target_id) {
        let at = format_absolute(u64::try_from(change.ts_unix_ms).unwrap_or(0));
        context = context.push(
            focus_button(
                p,
                Badge::new(format!("Path changed {at}"))
                    .tone(Tone::Info)
                    .view(p),
            )
            .padding(0)
            .on_press(Message::OpenPathHistory)
            .style(p.text_hover_button()),
        );
    }
    context = context.push(action_button(
        p,
        "Route history",
        ButtonKind::Ghost,
        Some(Message::OpenPathHistory),
    ));
    context = context.push(space().width(Length::Fill));
    context = context.push(muted_text(
        p,
        "Click a hop for details. Drag to pan, scroll to zoom, right-click empty space to reset.",
    ));

    let graph = container(state.path_graph.view(
        p,
        ctx.clock,
        GRAPH_HEIGHT,
        state.selected_hop_ttl(),
        Message::OpenHop,
        Message::HopMenu,
    ))
    .width(Length::Fill)
    .clip(true)
    .style(p.panel());

    column![
        header,
        context,
        graph,
        Section::new(
            "Hops",
            table(
                &state.hop_table,
                &state.hop_rows,
                &state.hop_columns,
                p,
                None,
                Message::HopTable
            )
        )
        .height(Length::Fill)
        .view(p),
    ]
    .spacing(10)
    .height(Length::Fill)
    .into()
}
