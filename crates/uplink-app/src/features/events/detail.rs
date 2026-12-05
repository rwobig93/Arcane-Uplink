//! The event detail dialog: everything the service captured about one event.

use iced::widget::{column, row, space, text};
use iced::{Alignment, Element, Length};
use time::UtcOffset;
use uplink_proto::events::EventRecord;

use super::fields;
use super::lib::{is_unread, route_for};
use super::view::criticality_tone;
use super::Message;
use crate::copy::{event_kind_label, CriticalityLabels};
use crate::format::time::{format_absolute, format_absolute_at};
use crate::kit::badge::Badge;
use crate::kit::focus_button::focus_button;
use crate::kit::modal::{self, Modal, ModalSize};
use crate::kit::tooltip::Tooltip;
use crate::shell::routing;
use crate::theme::{ButtonKind, Palette};

const LABEL_WIDTH: f32 = 150.0;

/// Which event the dialog shows, and what was learned about its path when it opened.
///
/// The opened record is kept so a reload that drops the row (for example under
/// "Unread only" once the event is read) does not close the dialog.
#[derive(Debug, Clone, PartialEq)]
pub struct Detail {
    pub id: i64,
    pub record: EventRecord,
    pub path_available: bool,
}

impl Detail {
    pub fn new(record: EventRecord) -> Self {
        Self {
            id: record.id,
            record,
            path_available: false,
        }
    }
}

/// The dialog layered over `base`.
pub fn view<'a>(
    base: Element<'a, Message>,
    record: &'a EventRecord,
    detail: &Detail,
    p: Palette,
) -> Element<'a, Message> {
    let mut body = column![header(record, p)].spacing(12);
    body = body.push(text(&record.summary).size(14).color(p.text));
    if let Some(details) = record.details.as_deref().filter(|d| !d.trim().is_empty()) {
        body = body.push(text(details.trim()).size(13).color(p.text_secondary));
    }
    let rows = fields::rows(record);
    if !rows.is_empty() {
        let mut table = column![].spacing(6);
        for entry in rows {
            table = table.push(field_row(entry.label, entry.value, p));
        }
        body = body.push(table);
    }
    if let Some(path) = &record.path {
        body = body.push(path_row(path, detail.path_available, p));
    }

    Modal::new(base, modal::body(p, body), Message::CloseDetail)
        .title(record.title.clone())
        .size(ModalSize::Standard)
        .footer(footer(record, p))
        .view(p)
}

fn header<'a>(record: &'a EventRecord, p: Palette) -> Element<'a, Message> {
    let ms = u64::try_from(record.ts_unix_ms).unwrap_or(0);
    let when = Tooltip::new(
        text(format_absolute(ms)).size(12).color(p.text_muted),
        format_absolute_at(ms, UtcOffset::UTC),
    )
    .view(p);
    let read_state = if is_unread(record) { "Unread" } else { "Read" };
    row![
        Badge::new(event_kind_label(&record.kind)).view(p),
        Badge::new(CriticalityLabels::name(record.criticality))
            .tone(criticality_tone(record.criticality))
            .view(p),
        when,
        text(read_state).size(12).color(p.text_muted),
    ]
    .spacing(10)
    .align_y(Alignment::Center)
    .into()
}

fn field_row<'a>(label: String, value: String, p: Palette) -> Element<'a, Message> {
    row![
        text(label)
            .size(13)
            .color(p.text_secondary)
            .width(LABEL_WIDTH),
        text(value).size(13).color(p.text).width(Length::Fill),
    ]
    .spacing(12)
    .into()
}

fn path_row<'a>(path: &'a str, available: bool, p: Palette) -> Element<'a, Message> {
    let open = focus_button(p, text("Open directory").size(13))
        .padding([5, 12])
        .style(p.button(ButtonKind::Primary))
        .on_press_maybe(available.then_some(Message::OpenDirectory));
    let open: Element<'a, Message> = if available {
        open.into()
    } else {
        Tooltip::new(open, "The path no longer exists on this computer.").view(p)
    };
    let copy = focus_button(p, text("Copy path").size(13))
        .padding([5, 12])
        .style(p.button(ButtonKind::Ghost))
        .on_press(Message::CopyPath);
    column![
        field_row("Path".into(), path.to_owned(), p),
        row![space().width(LABEL_WIDTH + 12.0), open, copy]
            .spacing(8)
            .align_y(Alignment::Center),
    ]
    .spacing(8)
    .into()
}

fn footer<'a>(record: &'a EventRecord, p: Palette) -> Element<'a, Message> {
    let mut actions = row![focus_button(p, text("Copy all").size(13))
        .padding([6, 12])
        .style(p.button(ButtonKind::Ghost))
        .on_press(Message::CopyAll)]
    .spacing(8)
    .align_y(Alignment::Center);
    actions = actions.push(space().width(Length::Fill));
    if let Some(route) = record.source_ref.as_ref().and_then(route_for) {
        actions = actions.push(
            focus_button(p, text(format!("Go to {}", routing::label(route))).size(13))
                .padding([6, 12])
                .style(p.button(ButtonKind::Ghost))
                .on_press(Message::GoTo(route)),
        );
    }
    actions
        .push(
            focus_button(p, text("Close").size(13))
                .padding([6, 14])
                .style(p.button(ButtonKind::Primary))
                .on_press(Message::CloseDetail),
        )
        .into()
}
