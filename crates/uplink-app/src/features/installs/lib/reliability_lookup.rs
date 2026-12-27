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

/// Lines shown from the end of a boot that stopped without a clean shutdown.
const BOOT_TAIL_LINES: u32 = 200;

/// A `journalctl` command that finds the record's entries in the journal.
pub fn journalctl_command(event: &ReliabilityEvent) -> String {
    let shutdown = event.kind == ReliabilityKind::UnexpectedShutdown;
    // The end of the boot that stopped says more than the minute around its last entry.
    if let Some(boot) = shutdown.then(|| boot_id(event)).flatten() {
        return format!(
            "journalctl --utc --no-pager -b {} -n {BOOT_TAIL_LINES}",
            quote(boot)
        );
    }
    let secs = event.ts_unix_ms.div_euclid(1000);
    let mut command = format!(
        "journalctl --utc --no-pager --since {} --until {}",
        quote(&utc_stamp(secs - JOURNAL_WINDOW_SECS)),
        quote(&utc_stamp(secs + JOURNAL_WINDOW_SECS)),
    );
    if shutdown {
        return command;
    }
    let unit = event.details.get("Unit").filter(|u| !u.is_empty());
    // A desktop app's unit is the whole user manager, and the core dump record is written by
    // systemd-coredump, so only the two process id fields find both sides of a crash.
    let pid = (event.kind == ReliabilityKind::Crash)
        .then(|| numeric_detail(event, "Process id"))
        .flatten();
    if let Some(pid) = pid {
        command.push_str(&format!(
            " {} + {}",
            quote(&format!("_PID={pid}")),
            quote(&format!("COREDUMP_PID={pid}"))
        ));
    } else if let Some(unit) = unit {
        // `-u` never matches units of a user manager.
        let user_unit = matches!(event.provider.as_str(), "systemd" | "systemd-oomd")
            && event.details.contains_key("User id");
        // `--user-unit` also matches the caller's own user id, so under `sudo` it finds nothing.
        // The record's "User id" is the `_UID` of the user manager, so match on it directly.
        if let Some(uid) = user_unit
            .then(|| numeric_detail(event, "User id"))
            .flatten()
        {
            let uid = quote(&format!("_UID={uid}"));
            command.push_str(&format!(
                " {} {uid} + {} {uid}",
                quote(&format!("_SYSTEMD_USER_UNIT={unit}")),
                quote(&format!("USER_UNIT={unit}"))
            ));
        } else {
            let option = if user_unit { "--user-unit" } else { "-u" };
            command.push_str(&format!(" {option} {}", quote(unit)));
        }
    } else if matches!(event.kind, ReliabilityKind::Crash | ReliabilityKind::Hang)
        && !event.app_name.is_empty()
    {
        command.push_str(&format!(" {}", quote(&format!("_COMM={}", event.app_name))));
    } else if !event.provider.is_empty() {
        command.push_str(&format!(" -t {}", quote(&event.provider)));
    }
    command
}

/// A process or user id from the record's details, only when it is purely numeric.
fn numeric_detail<'a>(event: &'a ReliabilityEvent, key: &str) -> Option<&'a str> {
    let id = event.details.get(key)?.trim();
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then_some(id)
}

/// The record's boot id, only when it has the 32 hex digit form `-b` accepts.
fn boot_id(event: &ReliabilityEvent) -> Option<&str> {
    let id = event.details.get("Boot id")?;
    (id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())).then_some(id)
}

/// `coredumpctl info <pid>` for a journal record of a crashed process. Only a purely numeric
/// process id is used, so the command can never carry anything else.
pub fn coredumpctl_command(event: &ReliabilityEvent) -> Option<String> {
    let pid = numeric_detail(event, "Process id")?;
    (is_journal_record(event) && event.details.contains_key("Signal"))
        .then(|| format!("coredumpctl info {pid}"))
}

/// One POSIX shell token: single quoted, control characters dropped, embedded quotes escaped.
fn quote(value: &str) -> String {
    let clean: String = value.chars().filter(|c| !c.is_control()).collect();
    format!("'{}'", clean.replace('\'', r"'\''"))
}

