//! The event detail dialog: everything the service captured about one event.

use iced::widget::{column, row, space, text};
use iced::{Alignment, Element, Length};
use time::UtcOffset;
use uplink_proto::events::{field, AppExclusion, EventKind, EventRecord};

use super::fields;
use super::lib::{is_unread, route_for};
use super::view::criticality_tone;
use super::Message;
use crate::copy::{event_kind_label, CriticalityLabels};
use crate::format::time::{format_absolute, format_absolute_at};
use crate::kit::badge::Badge;
use crate::kit::field_list::{field_row, FieldList, COLUMN_GAP, LABEL_WIDTH};
use crate::kit::focus_button::focus_button;
use crate::kit::modal::{self, Modal, ModalSize};
use crate::kit::panel::Section;
use crate::kit::tooltip::Tooltip;
use crate::shell::routing;
use crate::theme::{ButtonKind, Palette};

/// Which event the dialog shows, and what was learned about its path when it opened.
///
/// The opened record is kept so a reload that drops the row (for example under
/// "Unread only" once the event is read) does not close the dialog.
#[derive(Debug, Clone, PartialEq)]
pub struct Detail {
    pub id: i64,
    pub record: EventRecord,
    pub path_available: bool,
    pub exclusion: ExclusionState,
}

impl Detail {
    pub fn new(record: EventRecord) -> Self {
        Self {
            id: record.id,
            record,
            path_available: false,
            exclusion: ExclusionState::Unknown,
        }
    }

    /// The exclusion this event can add, if it offers one.
    pub fn target(&self) -> Option<ExclusionTarget> {
        ExclusionTarget::from_record(&self.record)
    }
}

/// Whether the app of the open event is excluded from its kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExclusionState {
    /// The settings have not been read yet.
    Unknown,
    Available,
    Excluded,
    Saving,
    /// The settings could not be read; the action is not offered.
    Unavailable,
}

/// The app an event is about, and the kind whose events it can be excluded from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExclusionTarget {
    pub kind: EventKind,
    pub entry: AppExclusion,
}

impl ExclusionTarget {
    /// `None` unless the kind supports exclusions and the record names an app that may be excluded.
    pub fn from_record(record: &EventRecord) -> Option<Self> {
        if !record.kind.supports_exclusions() {
            return None;
        }
        let value = |key: &str| {
            record
                .fields
                .iter()
                .find(|entry| entry.key == key)
                .map(|entry| entry.value.trim())
                .filter(|value| !value.is_empty())
        };
        let id = value(field::APP_ID)?;
        let exe_path = value(field::EXE_PATH).map(str::to_owned);
        let label = value(field::APP_NAME)
            .map(str::to_owned)
            .or_else(|| exe_path.as_deref().and_then(file_name))
            .unwrap_or_else(|| id.to_owned());
        let entry = AppExclusion::new(id, label, exe_path);
        entry.problem().is_none().then(|| Self {
            kind: record.kind.clone(),
            entry,
        })
    }

    pub fn label(&self) -> &str {
        &self.entry.label
    }
}

/// The last component of a Windows or Unix path.
fn file_name(path: &str) -> Option<String> {
    path.rsplit(['\\', '/'])
        .next()
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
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
        body =
            body.push(Section::new("Details", text(details.trim()).size(13).color(p.text)).view(p));
    }
    let rows = fields::rows(record);
    if !rows.is_empty() {
        let list = FieldList::new(rows.into_iter().map(|entry| (entry.label, entry.value)));
        body = body.push(Section::new("Fields", list.view(p)).view(p));
    }
    if let Some(path) = &record.path {
        body =
            body.push(Section::new("Location", path_row(path, detail.path_available, p)).view(p));
    }

    Modal::new(base, modal::body(p, body), Message::CloseDetail)
        .title(record.title.clone())
        .size(ModalSize::Standard)
        .footer(footer(record, detail, p))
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
        field_row("Path", path, p),
        row![space().width(LABEL_WIDTH + COLUMN_GAP), open, copy]
            .spacing(8)
            .align_y(Alignment::Center),
    ]
    .spacing(8)
    .into()
}

