//! Route history dialog: every recorded route change of the selected target, newest first, with
//! the previous and new path side by side hop by hop.

use iced::widget::{column, container, row, space, text};
use iced::{Alignment, Element, Length};

use super::super::hop_format::label_detail;
use super::super::model::incident_events::PathChange;
use super::super::model::path_history::{HopEntry, HopPair};
use super::super::{Loadable, Message, State};
use crate::kit::badge::{Badge, Tone};
use crate::kit::collapsible::Collapsible;
use crate::kit::empty_state::EmptyState;
use crate::kit::form::muted_text;
use crate::kit::last_updated::format_absolute;
use crate::kit::modal::{self, Modal, ModalSize};
use crate::kit::pager;
use crate::kit::tooltip::Tooltip;
use crate::theme::Palette;

const TTL_WIDTH: f32 = 36.0;
const MARKER_WIDTH: f32 = 84.0;
/// Host names longer than this are cut; the tooltip carries the full name.
const HOST_CHARS: usize = 34;

/// The dialog over `page`; the caller only asks while the dialog is open.
pub fn dialog<'a>(
    state: &'a State,
    p: Palette,
    page: Element<'a, Message>,
) -> Element<'a, Message> {
    let history = &state.path_history;
    let body: Element<'a, Message> = match history.changes() {
        Loadable::Idle | Loadable::Loading => EmptyState::new("Loading route history...").view(p),
        Loadable::Unavailable(reason) => super::needs_service(p, "Route history", reason),
        Loadable::Failed(message) => EmptyState::new("Could not load route history")
            .description(message.clone())
            .view(p),
        Loadable::Ready(changes) if changes.is_empty() => {
            EmptyState::new("No route changes recorded")
                .description("A change appears here when the route to this target changes.")
                .view(p)
        }
        Loadable::Ready(_) => modal::body(
            p,
            column(
                history
                    .page()
                    .iter()
                    .map(|change| entry(change, history.is_expanded(change.ts_unix_ms), p)),
            )
            .spacing(12),
        ),
    };
    let footer = pager::view(history.pager(), p)
        .on_page(Message::PathHistoryPage)
        .bare()
        .always_show(history.changes().ready().is_some_and(|c| !c.is_empty()));
    let title = state.selected_target().map_or_else(
        || "Route history".to_owned(),
        |t| format!("Route history - {}", t.target.name),
    );
    Modal::new(page, body, Message::ClosePathHistory)
        .title(title)
        .footer(Element::from(footer))
        .size(ModalSize::Wide)
        .anchored(true)
        .view(p)
}

fn entry<'a>(change: &PathChange, open: bool, p: Palette) -> Element<'a, Message> {
    let summary = change.summary();
    let mut note = format!(
        "{} hops to {} hops",
        summary.before_hops, summary.after_hops
    );
    if let Some(ttl) = summary.first_differing_ttl {
        note.push_str(&format!(", first change at hop {ttl}"));
    }
    let at = format_absolute(u64::try_from(change.ts_unix_ms).unwrap_or(0));

    let header = row![text(at).size(14).color(p.text), muted_text(p, note)]
        .spacing(12)
        .align_y(Alignment::Center);
    let ts = change.ts_unix_ms;
    // The open state is transient and per dialog, so the emitted toggle only carries the click.
    Collapsible::new(
        ts.to_string(),
        open,
        header,
        pair_table(change, p).padding(8),
    )
    .view(p, move |_| Message::TogglePathChange(ts))
}

/// The previous and new path of `change`, hop by hop.
pub(super) fn pair_table<'a>(change: &PathChange, p: Palette) -> iced::widget::Column<'a, Message> {
    let heading = row![
        space().width(TTL_WIDTH),
        text("Before")
            .size(12)
            .color(p.text_secondary)
            .width(Length::FillPortion(1)),
        text("After")
            .size(12)
            .color(p.text_secondary)
            .width(Length::FillPortion(1)),
        space().width(MARKER_WIDTH),
    ]
    .spacing(12);
    let hops = column(change.pairs().into_iter().map(|pair| hop_row(pair, p))).spacing(8);
    column![heading, hops].spacing(8)
}

fn hop_row<'a>(pair: HopPair, p: Palette) -> Element<'a, Message> {
    let marker: Element<'a, Message> = if pair.differs {
        Badge::new("Changed").tone(Tone::Warning).view(p)
    } else {
        space().into()
    };
    row![
        text(pair.ttl.to_string())
            .size(13)
            .color(p.text_muted)
            .width(TTL_WIDTH),
        cell(pair.before.as_ref(), p),
        cell(pair.after.as_ref(), p),
        container(marker).width(MARKER_WIDTH),
    ]
    .spacing(12)
    .align_y(Alignment::Start)
    .into()
}

/// One side of a hop: the address (or "no reply"), then the host name and ASN or country when
/// recorded. A hop without a stored label shows the address alone.
fn cell<'a>(entry: Option<&HopEntry>, p: Palette) -> Element<'a, Message> {
    let mut lines = column![].spacing(2).width(Length::FillPortion(1));
    let Some(entry) = entry else {
        return lines.into();
    };
    lines = lines.push(match entry.address {
        Some(address) => text(address.to_string()).size(13).color(p.text),
        None => text("no reply").size(13).color(p.text_muted),
    });
    if let Some(label) = &entry.label {
        if let Some(host) = label.rdns.as_deref() {
            lines = lines.push(
                Tooltip::new(
                    text(truncated(host, HOST_CHARS))
                        .size(12)
                        .color(p.text_secondary),
                    host.to_owned(),
                )
                .view(p),
            );
        }
        if let Some(detail) = label_detail(label) {
            lines = lines.push(text(detail).size(12).color(p.text_muted));
        }
    }
    lines.into()
}

fn truncated(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let kept: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{kept}\u{2026}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_host_names_are_cut_with_an_ellipsis_and_short_ones_kept() {
        assert_eq!(truncated("edge.example.net", 34), "edge.example.net");
        let cut = truncated(&"a".repeat(50), 10);
        assert_eq!(cut.chars().count(), 10);
        assert!(cut.ends_with('\u{2026}'));
    }
}
