//! Status tab: one card per target with its current state.

use iced::widget::{column, container, mouse_area, row, text, Row};
use iced::{mouse, Alignment, Border, Element, Length, Theme};
use uplink_proto::reachability::{ProbeModes, TargetState, TargetStatus};

use super::super::hop_format::{format_loss, format_ms, protocol_label};
use super::super::model::status_detail::status_detail;
use super::super::model::target_form::ProtocolKind;
use super::super::{Loadable, Message, State};
use crate::format::time::LocalOffset;
use crate::kit::badge::{Badge, Tone};
use crate::kit::empty_state::EmptyState;
use crate::kit::scroll::ScrollPage;
use crate::kit::search_field::SearchField;
use crate::kit::status_glyph::StatusGlyph;
use crate::kit::tooltip::{Position, Tooltip};
use crate::shell::ctx::ViewCtx;
use crate::theme::style::glow_shadow;
use crate::theme::Palette;

const CARD_WIDTH: f32 = 300.0;

pub fn tab<'a>(state: &'a State, p: Palette, ctx: &ViewCtx) -> Element<'a, Message> {
    match &state.targets {
        Loadable::Ready(targets) if targets.is_empty() => return super::no_targets(p, false),
        Loadable::Ready(_) => {}
        Loadable::Unavailable(reason) => {
            return super::needs_service(p, "Targets", reason);
        }
        Loadable::Failed(message) => {
            return EmptyState::new("Could not load targets")
                .description(message.clone())
                .view(p);
        }
        Loadable::Idle | Loadable::Loading => return EmptyState::new("Loading targets...").view(p),
    };
    let search = SearchField::new("Filter by name or host", &state.filter, Message::Filter).view(p);
    let shown = state.filtered_targets();
    if shown.is_empty() {
        return column![search, super::no_matches(p)].spacing(12).into();
    }
    let modes = state.probe_modes();
    let cards = shown.into_iter().map(|status| {
        let selected = state.selected.as_deref() == Some(status.target.id.as_str());
        card(status, selected, modes, p, ctx)
    });
    column![
        search,
        ScrollPage::new(Row::with_children(cards).spacing(12).wrap()).view(p),
    ]
    .spacing(12)
    .into()
}

fn state_tone(state: TargetState) -> Tone {
    match state {
        TargetState::Up => Tone::Success,
        TargetState::Degraded => Tone::Warning,
        TargetState::Down => Tone::Danger,
        TargetState::Unknown => Tone::Neutral,
    }
}

fn state_label(state: TargetState) -> &'static str {
    match state {
        TargetState::Up => "Up",
        TargetState::Degraded => "Degraded",
        TargetState::Down => "Down",
        TargetState::Unknown => "Unknown",
    }
}

fn card<'a>(
    status: &'a TargetStatus,
    selected: bool,
    modes: Option<&ProbeModes>,
    p: Palette,
    ctx: &ViewCtx,
) -> Element<'a, Message> {
    let target = &status.target;
    let tone = state_tone(status.state);
    let mut glyph = StatusGlyph::new(tone).label(state_label(status.state));
    if status.state == TargetState::Down {
        glyph = glyph.pulse(ctx.clock);
    }

    let mut badges = row![Badge::new(protocol_label(target.protocol)).view(p)].spacing(6);
    if !ProtocolKind::of(target.protocol).is_available(modes) {
        badges = badges.push(Badge::new("ICMP only").tone(Tone::Warning).view(p));
    }
    if !target.enabled {
        badges = badges.push(Badge::new("Disabled").view(p));
    }
    if status.consecutive_failures > 0 {
        badges = badges.push(
            Badge::new(format!(
                "{} consecutive failures",
                status.consecutive_failures
            ))
            .tone(Tone::Danger)
            .view(p),
        );
    }

    let readout = match &status.last_run {
        None => "no runs yet".to_owned(),
        Some(run) => match &run.failure {
            Some(failure) => format!("last run failed: {}", failure.message),
            None => format!(
                "loss {}  -  avg {}",
                format_loss(run.ping.loss_pct),
                format_ms(run.ping.rtt_avg_ms)
            ),
        },
    };

    let content = column![
        row![
            text(target.name.as_str())
                .size(15)
                .color(p.text)
                .width(Length::Fill),
            glyph.view(p),
        ]
        .align_y(Alignment::Center),
        text(target.host.as_str()).size(12).color(p.text_secondary),
        badges.wrap(),
        text(readout).size(12).color(p.text_muted),
    ]
    .spacing(8);

    let accent = tone.color(&p);
    let body = container(content)
        .padding(12)
        .width(CARD_WIDTH)
        .style(move |theme: &Theme| {
            let card = p.card()(theme);
            container::Style {
                border: Border {
                    color: if selected { p.accent } else { p.border },
                    width: 1.0,
                    radius: 8.0.into(),
                },
                shadow: glow_shadow(
                    accent,
                    if selected { 0.25 } else { 0.08 },
                    if selected { 14.0 } else { 8.0 },
                ),
                ..card
            }
        });
    let area = mouse_area(body)
        .interaction(mouse::Interaction::Pointer)
        .on_press(press_message(&target.id))
        .on_double_click(double_click_message(&target.id));
    Tooltip::new(
        area,
        status_detail(
            status,
            LocalOffset::offset_at(
                status
                    .last_run
                    .as_ref()
                    .map_or(0, |run| run.finished_unix_ms),
            ),
        ),
    )
    .position(Position::Bottom)
    .view(p)
}

/// A single press selects the target.
pub(in crate::features::reachability) fn press_message(id: &str) -> Message {
    Message::Select(id.to_owned())
}

/// A double-click opens the target editor.
pub(in crate::features::reachability) fn double_click_message(id: &str) -> Message {
    Message::EditTarget(id.to_owned())
}
