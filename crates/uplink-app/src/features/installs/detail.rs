//! The timeline detail dialog: everything the agent captured about one install or reliability
//! record.

use std::collections::HashMap;

use iced::widget::text::Wrapping;
use iced::widget::{column, container, row, space, text, Row};
use iced::{Alignment, Background, Border, Element, Font, Length};
use time::UtcOffset;
use uplink_host::shell_actions::UrlBuilder;
use uplink_proto::installs::{
    InstallEvent, InstallEventKind, InstallScope, PackageRecord, ReliabilityEvent,
};

use super::detail_cause::CauseSection;
use super::lib::likely_cause::LikelyCause;
use super::lib::package_fields::package_fields;
use super::lib::precision::precision_display;
use super::lib::reliability_actions::{
    display_path, EventViewerAction, ReliabilityActions, PATH_DETAIL_KEYS,
};
use super::lib::reliability_labels::{
    reliability_kind_hint, reliability_kind_label, reliability_kind_next_steps,
};
use super::lib::reliability_lookup::{
    coredumpctl_command, event_viewer_path, is_journal_record, journalctl_command,
};
use super::lib::size::size_cell;
use super::lib::source_labels::source_label;
use super::lib::timeline::{event_kind_label, version_diff_for};
use super::Message;
use crate::format::time::{format_absolute, format_absolute_at};
use crate::kit::badge::{Badge, Tone};
use crate::kit::context_row::ContextRow;
use crate::kit::field_list::{field_row, FieldList, COLUMN_GAP, LABEL_WIDTH};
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
    Package(PackageRecord),
}

impl Detail {
    fn title(&self) -> String {
        match self {
            Self::Install(event) => event.package.name.clone(),
            Self::Reliability(event) => event.app_name.clone(),
            Self::Package(record) => record.name.clone(),
        }
    }

    /// The record time for the header; a package shows only a known last-updated time.
    fn ts_unix_ms(&self) -> Option<i64> {
        match self {
            Self::Install(event) => Some(event.ts_unix_ms),
            Self::Reliability(event) => Some(event.ts_unix_ms),
            Self::Package(record) => record.last_updated_unix_ms.or(record.installed_at_unix_ms),
        }
    }

    /// Label and value pairs in display order; empty values are left out.
    pub fn fields(&self) -> Vec<(String, String)> {
        match self {
            Self::Install(event) => non_empty(install_fields(event)),
            Self::Reliability(event) => reliability_sections(event).rows(),
            Self::Package(record) => package_fields(record),
        }
    }

    fn actions(&self) -> ReliabilityActions {
        match self {
            Self::Reliability(event) => ReliabilityActions::for_event(event),
            Self::Install(_) | Self::Package(_) => ReliabilityActions::default(),
        }
    }

    /// Every file the dialog can show in the file manager; the page checks they exist.
    pub fn file_paths(&self) -> Vec<String> {
        self.actions().paths().map(str::to_owned).collect()
    }

    /// The Event Viewer target of a Windows event log record.
    pub fn event_viewer(&self) -> Option<EventViewerAction> {
        self.actions().event_viewer
    }

    /// The web search for the likely cause, when the record has one.
    pub fn search_query(&self) -> Option<String> {
        match self {
            Self::Reliability(event) => LikelyCause::for_event(event)
                .map(|cause| cause.search.query())
                .filter(|query| !query.is_empty()),
            Self::Install(_) | Self::Package(_) => None,
        }
    }

