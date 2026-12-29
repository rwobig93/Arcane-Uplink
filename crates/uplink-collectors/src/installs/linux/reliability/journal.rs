//! Crash, failure and out-of-memory records read from the systemd journal:
//! systemd-coredump crashes, failed units, systemd-oomd kills and kernel
//! OOM kills and faults. Only journal metadata is read, never core files.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use uplink_core::identity::AppIdentity;
use uplink_proto::installs::{
    PackageSourceKind, ReliabilityEvent, ReliabilityKind, SourceAvailability, SourceStatus,
};

use super::entry::JournalEntry;
use super::{insert, message_id, record, stable_record_id, JOURNAL_NOT_READABLE};
use crate::error::SourceError;
use crate::installs::command::Stalls;
use crate::installs::linux::exec::CommandRunner;

/// Entries read per poll once a cursor exists; the next poll continues
/// from the last entry read.
const MAX_PER_READ: usize = 2000;

/// How long a journal probe result is reused.
const PROBE_TTL: Duration = Duration::from_secs(60);

/// Kernel fault lines from one boot this close together belong to one
/// oops report (`BUG:`, `Oops:`, `Kernel panic` follow each other).
const FAULT_REPORT_WINDOW_MS: i64 = 30_000;

/// Message prefixes of kernel oops, BUG and panic reports. Matching the
/// start of the line keeps user-space trap lines (`traps: app[1]
/// general protection fault ...`) and `segfault at` lines out.
const KERNEL_FAULT_PREFIXES: [&str; 5] = [
    "Oops:",
    "BUG: ",
    "kernel BUG at ",
    "general protection fault",
    "Kernel panic - not syncing",
];

/// journalctl match terms: the tracked message ids, OR (`+`) kernel
/// messages of priority warning or more severe. Kernel oops headers are
/// printed at the default level (warning); OOM kills at error.
const MATCHES: [&str; 11] = [
    "MESSAGE_ID=fc2e22bc6ee647b6b90729ab34a250b1",
    "MESSAGE_ID=d9b373ed55a64feb8242e02dbe79a49c",
    "MESSAGE_ID=98e322203f7a4ed290d09fe03c09fe15",
    "MESSAGE_ID=d989611b15e44c9dbf31e3c81256e4ed",
    "+",
    "_TRANSPORT=kernel",
    "PRIORITY=0",
    "PRIORITY=1",
    "PRIORITY=2",
    "PRIORITY=3",
    "PRIORITY=4",
];

/// Probe for a readable system journal: PID 1 and the kernel log to the
/// system journal on every boot, while an account outside the
/// `systemd-journal` group only sees its own (usually empty) user journal.
const PROBE: [&str; 8] = [
    "-o",
    "json",
    "-n",
    "1",
    "--no-pager",
    "_PID=1",
    "+",
    "_TRANSPORT=kernel",
];

/// Records parsed from one journal read plus the cursor of the last entry.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ReliabilityBatch {
    pub events: Vec<ReliabilityEvent>,
    pub cursor: Option<String>,
    /// Journal entries the read returned, before classification.
    pub entries: usize,
}

impl ReliabilityBatch {
    /// True when the read hit the per-read entry limit, so more entries may
    /// already be waiting.
    pub fn is_full(&self) -> bool {
        self.entries >= MAX_PER_READ
    }
}

/// One classified journal entry.
#[derive(Debug, Clone, PartialEq)]
enum JournalRecord {
    Event(ReliabilityEvent),
    /// Kernel oops/BUG/panic line; consecutive lines are folded into one.
    KernelFault(ReliabilityEvent),
    /// A unit's main process exited unsuccessfully; carried into the
    /// following unit failure record.
    ProcessExit {
        unit: String,
        exit_code: Option<String>,
        exit_status: Option<String>,
    },
}

pub struct JournalReliability {
    runner: Arc<dyn CommandRunner>,
    journalctl_present: bool,
    /// Outcome and time of the last readability probe.
    probed: Mutex<Option<(Instant, bool)>>,
    /// Set while journal reads time out.
    stalls: Stalls,
}

impl JournalReliability {
    pub const SOURCE_LABEL: &'static str = "reliability-journal";

    pub fn new(runner: Arc<dyn CommandRunner>, journalctl_present: bool) -> Self {
        Self {
            runner,
            journalctl_present,
            probed: Mutex::new(None),
            stalls: Stalls::default(),
        }
    }

