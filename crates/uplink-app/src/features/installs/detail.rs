//! The timeline detail dialog: everything the agent captured about one install or reliability
//! record.

use iced::widget::{column, row, space, text};
use iced::{Alignment, Element, Length};
use time::UtcOffset;
use uplink_proto::installs::{InstallEvent, InstallEventKind, InstallScope, ReliabilityEvent};

use super::lib::precision::precision_display;
use super::lib::reliability_labels::reliability_kind_label;
use super::lib::size::size_cell;
use super::lib::source_labels::source_label;
use super::lib::timeline::{event_kind_label, version_diff_for};
use super::Message;
use crate::format::time::{format_absolute, format_absolute_at};
use crate::kit::badge::{Badge, Tone};
use crate::kit::field_list::FieldList;
use crate::kit::focus_button::focus_button;
use crate::kit::modal::{self, Modal, ModalSize};
use crate::kit::panel::Section;
use crate::kit::tooltip::Tooltip;
use crate::theme::{ButtonKind, Palette};

/// The record the dialog shows. Owned, so a reload that replaces the list neither closes nor
/// changes the open dialog.
#[derive(Debug, Clone, PartialEq)]
pub enum Detail {
    Install(InstallEvent),
    Reliability(ReliabilityEvent),
}

impl Detail {
    fn title(&self) -> String {
        match self {
            Self::Install(event) => event.package.name.clone(),
            Self::Reliability(event) => event.app_name.clone(),
        }
    }

    fn ts_unix_ms(&self) -> i64 {
        match self {
            Self::Install(event) => event.ts_unix_ms,
            Self::Reliability(event) => event.ts_unix_ms,
        }
    }

    /// Label and value pairs in display order; empty values are left out.
    pub fn fields(&self) -> Vec<(String, String)> {
        let rows = match self {
            Self::Install(event) => install_fields(event),
            Self::Reliability(event) => reliability_fields(event),
        };
        rows.into_iter().filter(|(_, v)| !v.is_empty()).collect()
    }

    fn badges(&self) -> Vec<(String, Tone)> {
        match self {
            Self::Install(event) => {
                let precision = precision_display(event.precision);
                vec![
                    (event_kind_label(&event.kind).to_owned(), Tone::Neutral),
                    (precision.label.to_owned(), precision.tone),
                    (
                        source_label(&event.package.source).to_owned(),
                        Tone::Neutral,
                    ),
                ]
            }
            Self::Reliability(event) => {
                vec![(reliability_kind_label(event.kind).to_owned(), Tone::Danger)]
            }
        }
    }
}

fn pair(label: &str, value: impl Into<String>) -> (String, String) {
    (label.to_owned(), value.into())
}

fn install_fields(event: &InstallEvent) -> Vec<(String, String)> {
    let package = &event.package;
    let version = match version_diff_for(event) {
        Some(diff) => format!("{} -> {}", diff.from, diff.to),
        None => package.version.clone().unwrap_or_default(),
    };
    let scope = match &package.scope {
        InstallScope::System => "System".to_owned(),
        InstallScope::User { user } => format!("User: {user}"),
    };
    let reason = match &event.kind {
        InstallEventKind::Failed { reason } => reason.clone(),
        _ => String::new(),
    };
    let size = if package.size_bytes.is_some() {
        size_cell(package)
    } else {
        String::new()
    };
    vec![
        pair("Package", package.name.clone()),
        pair("Version", version),
        pair("Publisher", package.publisher.clone().unwrap_or_default()),
        pair("Source", source_label(&package.source)),
        pair("Detected by", source_label(&event.detected_by)),
        pair("Scope", scope),
        pair(
            "Install location",
            package.install_location.clone().unwrap_or_default(),
        ),
        pair("Size", size),
        pair("Failure reason", reason),
        pair("Package key", package.key.0.clone()),
    ]
}

fn reliability_fields(event: &ReliabilityEvent) -> Vec<(String, String)> {
    let mut rows = vec![
        pair("Application", event.app_name.clone()),
        pair("Version", event.app_version.clone().unwrap_or_default()),
        pair("Executable", event.exe_path.clone().unwrap_or_default()),
        pair("Provider", event.provider.clone()),
        pair("Record id", event.source_record_id.to_string()),
        pair("Message", event.message.clone().unwrap_or_default()),
    ];
    rows.extend(event.details.iter().map(|(k, v)| (k.clone(), v.clone())));
    rows
}

