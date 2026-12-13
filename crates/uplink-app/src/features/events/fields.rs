//! Labels and display values for the structured facts on an event, and the plain-text copy.

use time::UtcOffset;
use uplink_core::DisplayPath;
use uplink_proto::events::{field, EventKind, EventRecord};

use crate::copy::{event_kind_label, CriticalityLabels};
use crate::format::time::{format_absolute_at, format_absolute_local};
use crate::format::units::format_size;

/// One label and value line of the detail table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldRow {
    /// The field key the row was built from.
    pub key: String,
    pub label: String,
    pub value: String,
}

/// Keys that hold internal identifiers; they never reach the screen or the copied text.
const HIDDEN_KEYS: [&str; 4] = [
    field::APP_ID,
    field::DEVICE_ID,
    field::RULE_ID,
    field::TARGET,
];

/// An entity action's target is a process, service or file name, not an identifier.
fn is_hidden(record: &EventRecord, key: &str) -> bool {
    HIDDEN_KEYS.contains(&key) && !(key == field::TARGET && record.kind == EventKind::EntityAction)
}

/// The label for a field key; unknown keys are humanised.
pub fn label(key: &str) -> String {
    let known = match key {
        field::APP_NAME => "Application",
        field::PACKAGE_NAME => "Package",
        field::DEVICE_NAME => "Device",
        field::EXE_PATH => "Executable",
        field::PID => "Process ID",
        field::PARENT => "Parent process",
        field::SERVICES => "Services",
        field::SYSTEMD_UNIT => "Systemd unit",
        field::REMOTE_IP => "Remote address",
        field::REMOTE_PORT => "Remote port",
        field::REMOTE_HOST => "Remote host",
        field::HOST_SOURCE => "Host name source",
        field::COUNTRY => "Country",
        field::ASN => "Network owner",
        field::TRANSPORT => "Protocol",
        field::PACKAGE_VERSION => "Version",
        field::FROM_VERSION => "Previous version",
        field::PUBLISHER => "Publisher",
        field::INSTALL_LOCATION => "Install location",
        field::PACKAGE_SOURCE => "Source",
        field::SCOPE => "Installed for",
        field::SIZE_BYTES => "Size",
        field::ARCH => "Architecture",
        field::UNINSTALL_STRING => "Uninstall command",
        field::REPOSITORY => "Repository",
        field::DETECTED_BY => "Detected by",
        field::FAILURE_REASON => "Reason",
        field::CONSECUTIVE_FAILURES => "Consecutive failures",
        field::BLAMED_HOP => "Suspected hop",
        field::SEVERITY => "Severity",
        field::STATE => "State",
        field::DEVICE_CLASS => "Device type",
        field::FILE_PATH => "File",
        field::CHANGE => "Change",
        field::RELEASE_URL => "Release page",
        field::PUB_DATE => "Published",
        field::ASSET => "Download",
        field::THRESHOLD_MBPS => "Threshold",
        field::OBSERVED_MBPS => "Observed speed",
        field::DIRECTION => "Direction",
        field::WAS => "Before",
        field::NOW => "After",
        field::VERSION => "New version",
        field::CURRENT_VERSION => "Installed version",
        field::NOTES => "Release notes",
        field::ACTION => "Action",
        field::OUTCOME => "Outcome",
        field::ACCOUNT => "Account",
        field::TARGET => "Target",
        field::ITEMS => "Items",
        field::BYTES => "Data",
        field::APPROVAL => "Approved through",
        field::REQUESTED_BY => "Requested by (as stated by the app)",
        _ => "",
    };
    if !known.is_empty() {
        return known.to_owned();
    }
    humanise(key.strip_prefix(field::DETAIL_PREFIX).unwrap_or(key))
}

