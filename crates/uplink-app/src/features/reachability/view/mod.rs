//! Rendering for the reachability screen.

mod evidence;
mod history;
mod hop_detail;
mod incident_detail;
mod incidents;
mod path;
mod path_history;
pub(super) mod status;
mod targets;

use iced::widget::{column, row, space, text};
use iced::{Alignment, Element, Length};
use uplink_proto::reachability::ProbeMode;

use super::{
    Message, State, TargetChoice, HISTORY_TAB, INCIDENTS_TAB, PATH_TAB, STATUS_TAB, TARGETS_TAB,
};
use crate::kit::badge::{Badge, Tone};
use crate::kit::dropdown::dropdown;
use crate::kit::empty_state::EmptyState;
use crate::kit::form::{action_button, muted_text};
use crate::kit::modal::{self, Modal, ModalSize};
use crate::kit::tabs::Tabs;
use crate::kit::tooltip::Tooltip;
use crate::shell::ctx::ViewCtx;
use crate::theme::{ButtonKind, Palette};

pub fn screen<'a>(state: &'a State, ctx: &ViewCtx) -> Element<'a, Message> {
    let p = ctx.palette;
    let mut title = row![text("Reachability").size(22).color(p.text)]
        .spacing(12)
        .align_y(Alignment::Center);
    if let Some(capabilities) = state
        .capabilities
        .as_ref()
        .filter(|c| c.mode == ProbeMode::Degraded)
    {
        let badge = Badge::new("ICMP only").tone(Tone::Warning).view(p);
        title = title.push(match &capabilities.degraded_reason {
            Some(reason) => Tooltip::new(badge, reason.clone()).view(p),
            None => badge,
        });
    }
    let body = match state.tabs.selected() {
        STATUS_TAB => status::tab(state, p, ctx),
        TARGETS_TAB => targets::tab(state, p),
        PATH_TAB => path::tab(state, p, ctx),
        HISTORY_TAB => history::tab(state, p, ctx),
        INCIDENTS_TAB => incidents::tab(state, p),
        _ => space().into(),
    };
    column![
        title,
        Tabs::new(&state.tab_items, &state.tabs, Message::Tab).view(p, ctx.clock),
        body,
    ]
    .spacing(12)
    .padding(16)
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

/// The open dialog; only one is shown at a time.
pub fn dialog<'a>(state: &'a State, ctx: &ViewCtx) -> Option<Element<'a, Message>> {
    let p = ctx.palette;
    let page = modal::blank();
    if let Some(editor) = &state.editor {
        let title = if editor.is_new() {
            "Add target"
        } else {
            "Edit target"
        };
        let reason = state
            .capabilities
            .as_ref()
            .and_then(|c| c.degraded_reason.as_deref());
        let dialog = Modal::new(
            page,
            editor
                .view(p, state.probe_modes(), reason)
                .map(Message::Editor),
            Message::CloseEditor,
        )
        .title(title)
        .top_bar(editor.top_bar(p, state.probe_modes()).map(Message::Editor))
        .footer(editor.footer(
            p,
            editor.footer_message(state.probe_modes(), state.configured_count()),
            Message::SaveTarget,
            Message::CloseEditor,
        ))
        .dismissible(!editor.is_saving())
        .size(ModalSize::Wide)
        .anchored(true)
        .view(p);
        return Some(dialog);
    }
    if let Some(choice) = &state.pending_delete {
        let body = column![
            text(format!("Delete target {}?", choice.name))
                .size(14)
                .color(p.text),
            muted_text(
                p,
                "Its history and incidents stay saved by the Arcane Uplink service until they age out."
            ),
        ]
        .spacing(8);
        let footer = row![
            space().width(Length::Fill),
            action_button(
                p,
                "Cancel",
                ButtonKind::Ghost,
                (!state.deleting).then_some(Message::CancelDelete)
            ),
            action_button(
                p,
                if state.deleting {
                    "Deleting..."
                } else {
                    "Delete"
                },
                ButtonKind::Danger,
                (!state.deleting).then_some(Message::ConfirmDelete)
            ),
        ]
        .spacing(8);
        let dialog = Modal::new(page, body, Message::CancelDelete)
            .title("Delete target")
            .footer(footer)
            .dismissible(!state.deleting)
            .view(p);
        return Some(dialog);
    }
    if let Some(detail) = &state.hop_detail {
        return Some(hop_detail::dialog(state, detail, p, page));
    }
    if let Some(detail) = &state.incident_detail {
        return Some(incident_detail::dialog(state, detail, p, page));
    }
    if state.path_history.is_open() {
        return Some(path_history::dialog(state, p, page));
    }
    None
}

/// Empty state shared by every tab when no target exists yet; `on_targets_tab` words the
/// hint for the tab where the Add button already is.
fn no_targets<'a>(p: Palette, on_targets_tab: bool) -> Element<'a, Message> {
    let hint = if on_targets_tab {
        "Use Add target to start monitoring, for example 1.1.1.1 over ICMP."
    } else {
        "Add a target on the Targets tab, for example 1.1.1.1 over ICMP."
    };
    EmptyState::new("No targets yet").description(hint).view(p)
}

/// Empty state for a filter that hides every target.
fn no_matches<'a>(p: Palette) -> Element<'a, Message> {
    EmptyState::new("No matches")
        .description("No target matches the filter.")
        .view(p)
}

/// Empty state shared by every tab when the service does not offer reachability.
fn needs_service<'a>(p: Palette, feature: &str, reason: &str) -> Element<'a, Message> {
    EmptyState::new(crate::copy::service_needed(feature))
        .description(reason.to_owned())
        .view(p)
}

/// Target picker shared by the path and history tabs.
fn target_picker<'a>(state: &'a State, p: Palette) -> Element<'a, Message> {
    let selected = state
        .selected
        .as_ref()
        .and_then(|id| state.target_choices.iter().find(|c| &c.id == id))
        .cloned();
    let picker = dropdown(
        p,
        state.target_choices.as_slice(),
        selected,
        |choice: TargetChoice| Message::SelectChoice(choice),
    )
    .placeholder("Select a target")
    .text_size(13)
    .padding([6, 10])
    .width(Length::Fixed(260.0));
    row![text("Target").size(13).color(p.text_secondary), picker]
        .spacing(8)
        .align_y(Alignment::Center)
        .into()
}