    pub fn present(&self) -> bool {
        self.journalctl_present
    }

    pub fn source() -> PackageSourceKind {
        PackageSourceKind::Other(Self::SOURCE_LABEL.into())
    }

    /// Reads tracked entries after `cursor`, or those of the last 30 days on
    /// the first read.
    pub async fn read_after(&self, cursor: Option<&str>) -> Result<ReliabilityBatch, SourceError> {
        let after;
        let mut args = vec!["-o", "json", "--no-pager"];
        match cursor {
            Some(cursor) => {
                after = format!("--after-cursor={cursor}");
                args.push(&after);
            }
            None => args.push("--since=-30d"),
        }
        let limit = MAX_PER_READ.to_string();
        args.extend(["-n", limit.as_str()]);
        args.extend(MATCHES);
        let output = self.runner.run("journalctl", &args).await;
        self.stalls.record(&Self::source(), &output);
        Ok(Self::parse_batch(&output?))
    }

    pub async fn status(&self) -> SourceStatus {
        let availability = if !self.journalctl_present {
            SourceAvailability::Unavailable {
                reason: "journalctl was not found, so the systemd journal cannot be read.".into(),
            }
        } else if self.readable().await {
            SourceAvailability::Available
        } else {
            SourceAvailability::Unavailable {
                reason: JOURNAL_NOT_READABLE.into(),
            }
        };
        self.stalls.apply(SourceStatus {
            source: Self::source(),
            availability,
            live_changes: false,
        })
    }

    /// Whether the system journal is readable; the probe result is reused for
    /// `PROBE_TTL`.
    pub async fn readable(&self) -> bool {
        if !self.journalctl_present {
            return false;
        }
        if let Some((at, readable)) = *self.probed.lock() {
            if at.elapsed() < PROBE_TTL {
                return readable;
            }
        }
        let output = self.runner.run("journalctl", &PROBE).await;
        // A probe that answers says nothing about slower reads.
        if output.is_err() {
            self.stalls.record(&Self::source(), &output);
        }
        let readable = output.is_ok_and(|output| !JournalEntry::parse_all(&output).is_empty());
        *self.probed.lock() = Some((Instant::now(), readable));
        readable
    }

    /// Classifies one `journalctl -o json` line on its own, without the
    /// batch context that adds exit details to unit failures and folds
    /// multi-line kernel fault reports.
    #[cfg(test)]
    pub fn parse_line(line: &str) -> Option<ReliabilityEvent> {
        match classify(&JournalEntry::parse(line)?)? {
            JournalRecord::Event(event) | JournalRecord::KernelFault(event) => Some(event),
            JournalRecord::ProcessExit { .. } => None,
        }
    }

    pub fn parse_batch(text: &str) -> ReliabilityBatch {
        let mut batch = ReliabilityBatch::default();
        let mut exits: HashMap<(String, String), (Option<String>, Option<String>)> = HashMap::new();
        let mut last_fault: Option<(Option<String>, i64)> = None;
        let entries = JournalEntry::parse_all(text);
        batch.entries = entries.len();
        for entry in entries {
            if let Some(cursor) = entry.cursor() {
                batch.cursor = Some(cursor);
            }
            let boot = entry.boot_id().unwrap_or_default();
            match classify(&entry) {
                Some(JournalRecord::ProcessExit {
                    unit,
                    exit_code,
                    exit_status,
                }) => {
                    exits.insert((boot, unit), (exit_code, exit_status));
                }
                Some(JournalRecord::Event(mut event)) => {
                    if let Some(unit) = event.details.get("Unit").cloned() {
                        if let Some((code, status)) = exits.remove(&(boot, unit)) {
                            insert(&mut event.details, "Exit code", code);
                            insert(&mut event.details, "Exit status", status);
                        }
                    }
                    batch.events.push(event);
                }
                Some(JournalRecord::KernelFault(event)) => {
                    let boot = entry.boot_id();
                    let same_report = last_fault.as_ref().is_some_and(|(last_boot, at)| {
                        *last_boot == boot && event.ts_unix_ms - at <= FAULT_REPORT_WINDOW_MS
                    });
                    last_fault = Some((boot, event.ts_unix_ms));
                    if !same_report {
                        batch.events.push(event);
                    }
                }
                None => {}
            }
        }
        batch
    }
}

