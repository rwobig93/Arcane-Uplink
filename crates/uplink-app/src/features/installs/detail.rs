//! The timeline detail dialog: everything the agent captured about one install or reliability
//! record.

use iced::widget::{column, container, row, space, text};
use iced::{Alignment, Background, Border, Element, Font, Length};
use time::UtcOffset;
use uplink_proto::installs::{InstallEvent, InstallEventKind, InstallScope, ReliabilityEvent};

use super::lib::precision::precision_display;
use super::lib::reliability_labels::{
    reliability_kind_hint, reliability_kind_label, reliability_kind_next_steps,
};
use super::lib::reliability_lookup::{event_viewer_path, is_journal_record, journalctl_command};
use super::lib::size::size_cell;
use super::lib::source_labels::source_label;
use super::lib::timeline::{event_kind_label, version_diff_for};
use super::Message;
use crate::format::time::{format_absolute, format_absolute_at};
use crate::kit::badge::{Badge, Tone};
use crate::kit::field_list::{FieldList, COLUMN_GAP, LABEL_WIDTH};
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
        match self {
            Self::Install(event) => non_empty(install_fields(event)),
            Self::Reliability(event) => reliability_sections(event).rows(),
        }
    }

    /// The path of the executable a record points at, when there is one.
    pub fn exe_path(&self) -> Option<&str> {
        match self {
            Self::Reliability(event) => event.exe_path.as_deref().filter(|p| !p.is_empty()),
            Self::Install(_) => None,
        }
    }

    /// Plain text with every label and value, for pasting into a bug report.
    pub fn copy_text(&self) -> String {
        let ms = u64::try_from(self.ts_unix_ms()).unwrap_or(0);
        let mut lines = vec![
            self.title(),
            format!("Time: {} UTC", format_absolute_at(ms, UtcOffset::UTC)),
        ];
        if let Self::Reliability(event) = self {
            lines.insert(1, format!("Kind: {}", reliability_kind_label(event.kind)));
        }
        lines.extend(self.fields().into_iter().map(|(l, v)| format!("{l}: {v}")));
        if let Self::Reliability(event) = self {
            if let Some(command) = reliability_sections(event).command {
                lines.push(format!("Journal command: {command}"));
            }
        }
        lines.join("\n")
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

fn non_empty(rows: Vec<(String, String)>) -> Vec<(String, String)> {
    rows.into_iter().filter(|(_, v)| !v.is_empty()).collect()
}

/// A reliability record laid out as the dialog sections. Optional facts that are missing leave no
/// row behind.
#[derive(Debug, Clone, PartialEq)]
pub struct ReliabilitySections {
    pub hint: &'static str,
    pub summary: Vec<(String, String)>,
    pub technical: Vec<(String, String)>,
    pub lookup: Vec<(String, String)>,
    /// A ready-to-run `journalctl` command, for journal records.
    pub command: Option<String>,
}

impl ReliabilitySections {
    /// Every row in display order.
    pub fn rows(&self) -> Vec<(String, String)> {
        [&self.summary, &self.technical, &self.lookup]
            .into_iter()
            .flatten()
            .cloned()
            .collect()
    }
}

pub fn reliability_sections(event: &ReliabilityEvent) -> ReliabilitySections {
    let repeated = event
        .details
        .get("Occurrences")
        .and_then(|n| n.trim().parse::<u64>().ok())
        .filter(|n| *n > 1)
        .map(|n| format!("{n} times"))
        .unwrap_or_default();
    let summary = non_empty(vec![
        pair("Application", event.app_name.clone()),
        pair("Version", event.app_version.clone().unwrap_or_default()),
        pair("Source", event.provider.clone()),
        pair("Repeated", repeated),
        pair("Message", event.message.clone().unwrap_or_default()),
    ]);

    let mut technical = vec![pair("Record id", event.source_record_id.to_string())];
    technical.extend(event.details.iter().map(|(k, v)| (k.clone(), v.clone())));

    let journal = is_journal_record(event);
    let lookup = non_empty(vec![
        pair(
            "Event Viewer",
            if journal {
                String::new()
            } else {
                event_viewer_path(event)
            },
        ),
        pair("Executable", event.exe_path.clone().unwrap_or_default()),
        pair(
            "Next steps",
            reliability_kind_next_steps(event.kind)
                .unwrap_or_default()
                .to_owned(),
        ),
    ]);
    ReliabilitySections {
        hint: reliability_kind_hint(event.kind),
        summary,
        technical: non_empty(technical),
        lookup,
        command: journal.then(|| journalctl_command(event)),
    }
}

/// The dialog layered over `base`. `path_available` says whether the record's executable folder
/// can be opened.
pub fn view<'a>(
    base: Element<'a, Message>,
    detail: &Detail,
    path_available: bool,
    p: Palette,
) -> Element<'a, Message> {
    let mut body = column![header(detail, p)].spacing(12);
    match detail {
        Detail::Install(_) => {
            body =
                body.push(Section::new("Details", FieldList::new(detail.fields()).view(p)).view(p));
        }
        Detail::Reliability(event) => {
            let sections = reliability_sections(event);
            body = body
                .push(
                    Section::new("What happened", text(sections.hint).size(13).color(p.text))
                        .view(p),
                )
                .push(
                    Section::new("Summary", FieldList::new(sections.summary.clone()).view(p))
                        .view(p),
                )
                .push(
                    Section::new(
                        "Technical details",
                        FieldList::new(sections.technical.clone()).view(p),
                    )
                    .view(p),
                )
                .push(
                    Section::new(
                        "Where to look next",
                        lookup(&sections, detail, path_available, p),
                    )
                    .view(p),
                );
        }
    }

    Modal::new(base, modal::body(p, body), Message::CloseDetail)
        .title(detail.title())
        .size(ModalSize::Standard)
        .footer(footer(p))
        .view(p)
}