/// "some_key.name" becomes "Some key name".
fn humanise(key: &str) -> String {
    let spaced = key.replace(['_', '.', '-'], " ");
    let mut chars = spaced.trim().chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn capitalise(value: &str) -> String {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The display text for a field value; empty means the field is not worth showing.
pub fn display_value(key: &str, value: &str) -> String {
    let value = value.trim();
    match key {
        field::SIZE_BYTES | field::BYTES => value
            .parse::<u64>()
            .map_or_else(|_| value.to_owned(), |bytes| format_size(Some(bytes))),
        field::THRESHOLD_MBPS | field::OBSERVED_MBPS if !value.is_empty() => {
            format!("{value} Mbps")
        }
        field::SCOPE => match value.strip_prefix("user:") {
            Some(user) => format!("User {user}"),
            None if value == "system" => "All users".to_owned(),
            None => value.to_owned(),
        },
        field::STATE => match value {
            "Firing" => "Active".to_owned(),
            "Resolved" => "Cleared".to_owned(),
            other => other.to_owned(),
        },
        field::HOST_SOURCE => match value {
            "DnsObserved" => "Observed DNS answer".to_owned(),
            "ReverseDns" => "Reverse DNS lookup".to_owned(),
            _ => String::new(),
        },
        field::CHANGE | field::DEVICE_CLASS | field::ACTION | field::OUTCOME => {
            capitalise(&value.replace('_', " "))
        }
        field::APPROVAL => match value {
            "uac_prompt" => "Windows administrator prompt".to_owned(),
            "elevated_app" => "App running as administrator".to_owned(),
            "polkit" => "System authentication prompt".to_owned(),
            "system" => "System account".to_owned(),
            other => other.to_owned(),
        },
        field::EXE_PATH | field::FILE_PATH | field::INSTALL_LOCATION => {
            DisplayPath::normalise(value).into_owned()
        }
        _ => value.to_owned(),
    }
}

/// The rows of the detail table, in the order the service stored them.
pub fn rows(record: &EventRecord) -> Vec<FieldRow> {
    record
        .fields
        .iter()
        .filter(|entry| !is_hidden(record, &entry.key))
        .filter_map(|entry| {
            let value = display_value(&entry.key, &entry.value);
            (!value.is_empty()).then(|| FieldRow {
                key: entry.key.clone(),
                label: label(&entry.key),
                value,
            })
        })
        .collect()
}

/// Local time with the UTC time beside it, for the copied text.
fn both_times(ts_unix_ms: i64) -> String {
    let ms = u64::try_from(ts_unix_ms).unwrap_or(0);
    let local_text = format_absolute_local(ms);
    let utc_text = format_absolute_at(ms, UtcOffset::UTC);
    if local_text == utc_text {
        local_text
    } else {
        format!("{local_text} ({utc_text})")
    }
}

/// A plain-text block with everything the detail view shows, for support tickets.
pub fn copy_all(record: &EventRecord) -> String {
    let mut lines = vec![
        record.title.clone(),
        format!("Type: {}", event_kind_label(&record.kind)),
        format!(
            "Criticality: {}",
            CriticalityLabels::name(record.criticality)
        ),
        format!("Time: {}", both_times(record.ts_unix_ms)),
        format!("Summary: {}", record.summary),
    ];
    if let Some(details) = record.details.as_deref().filter(|d| !d.trim().is_empty()) {
        lines.push(format!("Details: {}", details.trim()));
    }
    for row in rows(record) {
        lines.push(format!("{}: {}", row.label, row.value));
    }
    if let Some(path) = &record.path {
        lines.push(format!("Path: {}", DisplayPath::normalise(path)));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use uplink_proto::events::{Criticality, EventField, EventKind};

    use super::*;

    fn record(fields: &[(&str, &str)]) -> EventRecord {
        EventRecord {
            id: 1,
            ts_unix_ms: 0,
            kind: EventKind::InstallAdded,
            criticality: Criticality::Notify,
            title: "Installed: Tool".into(),
            summary: "Tool 1.0 was installed".into(),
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

    #[test]
    fn known_keys_have_plain_labels() {
        assert_eq!(label(field::EXE_PATH), "Executable");
        assert_eq!(label(field::REMOTE_IP), "Remote address");
        assert_eq!(label(field::OBSERVED_MBPS), "Observed speed");
    }

    #[test]
    fn unknown_keys_are_humanised() {
        assert_eq!(label("some_new_key"), "Some new key");
        assert_eq!(label("detail.cpu_percent"), "Cpu percent");
        assert_eq!(label(""), "");
    }

    #[test]
    fn values_are_formatted_for_people() {
        assert_eq!(display_value(field::SIZE_BYTES, "2048"), "2.0 KiB");
        assert_eq!(display_value(field::SIZE_BYTES, "n/a"), "n/a");
        assert_eq!(display_value(field::OBSERVED_MBPS, "812.5"), "812.5 Mbps");
        assert_eq!(display_value(field::SCOPE, "system"), "All users");
        assert_eq!(display_value(field::SCOPE, "user:ann"), "User ann");
        assert_eq!(display_value(field::STATE, "Firing"), "Active");
        assert_eq!(display_value(field::STATE, "Resolved"), "Cleared");
        assert_eq!(display_value(field::CHANGE, "modified"), "Modified");
        assert_eq!(display_value(field::HOST_SOURCE, "None"), "");
    }

    #[test]
    fn entity_action_rows_show_the_target_and_plain_values() {
        let mut action = record(&[
            (field::ACTION, "end_process"),
            (field::OUTCOME, "succeeded"),
            (field::TARGET, "app.exe"),
            (field::BYTES, "2048"),
            (field::APPROVAL, "uac_prompt"),
        ]);
        action.kind = EventKind::EntityAction;
        let shown: Vec<(String, String)> = rows(&action)
            .into_iter()
            .map(|row| (row.label, row.value))
            .collect();
        let expected = [
            ("Action", "End process"),
            ("Outcome", "Succeeded"),
            ("Target", "app.exe"),
            ("Data", "2.0 KiB"),
            ("Approved through", "Windows administrator prompt"),
        ];
        assert_eq!(
            shown,
            expected.map(|(label, value)| (label.to_owned(), value.to_owned()))
        );
        assert_eq!(
            label(field::REQUESTED_BY),
            "Requested by (as stated by the app)"
        );
    }

    #[test]
    fn rows_hide_identifiers_and_empty_values() {
        let rows = rows(&record(&[
            (field::APP_ID, "abc123"),
            (field::RULE_ID, "rule-1"),
            (field::TARGET, "t-1"),
            (field::BLAMED_HOP, ""),
            (field::PUBLISHER, "Acme"),
            (field::SIZE_BYTES, "1024"),
        ]));
        assert_eq!(
            rows,
            [
                FieldRow {
                    key: field::PUBLISHER.into(),
                    label: "Publisher".into(),
                    value: "Acme".into()
                },
                FieldRow {
                    key: field::SIZE_BYTES.into(),
                    label: "Size".into(),
                    value: "1.0 KiB".into()
                },
            ]
        );
    }

    #[test]
    fn copy_all_lists_everything_in_plain_text() {
        let mut event = record(&[(field::PUBLISHER, "Acme")]);
        event.details = Some("  More text  ".into());
        event.path = Some(r"C:\Tools\Tool".into());
        assert_eq!(
            copy_all(&event),
            "Installed: Tool\n\
             Type: Program installed\n\
             Criticality: Notify\n\
             Time: 1970-01-01 00:00:00 UTC\n\
             Summary: Tool 1.0 was installed\n\
             Details: More text\n\
             Publisher: Acme\n\
             Path: C:\\Tools\\Tool"
        );
    }

    #[test]
    fn verbatim_paths_display_and_copy_without_the_prefix() {
        let mut event = record(&[(field::EXE_PATH, r"\\?\C:\x\a.exe")]);
        event.path = Some(r"\\?\C:\x".into());
        assert_eq!(rows(&event)[0].value, r"C:\x\a.exe");
        let text = copy_all(&event);
        assert!(text.contains("Executable: C:\\x\\a.exe\n"));
        assert!(text.ends_with("Path: C:\\x"));
        event.path = Some(r"\\?\UNC\srv\share\f".into());
        assert!(copy_all(&event).ends_with("Path: \\\\srv\\share\\f"));
        event.path = Some("/usr/bin".into());
        assert!(copy_all(&event).ends_with("Path: /usr/bin"));
    }

    #[test]
    fn copy_all_omits_the_utc_copy_when_local_is_utc() {
        let text = copy_all(&record(&[]));
        assert!(text.contains("Time: 1970-01-01 00:00:00 UTC\n"));
    }

    #[test]
    fn copy_all_follows_the_clock_style() {
        use crate::format::time::ClockStyle;
        ClockStyle::apply(ClockStyle::H12);
        let text = copy_all(&record(&[]));
        assert!(text.contains("Time: 1970-01-01 12:00:00 AM UTC\n"));
    }
}