/// Whether systemd-coredump wrote the entry. Any process may send its
/// message id, but only the system manager places a process in this unit.
/// The user id varies: systemd-coredump drops to the crashed user's.
fn from_coredump(entry: &JournalEntry) -> bool {
    entry
        .field("_SYSTEMD_UNIT")
        .is_some_and(|unit| unit.starts_with("systemd-coredump@") && unit.ends_with(".service"))
}

/// Whether the service manager responsible for the named unit wrote the
/// entry: PID 1 for system units (systemd-oomd's kills are logged by the
/// manager too), a user's own `systemd --user` for that user's units.
fn from_manager(entry: &JournalEntry) -> bool {
    if entry.field("USER_UNIT").is_none() {
        return entry.field("_PID").as_deref() == Some("1");
    }
    entry.field("UNIT").is_none()
        && entry.field("_SYSTEMD_USER_UNIT").as_deref() == Some("init.scope")
        && entry
            .field("_UID")
            .is_some_and(|uid| entry.field("_SYSTEMD_UNIT") == Some(format!("user@{uid}.service")))
}

fn classify(entry: &JournalEntry) -> Option<JournalRecord> {
    if entry.is_kernel() {
        return classify_kernel(entry);
    }
    let id = entry.field("MESSAGE_ID")?;
    let trusted = match id.as_str() {
        message_id::COREDUMP => from_coredump(entry),
        _ => from_manager(entry),
    };
    if !trusted {
        return None;
    }
    match id.as_str() {
        message_id::COREDUMP => coredump(entry).map(JournalRecord::Event),
        message_id::UNIT_FAILURE_RESULT => unit_failure(entry).map(JournalRecord::Event),
        message_id::UNIT_OOMD_KILL => oomd_kill(entry).map(JournalRecord::Event),
        message_id::UNIT_PROCESS_EXIT => Some(JournalRecord::ProcessExit {
            unit: unit_name(entry)?,
            exit_code: entry.field("EXIT_CODE"),
            exit_status: entry.field("EXIT_STATUS"),
        }),
        _ => None,
    }
}

fn base(
    entry: &JournalEntry,
    kind: ReliabilityKind,
    app_name: String,
    provider: &str,
    ts_unix_ms: Option<i64>,
) -> Option<ReliabilityEvent> {
    let cursor = entry.cursor()?;
    let ts = ts_unix_ms.or_else(|| entry.realtime_ms())?;
    let mut event = record(kind, app_name, provider, ts, stable_record_id(&cursor));
    insert(&mut event.details, "Boot id", entry.boot_id());
    Some(event)
}

fn coredump(entry: &JournalEntry) -> Option<ReliabilityEvent> {
    let exe = entry.field("COREDUMP_EXE");
    let app_name = entry
        .field("COREDUMP_COMM")
        .or_else(|| exe.as_deref().map(file_name))
        .unwrap_or_else(|| "Unknown process".into());
    let mut event = base(
        entry,
        ReliabilityKind::Crash,
        app_name,
        "systemd-coredump",
        entry.usec_field_ms("COREDUMP_TIMESTAMP"),
    )?;
    event.app_identity_id = exe
        .as_deref()
        .map(|path| AppIdentity::derive_id(path, None, None));
    event.exe_path = exe;
    event.app_version = entry.field("COREDUMP_PACKAGE_VERSION");
    if let Some(message) = entry.field("MESSAGE") {
        let (first, rest) = message.split_once('\n').unwrap_or((&message, ""));
        event.message = Some(first.trim().to_owned());
        let rest = rest.trim();
        if !rest.is_empty() {
            event.details.insert("Stack trace".into(), rest.to_owned());
        }
    }
    let details = &mut event.details;
    insert(
        details,
        "Signal",
        entry
            .field("COREDUMP_SIGNAL_NAME")
            .or_else(|| entry.field("COREDUMP_SIGNAL")),
    );
    insert(details, "Process id", entry.field("COREDUMP_PID"));
    insert(details, "User id", entry.field("COREDUMP_UID"));
    insert(
        details,
        "Unit",
        entry
            .field("COREDUMP_UNIT")
            .or_else(|| entry.field("COREDUMP_USER_UNIT")),
    );
    insert(details, "Command line", entry.field("COREDUMP_CMDLINE"));
    insert(details, "Core file", entry.field("COREDUMP_FILENAME"));
    let package = match (
        entry.field("COREDUMP_PACKAGE_NAME"),
        entry.field("COREDUMP_PACKAGE_VERSION"),
    ) {
        (Some(name), Some(version)) => Some(format!("{name} {version}")),
        (name, _) => name,
    };
    insert(details, "Package", package);
    Some(event)
}

