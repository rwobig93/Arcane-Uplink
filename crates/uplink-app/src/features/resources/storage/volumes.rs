//! The volume overview: one panel per drive or mount with its space, scan
//! state and the actions that start, follow and stop a scan.

use std::collections::HashMap;

use iced::widget::{column, container, row, space, text};
use iced::{Alignment, Element, Length};
use uplink_osops::volumes::{VolumeKind, VolumeState};

use super::model::{
    fast_scan_hint, ScanSlot, StorageModel, VolumeView, NETWORK_WARNING, NOT_CONNECTED,
};
use super::Message;
use crate::format::units::format_size;
use crate::kit::badge::{Badge, Tone};
use crate::kit::bar::BarState;
use crate::kit::checkbox;
use crate::kit::empty_state::EmptyState;
use crate::kit::focus_button::focus_button;
use crate::kit::form::small_button;
use crate::kit::panel::Panel;
use crate::motion::MotionClock;
use crate::theme::{ButtonKind, Palette};

pub fn view<'a>(
    model: &'a StorageModel,
    bars: &'a HashMap<String, BarState>,
    p: Palette,
    clock: &MotionClock,
    now_ms: u64,
) -> Element<'a, Message> {
    if model.volumes.is_empty() {
        return empty(model, p);
    }
    let mut list = column![].spacing(8).width(Length::Fill);
    for view in &model.volumes {
        list = list.push(row_view(
            view,
            model,
            bars.get(view.key()),
            p,
            clock,
            now_ms,
        ));
    }
    if model.hidden_volumes > 0 {
        let noun = if model.hidden_volumes == 1 {
            "volume has"
        } else {
            "volumes have"
        };
        list = list.push(
            text(format!(
                "{} {noun} no drive letter or mount point and cannot be browsed",
                model.hidden_volumes
            ))
            .size(12)
            .color(p.text_muted),
        );
    }
    list.into()
}

fn empty<'a>(model: &StorageModel, p: Palette) -> Element<'a, Message> {
    if !model.listed {
        return EmptyState::new("Looking for drives...").view(p);
    }
    let reason = model
        .list_error
        .clone()
        .unwrap_or_else(|| "Arcane Uplink did not find a drive it can show.".into());
    EmptyState::new("No drives found")
        .description(reason)
        .action_button("Look again", ButtonKind::Ghost, Message::Refresh)
        .view(p)
}

fn row_view<'a>(
    view: &'a VolumeView,
    model: &'a StorageModel,
    bar: Option<&'a BarState>,
    p: Palette,
    clock: &MotionClock,
    now_ms: u64,
) -> Element<'a, Message> {
    let id = view.key().to_string();
    let selected = model.selected.as_deref() == Some(view.key());

    let mut badges = row![Badge::new(view.volume.fs_type.clone()).view(p)].spacing(6);
    match view.volume.kind {
        VolumeKind::Network => badges = badges.push(Badge::new("Network").tone(Tone::Info).view(p)),
        VolumeKind::Removable => {
            badges = badges.push(Badge::new("Removable").tone(Tone::Info).view(p));
        }
        _ => {}
    }
    if view.volume.is_system {
        badges = badges.push(Badge::new("System").tone(Tone::Success).view(p));
    }

    let title_color = if selected { p.accent } else { p.text };
    let heading = row![
        text(view.title()).size(15).color(title_color),
        badges,
        space().width(Length::Fill),
        text(view.scan_label(now_ms)).size(12).color(p.text_secondary),
    ]
    .spacing(10)
    .align_y(Alignment::Center);

    let mut info = column![heading].spacing(6).width(Length::Fill);
    if let Some(bar) = bar {
        info = info.push(bar.view(clock, &p).thickness(8.0));
    }
    info = info.push(
        text(space_line(view))
            .size(12)
            .color(p.text_secondary),
    );
    if view.volume.mount_paths.len() > 1 {
        info = info.push(text(view.mount_summary()).size(12).color(p.text_muted));
    }
    if view.is_network() {
        info = info.push(text(NETWORK_WARNING).size(12).color(p.text_muted));
    }
    match &view.volume.state {
        VolumeState::NotResponding => {
            info = info.push(
                text("Not responding - the drive did not answer in time")
                    .size(12)
                    .color(p.warning),
            );
        }
        VolumeState::Unavailable { reason } => {
            info = info.push(text(reason.clone()).size(12).color(p.warning));
        }
        VolumeState::Ready => {}
    }
    if !view.present {
        info = info.push(text(NOT_CONNECTED).size(12).color(p.warning));
    }

    let open = focus_button(p, info)
        .on_press(Message::Open(id.clone()))
        .padding(4)
        .width(Length::Fill)
        .style(p.button(ButtonKind::Text));
    let content = row![open, actions(view, model, selected, p, id)]
        .spacing(12)
        .align_y(Alignment::Center);
    Panel::new(container(content).width(Length::Fill))
        .padding(10)
        .view(p)
}

fn space_line(view: &VolumeView) -> String {
    format!(
        "{} used of {} - {} free",
        format_size(Some(view.used())),
        format_size(Some(view.volume.total_bytes)),
        format_size(Some(view.volume.free_bytes)),
    )
}

fn actions<'a>(
    view: &'a VolumeView,
    model: &'a StorageModel,
    selected: bool,
    p: Palette,
    id: String,
) -> Element<'a, Message> {
    let mut buttons = row![].spacing(6).align_y(Alignment::Center);
    let mut column = column![].spacing(4).align_x(Alignment::End);
    match &view.slot {
        ScanSlot::AwaitingApproval => {
            // The prompt is Windows' own; answering it is the only way out.
        }
        ScanSlot::Scanning { .. } => {
            buttons = buttons.push(small_button(
                p,
                "Cancel",
                ButtonKind::Ghost,
                Some(Message::Cancel(id.clone())),
            ));
        }
        slot => {
            if matches!(view.volume.state, VolumeState::NotResponding) {
                buttons = buttons.push(small_button(
                    p,
                    "Retry",
                    ButtonKind::Ghost,
                    Some(Message::Refresh),
                ));
            } else {
                let label = if matches!(slot, ScanSlot::Ready(_)) {
                    "Rescan"
                } else {
                    "Scan"
                };
                let kind = if matches!(slot, ScanSlot::Ready(_)) {
                    ButtonKind::Ghost
                } else {
                    ButtonKind::Primary
                };
                buttons = buttons.push(small_button(
                    p,
                    label,
                    kind,
                    view.present.then(|| Message::Scan(id.clone())),
                ));
                if view.eligibility_offers_fast() {
                    let checkbox = checkbox::labelled(&p, "Fast scan", model.fast_scan, |on| {
                        Message::SetFastScan(on)
                    });
                    column = column.push(checkbox);
                }
            }
            if !selected && view.ready().is_some() {
                buttons = buttons.push(small_button(
                    p,
                    "Open",
                    ButtonKind::Ghost,
                    Some(Message::Open(id)),
                ));
            }
        }
    }
    column = column.push(buttons);
    if view.eligibility_offers_fast() && !view.slot.is_busy() {
        if let Some(hint) = fast_scan_hint(&view.eligibility) {
            column = column.push(text(hint).size(11).color(p.text_muted).width(260));
        }
    }
    column.into()
}