/// The dialog layered over `base`.
pub fn view<'a>(base: Element<'a, Message>, detail: &Detail, p: Palette) -> Element<'a, Message> {
    let fields = FieldList::new(detail.fields());
    let body = column![
        header(detail, p),
        Section::new("Details", fields.view(p)).view(p)
    ]
    .spacing(12);

    Modal::new(base, modal::body(p, body), Message::CloseDetail)
        .title(detail.title())
        .size(ModalSize::Standard)
        .footer(footer(p))
        .view(p)
}

fn header<'a>(detail: &Detail, p: Palette) -> Element<'a, Message> {
    let ms = u64::try_from(detail.ts_unix_ms()).unwrap_or(0);
    let when = Tooltip::new(
        text(format_absolute(ms)).size(12).color(p.text_muted),
        format_absolute_at(ms, UtcOffset::UTC),
    )
    .view(p);
    let mut line = row![].spacing(10).align_y(Alignment::Center);
    for (label, tone) in detail.badges() {
        line = line.push(Badge::new(label).tone(tone).view(p));
    }
    line.push(when).into()
}

fn footer<'a>(p: Palette) -> Element<'a, Message> {
    row![
        space().width(Length::Fill),
        focus_button(p, text("Close").size(13))
            .padding([6, 14])
            .style(p.button(ButtonKind::Primary))
            .on_press(Message::CloseDetail),
    ]
    .align_y(Alignment::Center)
    .into()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::features::installs::lib::fixtures::{event, package, reliability};
    use uplink_proto::installs::PackageRecord;

    fn value(detail: &Detail, label: &str) -> Option<String> {
        detail
            .fields()
            .into_iter()
            .find(|(l, _)| l == label)
            .map(|(_, v)| v)
    }

    #[test]
    fn an_update_shows_the_version_change() {
        let mut e = event(
            InstallEventKind::Updated {
                from_version: Some("1.0".into()),
            },
            0,
        );
        e.package = PackageRecord {
            version: Some("2.0".into()),
            ..package("Widget")
        };
        assert_eq!(
            value(&Detail::Install(e), "Version").as_deref(),
            Some("1.0 -> 2.0")
        );
    }

    #[test]
    fn a_failure_shows_its_reason_and_other_kinds_do_not() {
        let failed = event(
            InstallEventKind::Failed {
                reason: "Error 1603".into(),
            },
            0,
        );
        assert_eq!(
            value(&Detail::Install(failed), "Failure reason").as_deref(),
            Some("Error 1603")
        );
        let installed = event(InstallEventKind::Installed, 0);
        assert_eq!(value(&Detail::Install(installed), "Failure reason"), None);
    }

    #[test]
    fn a_plain_install_shows_package_facts() {
        let detail = Detail::Install(event(InstallEventKind::Installed, 0));
        assert_eq!(value(&detail, "Version").as_deref(), Some("1.0.0"));
        assert_eq!(value(&detail, "Publisher").as_deref(), Some("Acme"));
        assert_eq!(value(&detail, "Scope").as_deref(), Some("System"));
        assert_eq!(value(&detail, "Package key").as_deref(), Some("Widget"));
    }

    #[test]
    fn a_reliability_record_lists_its_fields_and_troubleshooting_details() {
        let mut crash = reliability(0);
        crash.message = Some("boom".into());
        crash.details = BTreeMap::from([("Exception code".into(), "0xc0000005".into())]);
        let detail = Detail::Reliability(crash);
        assert_eq!(value(&detail, "Application").as_deref(), Some("Widget"));
        assert_eq!(value(&detail, "Message").as_deref(), Some("boom"));
        assert_eq!(
            value(&detail, "Exception code").as_deref(),
            Some("0xc0000005")
        );
        assert_eq!(value(&detail, "Executable"), None);
    }

    #[test]
    fn the_dialog_builds_for_every_record_kind() {
        let p = Palette::default();
        let base = || -> Element<'static, Message> { text("page").into() };
        for detail in [
            Detail::Install(event(InstallEventKind::Installed, 0)),
            Detail::Reliability(reliability(0)),
        ] {
            let _ = view(base(), &detail, p);
            for window in [360.0, 1920.0] {
                let width = ModalSize::Standard.width_for(window);
                let (min, max) = ModalSize::Standard.bounds();
                assert!((min..=max).contains(&width));
            }
        }
    }
}