fn unit_failure(entry: &JournalEntry) -> Option<ReliabilityEvent> {
    let unit = unit_name(entry)?;
    let result = entry.field("UNIT_RESULT");
    let kind = if result.as_deref() == Some("oom-kill") {
        ReliabilityKind::OutOfMemory
    } else {
        ReliabilityKind::ServiceFailure
    };
    let mut event = base(entry, kind, unit.clone(), "systemd", None)?;
    event.message = entry.field("MESSAGE");
    insert(&mut event.details, "Unit", Some(unit));
    insert(&mut event.details, "Result", result);
    mark_user_unit(entry, &mut event);
    Some(event)
}

fn oomd_kill(entry: &JournalEntry) -> Option<ReliabilityEvent> {
    let unit = unit_name(entry)?;
    let mut event = base(
        entry,
        ReliabilityKind::OutOfMemory,
        unit.clone(),
        "systemd-oomd",
        None,
    )?;
    event.message = entry.field("MESSAGE");
    insert(&mut event.details, "Unit", Some(unit));
    insert(&mut event.details, "Reason", entry.field("REASON"));
    mark_user_unit(entry, &mut event);
    Some(event)
}

/// The owner is kept for user units only: it is how the UI tells them from system units, whose
/// journal entries are looked up differently.
fn mark_user_unit(entry: &JournalEntry, event: &mut ReliabilityEvent) {
    if entry.field("USER_UNIT").is_some() {
        insert(&mut event.details, "User id", entry.field("_UID"));
    }
}

fn classify_kernel(entry: &JournalEntry) -> Option<JournalRecord> {
    // Root can write to the kernel log, but not as the kernel's facility.
    if entry.field("SYSLOG_FACILITY").is_some_and(|f| f != "0") {
        return None;
    }
    let message = entry.field("MESSAGE")?;
    let line = message.lines().next().unwrap_or_default().trim();
    if let Some(kill) = OomKill::parse(line) {
        let mut event = base(
            entry,
            ReliabilityKind::OutOfMemory,
            kill.comm.clone(),
            "kernel",
            None,
        )?;
        event.message = Some(line.to_owned());
        insert(&mut event.details, "Process", Some(kill.comm));
        insert(&mut event.details, "Process id", Some(kill.pid));
        insert(&mut event.details, "Memory used (anon-rss)", kill.anon_rss);
        insert(&mut event.details, "User id", kill.uid);
        if line.starts_with("Memory cgroup") {
            insert(&mut event.details, "Limit", Some("Memory cgroup".into()));
        }
        return Some(JournalRecord::Event(event));
    }
    if is_kernel_fault(line) {
        let mut event = base(
            entry,
            ReliabilityKind::SystemCrash,
            "Kernel".into(),
            "kernel",
            None,
        )?;
        event.message = Some(line.to_owned());
        insert(&mut event.details, "Kernel message", Some(line.to_owned()));
        return Some(JournalRecord::KernelFault(event));
    }
    None
}

pub fn is_kernel_fault(line: &str) -> bool {
    KERNEL_FAULT_PREFIXES
        .iter()
        .any(|prefix| line.starts_with(prefix))
}

/// The kernel OOM killer's kill line, in every format since Linux 4.x:
/// `Out of memory: Killed process <pid> (<comm>) total-vm:..., anon-rss:...`,
/// the memory cgroup variant `Memory cgroup out of memory: Killed process
/// ...`, and the older second line `Killed process <pid> (<comm>) ...` that
/// followed `Out of memory: Kill process ... or sacrifice child`.
struct OomKill {
    pid: String,
    comm: String,
    anon_rss: Option<String>,
    uid: Option<String>,
}

impl OomKill {
    fn parse(line: &str) -> Option<Self> {
        const MARKER: &str = "Killed process ";
        let start = line.find(MARKER)?;
        let before = &line[..start];
        if !(before.is_empty() || before.to_ascii_lowercase().contains("out of memory")) {
            return None;
        }
        let rest = &line[start + MARKER.len()..];
        let (pid, rest) = rest.split_once(' ')?;
        if pid.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let rest = rest.strip_prefix('(')?;
        // `comm` may itself contain `)`; the name ends at the `)` followed
        // by a separator or the end of the line.
        let end = rest.char_indices().find_map(|(i, c)| {
            (c == ')' && matches!(rest[i + 1..].chars().next(), None | Some(' ' | ',')))
                .then_some(i)
        })?;
        Some(Self {
            pid: pid.to_owned(),
            comm: rest[..end].to_owned(),
            anon_rss: token_value(line, "anon-rss:"),
            uid: token_value(line, "UID:"),
        })
    }
}