    /// Plain text with every label and value, for pasting into a bug report.
    pub fn copy_text(&self) -> String {
        let mut lines = vec![self.title()];
        let timed = !matches!(self, Self::Package(_));
        if let Some(ts) = self.ts_unix_ms().filter(|_| timed) {
            let ms = u64::try_from(ts).unwrap_or(0);
            lines.push(format!(
                "Time: {} UTC",
                format_absolute_at(ms, UtcOffset::UTC)
            ));
        }
        if let Self::Reliability(event) = self {
            lines.insert(1, format!("Kind: {}", reliability_kind_label(event.kind)));
        }
        lines.extend(self.fields().into_iter().map(|(l, v)| format!("{l}: {v}")));
        if let Self::Reliability(event) = self {
            let sections = reliability_sections(event);
            if let Some(command) = sections.command {
                lines.push(format!("Journal command: {command}"));
            }
            if let Some(command) = sections.coredump_command {
                lines.push(format!("Core dump command: {command}"));
            }
            if let Some(cause) = sections.likely_cause {
                lines.push(format!(
                    "Likely cause: {} ({})",
                    cause.headline,
                    cause.confidence.label()
                ));
                lines.push(cause.explanation.clone());
                lines.extend(
                    cause
                        .steps
                        .iter()
                        .enumerate()
                        .map(|(i, step)| format!("{}. {step}", i + 1)),
                );
                if !cause.search.is_empty() {
                    lines.push(format!("Search query: {}", cause.search.query()));
                }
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
            Self::Package(record) => {
                let scope = match &record.scope {
                    InstallScope::System => "System".to_owned(),
                    InstallScope::User { .. } => "User".to_owned(),
                };
                vec![
                    (source_label(&record.source).to_owned(), Tone::Neutral),
                    (scope, Tone::Neutral),
                ]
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
    /// A `coredumpctl info` command for a journal record of a crashed process.
    pub coredump_command: Option<String>,
    /// The probable cause with steps and a web search; absent when no rule applies.
    pub likely_cause: Option<LikelyCause>,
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
    technical.extend(event.details.iter().map(|(k, v)| {
        let shown = if PATH_DETAIL_KEYS.contains(&k.as_str()) {
            v.lines().map(display_path).collect::<Vec<_>>().join("\n")
        } else {
            v.clone()
        };
        (k.clone(), shown)
    }));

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
        pair(
            "Executable",
            event
                .exe_path
                .as_deref()
                .map(display_path)
                .unwrap_or_default(),
        ),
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
        coredump_command: coredumpctl_command(event),
        likely_cause: LikelyCause::for_event(event),
    }
}

/// The dialog layered over `base`. `paths` says which of the record's files exist and `urls`
/// builds the web search from the providers chosen in Settings.
pub fn view<'a>(
    base: Element<'a, Message>,
    detail: &Detail,
    paths: &HashMap<String, bool>,
    urls: &UrlBuilder,
    p: Palette,
) -> Element<'a, Message> {
    let mut body = column![header(detail, p)].spacing(12);
    match detail {
        Detail::Install(_) | Detail::Package(_) => {
            body = body.push(Section::new("Details", field_rows(detail.fields(), p)).view(p));
        }
        Detail::Reliability(event) => {
            let sections = reliability_sections(event);
            body = body
                .push(
                    Section::new(
                        "What happened",
                        text(sections.hint)
                            .size(13)
                            .color(p.text)
                            .width(Length::Fill)
                            .wrapping(Wrapping::WordOrGlyph),
                    )
                    .view(p),
                )
                .push(Section::new("Summary", field_rows(sections.summary.clone(), p)).view(p));
            if let Some(cause) = &sections.likely_cause {
                body = body.push(CauseSection::new(cause, urls).view(p));
            }
            body = body
                .push(
                    Section::new(
                        "Technical details",
                        field_rows(sections.technical.clone(), p),
                    )
                    .view(p),
                )
                .push(
                    Section::new("Where to look next", lookup(&sections, detail, paths, p)).view(p),
                );
        }
    }

    Modal::new(base, modal::body(p, body), Message::CloseDetail)
        .title(detail.title())
        .size(ModalSize::Standard)
        .footer(footer(p))
        .view(p)
}

/// Label and value rows; a right click on a row offers to copy it.
fn field_rows<'a>(rows: Vec<(String, String)>, p: Palette) -> Element<'a, Message> {
    let mut list = column![].spacing(6);
    for (label, value) in rows {
        let (menu_label, menu_value) = (label.clone(), value.clone());
        list = list.push(ContextRow::wrap(
            field_row(label, value, p),
            false,
            move |trigger| Message::FieldMenu {
                label: menu_label.clone(),
                value: menu_value.clone(),
                trigger,
            },
        ));
    }
    list.into()
}

fn command_line<'a>(command: &str, copy: Message, p: Palette) -> Element<'a, Message> {
    let copy = focus_button(p, text("Copy").size(12))
        .padding([5, 12])
        .style(p.button(ButtonKind::Ghost))
        .on_press(copy);
    row![
        container(
            text(command.to_owned())
                .font(Font::MONOSPACE)
                .size(13)
                .color(p.text)
                .wrapping(Wrapping::WordOrGlyph)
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
    .align_y(Alignment::Center)
    .into()
}

fn lookup<'a>(
    sections: &ReliabilitySections,
    detail: &Detail,
    paths: &HashMap<String, bool>,
    p: Palette,
) -> Element<'a, Message> {
    let mut list = column![FieldList::new(sections.lookup.clone()).view(p)].spacing(8);
    if let Some(command) = &sections.command {
        list = list.push(command_line(command, Message::CopyCommand, p));
        list = list.push(
            text("There is no journal viewer to open across Linux distributions; run the command in a terminal.")
                .size(12)
                .color(p.text_muted),
        );
    }
    if let Some(command) = &sections.coredump_command {
        list = list.push(command_line(command, Message::CopyCoredumpCommand, p));
    }

    let actions = detail.actions();
    let mut buttons = Row::new().spacing(8).align_y(Alignment::Center);
    let mut any = false;
    if actions.event_viewer.is_some() {
        any = true;
        let open = focus_button(p, text("Open in Event Viewer").size(13))
            .padding([5, 12])
            .style(p.button(ButtonKind::Primary))
            .on_press(Message::OpenEventViewer);
        buttons = buttons.push(
            Tooltip::new(
                open,
                "Opens Windows Event Viewer on this event. Windows asks for administrator approval first.",
            )
            .view(p),
        );
    }
    for file in &actions.files {
        any = true;
        let enabled = file.enabled(paths);
        let kind = if file.label == "Open directory" {
            ButtonKind::Primary
        } else {
            ButtonKind::Ghost
        };
        let button = focus_button(p, text(file.label).size(13))
            .padding([5, 12])
            .style(p.button(kind))
            .on_press_maybe(enabled.then(|| Message::RevealPath(file.path.clone())));
        buttons = buttons.push(match file.disabled_reason(paths) {
            Some(reason) => Tooltip::new(button, reason).view(p),
            None => Tooltip::new(button, file.path.clone()).view(p),
        });
    }
    if any {
        // Indented to the value column, including for buttons that wrap onto a further line.
        list = list.push(row![space().width(LABEL_WIDTH + COLUMN_GAP), buttons.wrap()].spacing(8));
    }
    list.into()
}

fn header<'a>(detail: &Detail, p: Palette) -> Element<'a, Message> {
    let when = detail.ts_unix_ms().map(|ts| {
        let ms = u64::try_from(ts).unwrap_or(0);
        Tooltip::new(
            text(format_absolute(ms)).size(12).color(p.text_muted),
            format_absolute_at(ms, UtcOffset::UTC),
        )
        .view(p)
    });
    let mut line = row![].spacing(10).align_y(Alignment::Center);
    for (label, tone) in detail.badges() {
        line = line.push(Badge::new(label).tone(tone).view(p));
    }
    if let Some(when) = when {
        line = line.push(when);
    }
    line.into()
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
    use crate::kit::modal::test_layout::{height_of, unbroken};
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
    fn a_package_lists_its_facts_and_has_no_time_row() {
        let mut record = package("Widget");
        record.last_updated_unix_ms = Some(1_700_000_000_000);
        let detail = Detail::Package(record);
        assert_eq!(value(&detail, "Name").as_deref(), Some("Widget"));
        assert!(detail.file_paths().is_empty());
        assert!(detail.ts_unix_ms().is_some());
        let text = detail.copy_text();
        assert!(text.starts_with("Widget\nName: Widget"));
        assert!(!text.contains("Time:"));
        assert_eq!(Detail::Package(package("Bare")).ts_unix_ms(), None);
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
    fn verbatim_paths_show_clean_in_the_dialog_and_copy_text_but_stay_raw_in_the_record() {
        let mut crash = reliability(0);
        crash.exe_path = Some(r"\\?\C:\Apps\widget.exe".into());
        crash.details = BTreeMap::from([(
            "Report path".into(),
            r"\\?\C:\WINDOWS\Minidump\a.dmp".into(),
        )]);
        let sections = reliability_sections(&crash);
        assert!(sections
            .technical
            .contains(&("Report path".into(), r"C:\WINDOWS\Minidump\a.dmp".into())));
        assert!(sections
            .lookup
            .contains(&("Executable".into(), r"C:\Apps\widget.exe".into())));
        let detail = Detail::Reliability(crash.clone());
        assert_eq!(
            detail.file_paths(),
            [r"C:\WINDOWS\Minidump\a.dmp", r"C:\Apps\widget.exe"]
        );
        let text = detail.copy_text();
        assert!(text.contains(r"Report path: C:\WINDOWS\Minidump\a.dmp"));
        assert!(!text.contains(r"\\?\"));
        assert_eq!(
            crash.details["Report path"],
            r"\\?\C:\WINDOWS\Minidump\a.dmp"
        );
    }

    #[test]
    fn a_known_crash_gets_a_likely_cause_that_is_not_a_field_row() {
        let crash = crash_with_details();
        let sections = reliability_sections(&crash);
        let cause = sections.likely_cause.as_ref().expect("a likely cause");
        assert!(!cause.headline.is_empty());
        let labels: Vec<_> = sections.rows().into_iter().map(|(l, _)| l).collect();
        assert!(!labels.iter().any(|l| l.contains("cause")));
        let text = Detail::Reliability(crash).copy_text();
        assert!(text.contains("Likely cause:"));
        assert!(text.contains(&format!("Search query: {}", cause.search.query())));
    }

    #[test]
    fn a_record_without_a_rule_has_no_likely_cause_and_no_search() {
        let event = reliability(0);
        assert_eq!(reliability_sections(&event).likely_cause, None);
        let detail = Detail::Reliability(event);
        assert_eq!(detail.search_query(), None);
        assert!(!detail.copy_text().contains("Likely cause:"));
    }

    #[test]
    fn a_command_without_spaces_wraps_beside_its_copy_button() {
        let height = |command: &str| {
            height_of(
                command_line(command, Message::CopyCommand, Palette::default()),
                500.0,
            )
        };
        assert!(height(&unbroken()) > 1.5 * height("a"));
    }

    #[test]
    fn the_dialog_builds_for_every_record_kind() {
        let p = Palette::default();
        let base = || -> Element<'static, Message> { text("page").into() };
        for detail in [
            Detail::Install(event(InstallEventKind::Installed, 0)),
            Detail::Reliability(reliability(0)),
            Detail::Package(package("Widget")),
        ] {
            let urls = UrlBuilder::new(&uplink_core::LookupProviders::default());
            let _ = view(base(), &detail, &HashMap::new(), &urls, p);
            for window in [360.0, 1920.0] {
                let width = ModalSize::Standard.width_for(window);
                let (min, max) = ModalSize::Standard.bounds();
                assert!((min..=max).contains(&width));
            }
        }
    }
}
