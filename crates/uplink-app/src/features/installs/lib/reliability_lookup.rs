//! Where to find more about a reliability record outside the app: the Event Viewer location for
//! event log records and a `journalctl` command for journal records.

use uplink_proto::installs::{ReliabilityEvent, ReliabilityKind};

/// Seconds either side of the record that the generated `journalctl` command covers.
const JOURNAL_WINDOW_SECS: i64 = 60;

/// Whether the record came from the systemd journal rather than a Windows event log. Decided from
/// what the collectors write, so the UI needs no per-OS code.
pub fn is_journal_record(event: &ReliabilityEvent) -> bool {
    let provider = event.provider.as_str();
    provider == "kernel"
        || provider.starts_with("systemd")
        || ["Boot id", "Signal", "Core file"]
            .iter()
            .any(|key| event.details.contains_key(*key))
}

/// The Event Viewer log the record is stored in.
pub fn event_log_name(kind: ReliabilityKind) -> &'static str {
    match kind {
        ReliabilityKind::Crash | ReliabilityKind::Hang | ReliabilityKind::InstallFailure => {
            "Application"
        }
        _ => "System",
    }
}

/// `Event Viewer > Windows Logs > System, source <provider>, record <id>`, with the event id when
/// the record carries one.
pub fn event_viewer_path(event: &ReliabilityEvent) -> String {
    let mut path = format!(
        "Event Viewer > Windows Logs > {}, source {}",
        event_log_name(event.kind),
        event.provider
    );
    if let Some(id) = event.details.get("Event ID").filter(|id| !id.is_empty()) {
        path.push_str(&format!(", Event ID {id}"));
    }
    path.push_str(&format!(", record {}", event.source_record_id));
    path
}

/// A `journalctl` command that shows the journal around the record.
pub fn journalctl_command(event: &ReliabilityEvent) -> String {
    let secs = event.ts_unix_ms.div_euclid(1000);
    let mut command = format!(
        "journalctl --utc --no-pager --since {} --until {}",
        quote(&utc_stamp(secs - JOURNAL_WINDOW_SECS)),
        quote(&utc_stamp(secs + JOURNAL_WINDOW_SECS)),
    );
    let unit = event.details.get("Unit").filter(|u| !u.is_empty());
    if let Some(unit) = unit {
        command.push_str(&format!(" -u {}", quote(unit)));
    } else if matches!(event.kind, ReliabilityKind::Crash | ReliabilityKind::Hang)
        && !event.app_name.is_empty()
    {
        command.push_str(&format!(" {}", quote(&format!("_COMM={}", event.app_name))));
    } else if !event.provider.is_empty() {
        command.push_str(&format!(" -t {}", quote(&event.provider)));
    }
    command
}

/// `coredumpctl info <pid>` for a journal record of a crashed process. Only a purely numeric
/// process id is used, so the command can never carry anything else.
pub fn coredumpctl_command(event: &ReliabilityEvent) -> Option<String> {
    let pid = event.details.get("Process id")?.trim();
    (is_journal_record(event)
        && !pid.is_empty()
        && pid.bytes().all(|b| b.is_ascii_digit())
        && event.details.contains_key("Signal"))
    .then(|| format!("coredumpctl info {pid}"))
}

/// One POSIX shell token: single quoted, control characters dropped, embedded quotes escaped.
fn quote(value: &str) -> String {
    let clean: String = value.chars().filter(|c| !c.is_control()).collect();
    format!("'{}'", clean.replace('\'', r"'\''"))
}

fn utc_stamp(secs: i64) -> String {
    let at =
        time::OffsetDateTime::from_unix_timestamp(secs).unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        at.year(),
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute(),
        at.second()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::installs::lib::fixtures::reliability;

    #[test]
    fn journal_records_are_told_apart_from_event_log_records() {
        let mut event = reliability(0);
        assert!(!is_journal_record(&event));
        event.provider = "systemd-coredump".into();
        assert!(is_journal_record(&event));
        event.provider = "Microsoft-Windows-Kernel-Power".into();
        event.details.insert("Boot id".into(), "abc".into());
        assert!(is_journal_record(&event));
    }

    #[test]
    fn the_event_viewer_path_names_log_source_and_record() {
        let mut event = reliability(0);
        event.source_record_id = 42;
        assert_eq!(
            event_viewer_path(&event),
            "Event Viewer > Windows Logs > Application, source Application Error, record 42"
        );
        event.kind = ReliabilityKind::DiskError;
        event.provider = "Disk".into();
        event.details.insert("Event ID".into(), "7".into());
        assert_eq!(
            event_viewer_path(&event),
            "Event Viewer > Windows Logs > System, source Disk, Event ID 7, record 42"
        );
    }

    #[test]
    fn the_command_covers_a_window_around_the_record() {
        let mut event = reliability(1_700_000_000_000);
        event.kind = ReliabilityKind::ServiceFailure;
        event.provider = "systemd".into();
        event.details.insert("Unit".into(), "backup.service".into());
        assert_eq!(
            journalctl_command(&event),
            "journalctl --utc --no-pager --since '2023-11-14 22:12:20' --until '2023-11-14 22:14:20' -u 'backup.service'"
        );
    }

    #[test]
    fn a_crash_filters_on_the_process_name_and_others_on_the_provider() {
        let mut event = reliability(0);
        assert!(journalctl_command(&event).ends_with(" '_COMM=Widget'"));
        event.kind = ReliabilityKind::SystemCrash;
        event.provider = "kernel".into();
        assert!(journalctl_command(&event).ends_with(" -t 'kernel'"));
    }

    #[test]
    fn coredumpctl_needs_a_journal_crash_with_a_numeric_pid() {
        let mut event = reliability(0);
        event.details.insert("Process id".into(), "4242".into());
        assert_eq!(coredumpctl_command(&event), None);
        event.details.insert("Signal".into(), "SIGSEGV".into());
        assert_eq!(
            coredumpctl_command(&event).as_deref(),
            Some("coredumpctl info 4242")
        );
        event.details.insert("Process id".into(), "42; rm".into());
        assert_eq!(coredumpctl_command(&event), None);
    }

    #[test]
    fn a_hostile_value_stays_inside_one_quoted_token() {
        let mut event = reliability(0);
        event
            .details
            .insert("Unit".into(), "a'; rm -rf / #\nnext".into());
        let command = journalctl_command(&event);
        assert!(command.ends_with(r" -u 'a'\''; rm -rf / #next'"));
        assert!(!command.contains('\n'));
    }
}