/// Value after `key` up to the next `,` or space.
fn token_value(line: &str, key: &str) -> Option<String> {
    let start = line.find(key)? + key.len();
    let value: String = line[start..]
        .chars()
        .take_while(|c| *c != ',' && !c.is_whitespace())
        .collect();
    (!value.is_empty()).then_some(value)
}

fn unit_name(entry: &JournalEntry) -> Option<String> {
    entry.field("UNIT").or_else(|| entry.field("USER_UNIT"))
}

fn file_name(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::installs::linux::exec::FixedCommandRunner;

    fn fixture(name: &str) -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/installs/linux/journal")
            .join(name);
        std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()))
    }

    fn single(name: &str) -> ReliabilityEvent {
        let batch = JournalReliability::parse_batch(&fixture(name));
        assert_eq!(batch.events.len(), 1, "{name}: {:?}", batch.events);
        batch.events.into_iter().next().unwrap()
    }

    #[test]
    fn coredump_becomes_a_crash_with_troubleshooting_details() {
        let event = single("coredump.jsonl");
        assert_eq!(event.kind, ReliabilityKind::Crash);
        assert_eq!(event.provider, "systemd-coredump");
        assert_eq!(event.app_name, "crashy");
        assert_eq!(event.exe_path.as_deref(), Some("/usr/bin/crashy"));
        assert_eq!(
            event.app_identity_id,
            Some(AppIdentity::derive_id("/usr/bin/crashy", None, None))
        );
        assert_eq!(event.app_version.as_deref(), Some("1.2.3-1.fc41"));
        // COREDUMP_TIMESTAMP (the crash) wins over the time the record was written.
        assert_eq!(event.ts_unix_ms, 1_765_000_000_000);
        assert_eq!(
            event.message.as_deref(),
            Some("Process 4242 (crashy) of user 1000 dumped core.")
        );
        let details = &event.details;
        assert_eq!(details["Signal"], "SIGSEGV");
        assert_eq!(details["Process id"], "4242");
        assert_eq!(details["User id"], "1000");
        assert_eq!(details["Unit"], "user@1000.service");
        assert_eq!(details["Command line"], "/usr/bin/crashy --serve");
        assert_eq!(
            details["Core file"],
            "/var/lib/systemd/coredump/core.crashy.1000.3f1c.4242.1765000000000000.zst"
        );
        assert_eq!(details["Package"], "crashy 1.2.3-1.fc41");
        assert_eq!(details["Boot id"], "3f1c9a7e2b5d4c6e8f0a1b2c3d4e5f60");
        assert!(details["Stack trace"].starts_with("Stack trace of thread 4242:"));
        let cursor =
            "s=6c3e0b1a;i=1a2b;b=3f1c9a7e2b5d4c6e8f0a1b2c3d4e5f60;m=5f5e100;t=643a8b1c00000;x=1";
        assert_eq!(event.source_record_id, stable_record_id(cursor));
    }

    #[test]
    fn failed_units_carry_the_exit_details_and_oom_kill_results_are_out_of_memory() {
        let batch = JournalReliability::parse_batch(&fixture("unit_failed.jsonl"));
        assert_eq!(batch.events.len(), 3, "{:?}", batch.events);

        let failed = &batch.events[0];
        assert_eq!(failed.kind, ReliabilityKind::ServiceFailure);
        assert_eq!(failed.provider, "systemd");
        assert_eq!(failed.app_name, "backup.service");
        assert_eq!(failed.details["Unit"], "backup.service");
        assert_eq!(failed.details["Result"], "exit-code");
        assert_eq!(failed.details["Exit code"], "exited");
        assert_eq!(failed.details["Exit status"], "2");
        assert_eq!(
            failed.message.as_deref(),
            Some("backup.service: Failed with result 'exit-code'.")
        );

        let user = &batch.events[1];
        assert_eq!(user.kind, ReliabilityKind::ServiceFailure);
        assert_eq!(user.app_name, "sync.service");
        assert_eq!(user.details["User id"], "1000");
        assert!(!user.details.contains_key("Exit status"));

        let oom = &batch.events[2];
        assert_eq!(oom.kind, ReliabilityKind::OutOfMemory);
        assert_eq!(oom.details["Result"], "oom-kill");
        assert_eq!(
            batch.cursor.as_deref(),
            Some("s=6c3e0b1a;i=2a05;b=3f1c9a7e2b5d4c6e8f0a1b2c3d4e5f60;m=6a00000;t=643a8b2000000;x=5")
        );
    }

    #[test]
    fn oomd_kills_keep_the_owner_of_user_units_only() {
        let line = |sender: &str, unit_field: &str| {
            format!(
                r#"{{"__CURSOR":"c","__REALTIME_TIMESTAMP":"1765000000000000",{sender},"MESSAGE_ID":"{}","{unit_field}":"app.service"}}"#,
                message_id::UNIT_OOMD_KILL
            )
        };
        let user_manager = r#""_PID":"1310","_UID":"1000","_SYSTEMD_UNIT":"user@1000.service","_SYSTEMD_USER_UNIT":"init.scope""#;
        let user = JournalReliability::parse_line(&line(user_manager, "USER_UNIT")).unwrap();
        assert_eq!(user.details["User id"], "1000");
        let pid1 = r#""_PID":"1","_UID":"0""#;
        let system = JournalReliability::parse_line(&line(pid1, "UNIT")).unwrap();
        assert!(!system.details.contains_key("User id"));
    }

    #[test]
    fn kernel_oom_kills_parse_every_format_once() {
        let batch = JournalReliability::parse_batch(&fixture("oom_kernel.jsonl"));
        let kills: Vec<_> = batch
            .events
            .iter()
            .map(|event| {
                assert_eq!(event.kind, ReliabilityKind::OutOfMemory);
                assert_eq!(event.provider, "kernel");
                (
                    event.app_name.as_str(),
                    event.details["Process id"].as_str(),
                    event
                        .details
                        .get("Memory used (anon-rss)")
                        .map(String::as_str),
                )
            })
            .collect();
        assert_eq!(
            kills,
            vec![
                ("stress-ng", "31337", Some("3981204kB")),
                ("java", "2001", Some("1048576kB")),
                ("old (worker)", "77", Some("512000kB")),
            ]
        );
        assert_eq!(batch.events[0].details["User id"], "1000");
        assert_eq!(batch.events[1].details["Limit"], "Memory cgroup");
    }

    #[test]
    fn kernel_fault_reports_fold_into_one_record_per_report() {
        let batch = JournalReliability::parse_batch(&fixture("oops_kernel.jsonl"));
        let lines: Vec<_> = batch
            .events
            .iter()
            .map(|event| {
                assert_eq!(event.kind, ReliabilityKind::SystemCrash);
                assert_eq!(event.app_name, "Kernel");
                event.details["Kernel message"].as_str()
            })
            .collect();
        assert_eq!(
            lines,
            vec![
                "BUG: kernel NULL pointer dereference, address: 0000000000000008",
                "kernel BUG at mm/slub.c:4321!",
            ]
        );
        assert_eq!(
            batch.events[1].details["Boot id"],
            "7d2e4f6a8b0c1d3e5f708192a3b4c5d6"
        );
    }

    #[test]
    fn unrelated_kernel_and_service_lines_are_ignored() {
        for line in fixture("unrelated.jsonl").lines() {
            assert_eq!(JournalReliability::parse_line(line), None, "{line}");
        }
        let batch = JournalReliability::parse_batch(&fixture("unrelated.jsonl"));
        assert!(batch.events.is_empty());
        assert!(batch.cursor.is_some());
    }

    #[test]
    fn records_from_the_wrong_sender_are_ignored() {
        // A user's own program, and a user service posing as the manager or
        // as systemd-coredump.
        let program = r#""_PID":"4000","_UID":"1000","_COMM":"systemd-coredum","_SYSTEMD_UNIT":"user@1000.service","_SYSTEMD_USER_UNIT":"app.service""#;
        let service = r#""_PID":"900","_UID":"0","_SYSTEMD_UNIT":"evil.service""#;
        let user_coredump = r#""_PID":"4001","_UID":"1000","_SYSTEMD_UNIT":"user@1000.service","_SYSTEMD_USER_UNIT":"systemd-coredump@1.service""#;
        let user_manager = r#""_PID":"1310","_UID":"1000","_SYSTEMD_UNIT":"user@1000.service","_SYSTEMD_USER_UNIT":"init.scope""#;
        let forged = |sender: &str, id: &str, field: &str| {
            format!(
                r#"{{"__CURSOR":"c","__REALTIME_TIMESTAMP":"1765000000000000","_TRANSPORT":"journal",{sender},"MESSAGE_ID":"{id}","{field}":"sshd.service"}}"#
            )
        };
        let unit_ids = [message_id::UNIT_FAILURE_RESULT, message_id::UNIT_OOMD_KILL];
        for sender in [program, service, user_coredump] {
            for field in ["UNIT", "USER_UNIT"] {
                for id in unit_ids.into_iter().chain([message_id::COREDUMP]) {
                    let line = forged(sender, id, field);
                    assert_eq!(JournalReliability::parse_line(&line), None, "{line}");
                }
            }
        }
        // A user manager may not speak for system units.
        for id in unit_ids {
            let line = forged(user_manager, id, "UNIT");
            assert_eq!(JournalReliability::parse_line(&line), None, "{line}");
        }
        let kmsg = r#"{"__CURSOR":"c","__REALTIME_TIMESTAMP":"1765000000000000","_TRANSPORT":"kernel","SYSLOG_FACILITY":"1","MESSAGE":"Out of memory: Killed process 1 (fake)"}"#;
        assert_eq!(JournalReliability::parse_line(kmsg), None);
    }

    #[test]
    fn match_terms_cover_every_tracked_message_id() {
        for id in [
            message_id::COREDUMP,
            message_id::UNIT_FAILURE_RESULT,
            message_id::UNIT_PROCESS_EXIT,
            message_id::UNIT_OOMD_KILL,
        ] {
            assert!(
                MATCHES.contains(&format!("MESSAGE_ID={id}").as_str()),
                "{id}"
            );
        }
    }

    #[test]
    fn parse_line_classifies_a_single_entry() {
        let line = fixture("coredump.jsonl");
        let event = JournalReliability::parse_line(line.lines().next().unwrap()).unwrap();
        assert_eq!(event.kind, ReliabilityKind::Crash);
    }

    fn args(cursor: Option<&str>) -> String {
        let mut args = vec!["journalctl -o json --no-pager".to_owned()];
        args.push(match cursor {
            Some(cursor) => format!("--after-cursor={cursor}"),
            None => "--since=-30d".into(),
        });
        args.push("-n 2000".into());
        args.extend(MATCHES.iter().map(|m| (*m).to_owned()));
        args.join(" ")
    }

    #[tokio::test]
    async fn the_first_read_is_bounded_and_later_reads_continue_after_the_cursor() {
        let runner = FixedCommandRunner::new()
            .with(args(None), fixture("coredump.jsonl"))
            .with(args(Some("c-1")), fixture("unit_failed.jsonl"));
        let journal = JournalReliability::new(Arc::new(runner), true);

        let first = journal.read_after(None).await.unwrap();
        assert_eq!(first.events[0].kind, ReliabilityKind::Crash);

        let next = journal.read_after(Some("c-1")).await.unwrap();
        assert_eq!(next.events.len(), 3);
        assert!(journal.read_after(Some("other")).await.is_err());
    }

    #[tokio::test]
    async fn status_reports_an_unreadable_or_missing_journal() {
        let probe = format!("journalctl {}", PROBE.join(" "));
        let readable = JournalReliability::new(
            Arc::new(FixedCommandRunner::new().with(probe.clone(), fixture("coredump.jsonl"))),
            true,
        );
        assert_eq!(
            readable.status().await.availability,
            SourceAvailability::Available
        );

        // Outside the systemd-journal group journalctl succeeds with nothing.
        let empty =
            JournalReliability::new(Arc::new(FixedCommandRunner::new().with(probe, "")), true);
        assert_eq!(
            empty.status().await.availability,
            SourceAvailability::Unavailable {
                reason: JOURNAL_NOT_READABLE.into()
            }
        );

        let failing = JournalReliability::new(Arc::new(FixedCommandRunner::new()), true);
        assert!(!failing.readable().await);

        let missing = JournalReliability::new(Arc::new(FixedCommandRunner::new()), false);
        assert!(matches!(
            missing.status().await.availability,
            SourceAvailability::Unavailable { reason } if reason.contains("journalctl was not found")
        ));
    }
}
