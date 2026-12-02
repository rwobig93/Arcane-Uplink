//! Status tab: one card per target with its current state.

use iced::widget::{button, column, container, row, scrollable, text, Row};
use iced::{Alignment, Background, Border, Element, Length, Theme};
use uplink_proto::reachability::{ProbeModes, TargetState, TargetStatus};

use super::super::hop_format::{format_loss, format_ms, protocol_label};
use super::super::model::target_form::ProtocolKind;
use super::super::{Loadable, Message, State};
use crate::kit::badge::{Badge, Tone};
use crate::kit::empty_state::EmptyState;
use crate::kit::status_glyph::StatusGlyph;
use crate::shell::ctx::ViewCtx;
use crate::theme::color::with_alpha;
use crate::theme::style::glow_shadow;
use crate::theme::Palette;

const CARD_WIDTH: f32 = 300.0;

pub fn tab<'a>(state: &'a State, p: Palette, ctx: &ViewCtx) -> Element<'a, Message> {
    let targets = match &state.targets {
        Loadable::Ready(targets) => targets,
        Loadable::Unavailable(reason) => {
            return EmptyState::new("Reachability requires the agent")
                .description(reason.clone())
                .view(p);
        }
        Loadable::Failed(message) => {
            return EmptyState::new("Could not load targets")
                .description(message.clone())
                .view(p);
        }
        Loadable::Idle | Loadable::Loading => return EmptyState::new("Loading targets...").view(p),
    };
    if targets.is_empty() {
        return EmptyState::new("No targets configured")
            .description("Add a target on the Targets tab, for example 1.1.1.1 over ICMP.")
            .view(p);
    }
    let modes = state.probe_modes();
    let cards = targets.iter().map(|status| {
        let selected = state.selected.as_deref() == Some(status.target.id.as_str());
        card(status, selected, modes, p, ctx)
    });
    scrollable(Row::with_children(cards).spacing(12).wrap())
        .style(p.scrollable())
        .height(Length::Fill)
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
    button(container(content).padding(12).width(Length::Fill))
        .width(CARD_WIDTH)
        .padding(0)
        .on_press(Message::Select(target.id.clone()))
        .style(move |_: &Theme, state| {
            let hovered = matches!(state, button::Status::Hovered | button::Status::Pressed);
            let edge = if selected {
                p.accent
            } else if hovered {
                with_alpha(p.accent, 0.6)
            } else {
                p.border
            };
            button::Style {
                background: Some(Background::Color(p.raised)),
                text_color: p.text,
                border: Border {
                    color: edge,
                    width: if selected { 1.5 } else { 1.0 },
                    radius: 10.0.into(),
                },
                shadow: glow_shadow(
                    accent,
                    if selected { 0.25 } else { 0.08 },
                    if selected { 14.0 } else { 8.0 },
                ),
                ..button::Style::default()
            }
        })
        .into()
}