/// journalctl reads a time without a zone as local time, so the zone is spelled out.
fn utc_stamp(secs: i64) -> String {
    let at =
        time::OffsetDateTime::from_unix_timestamp(secs).unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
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

    const WINDOW: &str = "journalctl --utc --no-pager --since '2023-11-14 22:12:20 UTC' --until '2023-11-14 22:14:20 UTC'";
    const BOOT: &str = "3f1c9a7e2b5d4c6e8f0a1b2c3d4e5f60";

    fn journal_event(
        kind: ReliabilityKind,
        provider: &str,
        details: &[(&str, &str)],
    ) -> ReliabilityEvent {
        let mut event = reliability(1_700_000_000_000);
        event.kind = kind;
        event.provider = provider.into();
        for (key, value) in details {
            event.details.insert((*key).into(), (*value).into());
        }
        event
    }

    #[test]
    fn unit_records_filter_on_the_unit_of_the_right_manager() {
        for (kind, provider) in [
            (ReliabilityKind::ServiceFailure, "systemd"),
            (ReliabilityKind::OutOfMemory, "systemd"),
            (ReliabilityKind::OutOfMemory, "systemd-oomd"),
        ] {
            let mut event = journal_event(kind, provider, &[("Unit", "backup.service")]);
            assert_eq!(
                journalctl_command(&event),
                format!("{WINDOW} -u 'backup.service'")
            );
            event.details.insert("User id".into(), "1000".into());
            assert_eq!(
                journalctl_command(&event),
                format!(
                    "{WINDOW} '_SYSTEMD_USER_UNIT=backup.service' '_UID=1000' + 'USER_UNIT=backup.service' '_UID=1000'"
                )
            );
            for bad in ["", "alice", "1000; rm"] {
                event.details.insert("User id".into(), bad.into());
                assert_eq!(
                    journalctl_command(&event),
                    format!("{WINDOW} --user-unit 'backup.service'")
                );
            }
        }
    }

    #[test]
    fn a_crash_with_a_process_id_matches_the_process_and_its_core_dump() {
        let mut event = journal_event(
            ReliabilityKind::Crash,
            "systemd-coredump",
            &[
                ("Unit", "user@1000.service"),
                ("User id", "1000"),
                ("Process id", "4242"),
            ],
        );
        assert_eq!(
            journalctl_command(&event),
            format!("{WINDOW} '_PID=4242' + 'COREDUMP_PID=4242'")
        );
        event.details.insert("Process id".into(), "42; rm".into());
        assert_eq!(
            journalctl_command(&event),
            format!("{WINDOW} -u 'user@1000.service'")
        );
        event.details.remove("Unit");
        assert_eq!(
            journalctl_command(&event),
            format!("{WINDOW} '_COMM=Widget'")
        );
    }

    #[test]
    fn kernel_records_filter_on_the_identifier() {
        for kind in [ReliabilityKind::SystemCrash, ReliabilityKind::OutOfMemory] {
            let event = journal_event(kind, "kernel", &[("Process id", "77")]);
            assert_eq!(journalctl_command(&event), format!("{WINDOW} -t 'kernel'"));
        }
    }

    #[test]
    fn an_unexpected_shutdown_shows_the_end_of_the_boot_that_stopped() {
        let mut event = journal_event(
            ReliabilityKind::UnexpectedShutdown,
            "systemd-journald",
            &[("Boot id", BOOT)],
        );
        assert_eq!(
            journalctl_command(&event),
            format!("journalctl --utc --no-pager -b '{BOOT}' -n 200")
        );
        for bad in ["abc", "3f1c9a7e2b5d4c6e8f0a1b2c3d4e5f6g"] {
            event.details.insert("Boot id".into(), bad.into());
            assert_eq!(journalctl_command(&event), WINDOW);
        }
        event.details.remove("Boot id");
        assert_eq!(journalctl_command(&event), WINDOW);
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
        event.provider = "systemd".into();
        event.details.insert("User id".into(), "1000".into());
        let command = journalctl_command(&event);
        assert!(command.ends_with(
            r" '_SYSTEMD_USER_UNIT=a'\''; rm -rf / #next' '_UID=1000' + 'USER_UNIT=a'\''; rm -rf / #next' '_UID=1000'"
        ));
        assert!(!command.contains('\n'));
    }
}