fn lookup<'a>(
    sections: &ReliabilitySections,
    detail: &Detail,
    path_available: bool,
    p: Palette,
) -> Element<'a, Message> {
    let mut list = column![FieldList::new(sections.lookup.clone()).view(p)].spacing(8);
    if let Some(command) = &sections.command {
        let copy = focus_button(p, text("Copy").size(12))
            .padding([5, 12])
            .style(p.button(ButtonKind::Ghost))
            .on_press(Message::CopyCommand);
        list = list.push(
            row![
                container(
                    text(command.clone())
                        .font(Font::MONOSPACE)
                        .size(13)
                        .color(p.text)
                )
                .padding([6, 10])
                .width(Length::Fill)
                .style(move |_| container::Style {
                    background: Some(Background::Color(p.panel)),
                    border: Border {
                        color: p.border,
                        width: 1.0,
                        radius: 6.0.into(),
                    },
                    ..container::Style::default()
                }),
                copy,
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        );
    }
    if detail.exe_path().is_some() {
        let open = focus_button(p, text("Open directory").size(13))
            .padding([5, 12])
            .style(p.button(ButtonKind::Primary))
            .on_press_maybe(path_available.then_some(Message::OpenExeFolder));
        let open: Element<'a, Message> = if path_available {
            open.into()
        } else {
            Tooltip::new(open, "The path no longer exists on this computer.").view(p)
        };
        list = list
            .push(row![space().width(LABEL_WIDTH + COLUMN_GAP), open].align_y(Alignment::Center));
    }
    list.into()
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
        focus_button(p, text("Copy details").size(13))
            .padding([6, 12])
            .style(p.button(ButtonKind::Ghost))
            .on_press(Message::CopyDetails),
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

    fn crash_with_details() -> ReliabilityEvent {
        let mut crash = reliability(1_700_000_000_000);
        crash.exe_path = Some("C:\\Apps\\widget.exe".into());
        crash.details = BTreeMap::from([
            ("Exception code".into(), "0xc0000005".into()),
            ("Faulting module".into(), "ntdll.dll".into()),
            ("Report id".into(), "r-1".into()),
        ]);
        crash
    }

    #[test]
    fn every_detail_key_is_a_technical_row() {
        let crash = crash_with_details();
        let sections = reliability_sections(&crash);
        for (key, value) in &crash.details {
            assert!(sections.technical.contains(&(key.clone(), value.clone())));
        }
        assert_eq!(
            sections.technical.first(),
            Some(&("Record id".to_owned(), "1".to_owned()))
        );
    }

    #[test]
    fn missing_optional_fields_leave_no_rows() {
        let sections = reliability_sections(&reliability(0));
        let labels: Vec<_> = sections.rows().into_iter().map(|(l, _)| l).collect();
        for absent in ["Version", "Message", "Executable", "Repeated", "Next steps"] {
            assert!(!labels.iter().any(|l| l == absent), "{absent}");
        }
        assert!(sections.rows().iter().all(|(_, v)| !v.is_empty()));
    }

    #[test]
    fn occurrences_become_a_repeated_summary_row() {
        let mut crash = reliability(0);
        assert!(!reliability_sections(&crash)
            .summary
            .iter()
            .any(|(l, _)| l == "Repeated"));
        crash.details.insert("Occurrences".into(), "5".into());
        assert!(reliability_sections(&crash)
            .summary
            .contains(&("Repeated".into(), "5 times".into())));
    }

    #[test]
    fn copy_text_has_every_key_and_value_in_stable_order() {
        let crash = crash_with_details();
        let text = Detail::Reliability(crash.clone()).copy_text();
        assert_eq!(text, Detail::Reliability(crash.clone()).copy_text());
        let mut at = 0;
        for (key, value) in &crash.details {
            let line = format!("{key}: {value}");
            let found = text[at..].find(&line).expect(&line);
            at += found + line.len();
        }
        assert!(text.contains("Kind: Crash"));
        assert!(text.contains("Event Viewer > Windows Logs > Application"));
    }

    #[test]
    fn journal_records_carry_a_command_and_no_event_viewer_row() {
        let mut crash = reliability(0);
        crash.provider = "systemd-coredump".into();
        let sections = reliability_sections(&crash);
        assert!(sections.command.is_some());
        assert!(!sections.rows().iter().any(|(l, _)| l == "Event Viewer"));
        assert!(Detail::Reliability(crash)
            .copy_text()
            .contains("Journal command: journalctl"));
    }

    #[test]
    fn hardware_kinds_list_next_steps() {
        let mut event = reliability(0);
        event.kind = uplink_proto::installs::ReliabilityKind::DiskError;
        let sections = reliability_sections(&event);
        assert!(sections.lookup.iter().any(|(l, _)| l == "Next steps"));
    }

    #[test]
    fn the_dialog_builds_for_every_record_kind() {
        let p = Palette::default();
        let base = || -> Element<'static, Message> { text("page").into() };
        for detail in [
            Detail::Install(event(InstallEventKind::Installed, 0)),
            Detail::Reliability(reliability(0)),
        ] {
            let _ = view(base(), &detail, true, p);
            for window in [360.0, 1920.0] {
                let width = ModalSize::Standard.width_for(window);
                let (min, max) = ModalSize::Standard.bounds();
                assert!((min..=max).contains(&width));
            }
        }
    }
}
