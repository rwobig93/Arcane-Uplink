//! Targets tab: configured targets with add, edit, check-now and delete.

use iced::widget::{column, row, space, text};
use iced::{Alignment, Element, Length};
use uplink_proto::reachability::{CheckKind, TargetStatus};

use super::super::hop_format::protocol_label;
use super::super::{Loadable, Message, State};
use crate::kit::badge::{Badge, Tone};
use crate::kit::empty_state::EmptyState;
use crate::kit::export::ExportButtons;
use crate::kit::form::{action_button, small_button};
use crate::kit::list::ListRow;
use crate::kit::scroll::ScrollPage;
use crate::kit::search_field::SearchField;
use crate::theme::{ButtonKind, Palette};

pub fn tab<'a>(state: &'a State, p: Palette) -> Element<'a, Message> {
    let available = state.targets.ready().is_some();
    let count = state.configured_count();
    let header = row![
        action_button(
            p,
            "Add target",
            ButtonKind::Primary,
            available.then_some(Message::AddTarget)
        ),
        space().width(Length::Fill),
        text("Export").size(12).color(p.text_muted),
        ExportButtons::new(p, Message::ExportTargets)
            .enabled(count > 0)
            .view(),
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    let body: Element<'a, Message> = match &state.targets {
        Loadable::Ready(targets) if targets.is_empty() => super::no_targets(p, true),
        Loadable::Ready(_) => {
            let shown = state.filtered_targets();
            let list: Element<'a, Message> = if shown.is_empty() {
                super::no_matches(p)
            } else {
                ScrollPage::new(
                    column(shown.into_iter().map(|status| target_row(state, status, p))).spacing(6),
                )
                .view(p)
            };
            column![
                SearchField::new("Filter by name or host", &state.filter, Message::Filter).view(p),
                list
            ]
            .spacing(12)
            .into()
        }
        Loadable::Unavailable(reason) => super::needs_service(p, "Targets", reason),
        Loadable::Failed(message) => EmptyState::new("Could not load targets")
            .description(message.clone())
            .view(p),
        Loadable::Idle | Loadable::Loading => EmptyState::new("Loading targets...").view(p),
    };
    column![header, body].spacing(12).into()
}

fn check_label(kind: &CheckKind) -> &'static str {
    match kind {
        CheckKind::Http { .. } => "HTTP check",
        CheckKind::Tls { .. } => "TLS check",
        CheckKind::Dns { .. } => "DNS check",
        CheckKind::TcpPort { .. } => "TCP port check",
    }
}

fn target_row<'a>(state: &'a State, status: &'a TargetStatus, p: Palette) -> Element<'a, Message> {
    let target = &status.target;
    let mut badges = row![Badge::new(protocol_label(target.protocol)).view(p)].spacing(6);
    if let Some(check) = &target.check {
        badges = badges.push(
            Badge::new(check_label(&check.kind))
                .tone(Tone::Info)
                .view(p),
        );
    }
    badges = badges.push(if target.enabled {
        Badge::new("Enabled").tone(Tone::Success).view(p)
    } else {
        Badge::new("Disabled").view(p)
    });

    let running = state.running.contains(&target.id);
    let id = target.id.clone();
    let actions = row![
        small_button(
            p,
            "Edit",
            ButtonKind::Ghost,
            Some(Message::EditTarget(id.clone()))
        ),
        small_button(
            p,
            if running { "Checking..." } else { "Check now" },
            ButtonKind::Ghost,
            (!running).then(|| Message::RunNow(id.clone())),
        ),
        small_button(
            p,
            "Delete",
            ButtonKind::Danger,
            Some(Message::DeleteTarget(id))
        ),
    ]
    .spacing(6);

    ListRow::new(
        row![
            column![
                text(target.name.as_str()).size(14).color(p.text),
                text(target.host.as_str()).size(12).color(p.text_secondary),
            ]
            .spacing(2)
            .width(Length::FillPortion(3)),
            container_badges(badges.into()),
            actions,
        ]
        .spacing(12)
        .align_y(Alignment::Center),
    )
    .view(p)
}

fn container_badges(badges: Element<'_, Message>) -> Element<'_, Message> {
    iced::widget::container(badges)
        .width(Length::FillPortion(3))
        .into()
}

#[cfg(test)]
mod tests {
    use tokio::runtime::Runtime;
    use uplink_proto::reachability::{Target, TargetState};

    use super::*;
    use crate::shell::ctx::AppCtx;

    #[test]
    fn a_target_row_builds_for_a_sample_target() {
        let runtime = Runtime::new().expect("runtime");
        let ctx = AppCtx::detached(runtime.handle().clone());
        let state = State::new(&ctx);
        let status = TargetStatus {
            target: Target::new("web", "10.0.0.5"),
            state: TargetState::Up,
            consecutive_failures: 0,
            last_run: None,
        };
        let _ = target_row(&state, &status, Palette::default());
    }
}