fn exclude_button<'a>(
    target: &ExclusionTarget,
    state: ExclusionState,
    p: Palette,
) -> Option<Element<'a, Message>> {
    let (label, press, tip) = match state {
        ExclusionState::Unknown | ExclusionState::Unavailable => return None,
        ExclusionState::Available => (
            "Exclude this app",
            Some(Message::ExcludeApp),
            format!(
                "Stop recording {} events from {}. You can remove it on the Event types page.",
                event_kind_label(&target.kind),
                target.label()
            ),
        ),
        ExclusionState::Saving => ("Exclude this app", None, "Saving the exclusion.".to_owned()),
        ExclusionState::Excluded => (
            "App excluded",
            None,
            format!(
                "{} is excluded. You can remove it on the Event types page.",
                target.label()
            ),
        ),
    };
    let button = focus_button(p, text(label).size(13))
        .padding([6, 12])
        .style(p.button(ButtonKind::Ghost))
        .on_press_maybe(press);
    Some(Tooltip::new(button, tip).view(p))
}

fn footer<'a>(record: &'a EventRecord, detail: &Detail, p: Palette) -> Element<'a, Message> {
    let mut actions = row![focus_button(p, text("Copy all").size(13))
        .padding([6, 12])
        .style(p.button(ButtonKind::Ghost))
        .on_press(Message::CopyAll)]
    .spacing(8)
    .align_y(Alignment::Center);
    actions = actions.push(space().width(Length::Fill));
    if let Some(button) = detail
        .target()
        .and_then(|target| exclude_button(&target, detail.exclusion, p))
    {
        actions = actions.push(button);
    }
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

#[cfg(test)]
mod tests {
    use uplink_proto::events::{Criticality, EventField};

    use super::*;

    fn throughput(fields: &[(&str, &str)]) -> EventRecord {
        EventRecord {
            id: 1,
            ts_unix_ms: 1_700_000_000_000,
            kind: EventKind::NetworkThroughput,
            criticality: Criticality::Event,
            title: "High network throughput".into(),
            summary: "Curl at 560.0 Mbps".into(),
            details: None,
            source_ref: None,
            dedup_key: None,
            read: false,
            fields: fields
                .iter()
                .map(|(key, value)| EventField::new(*key, *value))
                .collect(),
            path: None,
        }
    }

    fn label(fields: &[(&str, &str)]) -> Option<String> {
        ExclusionTarget::from_record(&throughput(fields)).map(|t| t.entry.label)
    }

    #[test]
    fn the_label_falls_back_from_name_to_file_name_to_id() {
        let named = [
            (field::APP_ID, "app-1"),
            (field::APP_NAME, "Curl"),
            (field::EXE_PATH, r"C:\tools\curl.exe"),
        ];
        assert_eq!(label(&named).as_deref(), Some("Curl"));
        assert_eq!(label(&named[..1]).as_deref(), Some("app-1"));
        let windows = [
            (field::APP_ID, "app-1"),
            (field::EXE_PATH, r"C:\tools\curl.exe"),
        ];
        assert_eq!(label(&windows).as_deref(), Some("curl.exe"));
        let unix = [(field::APP_ID, "app-1"), (field::EXE_PATH, "/usr/bin/curl")];
        assert_eq!(label(&unix).as_deref(), Some("curl"));
        let target = ExclusionTarget::from_record(&throughput(&unix)).unwrap();
        assert_eq!(target.entry.exe_path.as_deref(), Some("/usr/bin/curl"));
    }

    #[test]
    fn only_a_known_app_of_a_supporting_kind_is_a_target() {
        assert_eq!(label(&[]), None);
        assert_eq!(label(&[(field::APP_ID, "  ")]), None);
        let unknown = uplink_core::identity::UNKNOWN_PROCESS_ID;
        assert_eq!(label(&[(field::APP_ID, unknown)]), None);
        let mut record = throughput(&[(field::APP_ID, "app-1")]);
        record.kind = EventKind::InstallAdded;
        assert_eq!(ExclusionTarget::from_record(&record), None);
    }

    #[test]
    fn the_dialog_builds_with_every_exclusion_state() {
        let record = throughput(&[(field::APP_ID, "app-1"), (field::APP_NAME, "Curl")]);
        let other = throughput(&[]);
        for state in [
            ExclusionState::Unknown,
            ExclusionState::Available,
            ExclusionState::Excluded,
            ExclusionState::Saving,
            ExclusionState::Unavailable,
        ] {
            let mut detail = Detail::new(record.clone());
            detail.exclusion = state;
            let p = crate::theme::Palette::default();
            let _ = view(iced::widget::space().into(), &record, &detail, p);
            let shown = exclude_button(&detail.target().unwrap(), state, p).is_some();
            assert_eq!(
                shown,
                !matches!(state, ExclusionState::Unknown | ExclusionState::Unavailable)
            );
        }
        assert!(Detail::new(other).target().is_none());
    }
}
