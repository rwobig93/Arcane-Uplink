//! Unexpected shutdown detection from the journal's boot history.
//!
//! A boot that ended cleanly logs `SD_MESSAGE_JOURNAL_STOP` ("Journal
//! stopped", written by systemd-journald when it is stopped at the end of
//! shutdown) or `SD_MESSAGE_SHUTDOWN` (logged by systemd-logind when it
//! starts a requested power-off or reboot). A previous boot with neither
//! ended by power loss, hard reset, kernel panic or watchdog. Accepting the
//! logind marker too keeps systems with a separate `/var` from being
//! misjudged: there `systemd-journal-flush.service` (`journalctl
//! --smart-relinquish-var`) moves journald back to `/run` before the final
//! stop, so "Journal stopped" may never reach the persistent journal.

use std::path::PathBuf;
use std::sync::Arc;

use serde::Deserialize;
use uplink_proto::installs::{
    PackageSourceKind, ReliabilityEvent, ReliabilityKind, SourceAvailability, SourceStatus,
};

use super::entry::JournalEntry;
use super::journal::is_kernel_fault;
use super::{format_utc, insert, message_id, record, stable_record_id, JOURNAL_NOT_READABLE};
use crate::error::SourceError;
use crate::installs::linux::exec::CommandRunner;

/// Previous boots judged per check, newest first; also the number of
/// evaluated boot ids remembered between checks.
pub const MAX_TRACKED_BOOTS: usize = 50;

/// Boots with fewer entries are too truncated to judge.
const MIN_ENTRIES: usize = 10;

/// Boots that ended longer ago are not reported, matching the first read
/// of the other journal records.
const MAX_AGE_MS: i64 = 30 * 24 * 60 * 60 * 1000;

const NOT_PERSISTENT: &str = "The journal is not persistent, so earlier shutdowns cannot be checked. Create /var/log/journal and restart systemd-journald to keep logs across reboots.";

/// One row of `journalctl --list-boots`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootInfo {
    /// 0 is the current boot, -1 the one before it.
    pub index: i64,
    pub boot_id: String,
    pub first: Option<String>,
    pub last: Option<String>,
}

/// Outcome of one boot history check.
#[derive(Debug, Clone, PartialEq)]
pub struct BootCheck {
    pub status: SourceStatus,
    pub events: Vec<ReliabilityEvent>,
    /// Boot ids judged so far, newest first, capped at [`MAX_TRACKED_BOOTS`].
    pub evaluated: Vec<String>,
}

pub struct JournalBoots {
    runner: Arc<dyn CommandRunner>,
    persistent_dir: PathBuf,
}

impl JournalBoots {
    pub const SOURCE_LABEL: &'static str = "reliability-journal-boots";

    pub fn new(runner: Arc<dyn CommandRunner>) -> Self {
        Self {
            runner,
            persistent_dir: PathBuf::from("/var/log/journal"),
        }
    }

    /// Overrides the directory whose presence marks a persistent journal.
    #[cfg(test)]
    pub fn with_persistent_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.persistent_dir = dir.into();
        self
    }

    pub fn source() -> PackageSourceKind {
        PackageSourceKind::Other(Self::SOURCE_LABEL.into())
    }

    /// Parses `journalctl --list-boots` output. Newer journalctl prints a
    /// JSON array for `-o json` (`index`, `boot_id`, `first_entry`,
    /// `last_entry` in microseconds); older versions ignore `-o` and print
    /// the table, with or without an `IDX` header and with the two times
    /// either space separated or joined by an em dash.
    pub fn parse_boot_list(text: &str) -> Vec<BootInfo> {
        let mut boots = parse_json_list(text)
            .unwrap_or_else(|| text.lines().filter_map(parse_table_row).collect::<Vec<_>>());
        boots.sort_by_key(|boot| boot.index);
        boots
    }

    pub async fn list(&self) -> Result<Vec<BootInfo>, SourceError> {
        let output = self
            .runner
            .run("journalctl", &["--list-boots", "--no-pager", "-o", "json"])
            .await?;
        Ok(Self::parse_boot_list(&output))
    }

    /// Judges previous boots not in `evaluated` and returns their records.
    /// A boot whose journal could not be read is left unjudged so the next
    /// check retries it.
    pub async fn check(&self, evaluated: &[String], now_ms: i64) -> BootCheck {
        let boots = match self.list().await {
            Ok(boots) if !boots.is_empty() => boots,
            Err(error @ SourceError::TimedOut(_)) => {
                return BootCheck {
                    status: status(SourceAvailability::Degraded {
                        reason: error.to_string(),
                    }),
                    events: Vec::new(),
                    evaluated: evaluated.to_vec(),
                };
            }
            _ => return self.unavailable(JOURNAL_NOT_READABLE, evaluated),
        };
        if boots.len() == 1 && !self.persistent_dir.is_dir() {
            return self.unavailable(NOT_PERSISTENT, evaluated);
        }
        let mut events = Vec::new();
        let mut judged = Vec::new();
        let mut stalled = None;
        let previous = boots
            .iter()
            .rev()
            .filter(|boot| boot.index < 0)
            .take(MAX_TRACKED_BOOTS);
        for boot in previous {
            if evaluated.contains(&boot.boot_id) {
                judged.push(boot.boot_id.clone());
                continue;
            }
            // After one timeout the remaining boots wait for the next check.
            if stalled.is_some() {
                continue;
            }
            match self.judge(boot, now_ms).await {
                Ok(outcome) => {
                    judged.push(boot.boot_id.clone());
                    events.extend(outcome);
                }
                Err(error @ SourceError::TimedOut(_)) => stalled = Some(error.to_string()),
                Err(_) => {}
            }
        }
        BootCheck {
            status: status(match stalled {
                Some(reason) => SourceAvailability::Degraded { reason },
                None => SourceAvailability::Available,
            }),
            events,
            evaluated: judged,
        }
    }

    fn unavailable(&self, reason: &str, evaluated: &[String]) -> BootCheck {
        BootCheck {
            status: status(SourceAvailability::Unavailable {
                reason: reason.into(),
            }),
            events: Vec::new(),
            evaluated: evaluated.to_vec(),
        }
    }

    /// `Ok(None)` when the boot ended cleanly or cannot be judged.
    async fn judge(
        &self,
        boot: &BootInfo,
        now_ms: i64,
    ) -> Result<Option<ReliabilityEvent>, SourceError> {
        let id = boot.boot_id.as_str();
        let tail = self
            .run_boot(id, &["-n", &MIN_ENTRIES.to_string(), "--reverse"])
            .await?;
        // Fewer entries than asked for (none at all once the journal was
        // vacuumed past this boot's end) is too little to judge.
        if tail.len() < MIN_ENTRIES {
            return Ok(None);
        }
        let Some(last_ms) = tail.iter().filter_map(JournalEntry::realtime_ms).max() else {
            return Ok(None);
        };
        if now_ms - last_ms > MAX_AGE_MS {
            return Ok(None);
        }
        let stop = format!("MESSAGE_ID={}", message_id::JOURNAL_STOP);
        let shutdown = format!("MESSAGE_ID={}", message_id::SHUTDOWN);
        let markers = self.run_boot(id, &["-n", "1", &stop, &shutdown]).await?;
        if !markers.is_empty() {
            return Ok(None);
        }
        let kernel = self
            .run_boot(
                id,
                &[
                    "_TRANSPORT=kernel",
                    "PRIORITY=0",
                    "PRIORITY=1",
                    "PRIORITY=2",
                    "PRIORITY=3",
                    "PRIORITY=4",
                ],
            )
            .await?;
        let kernel_fault = kernel.iter().any(|entry| {
            entry
                .field("MESSAGE")
                .is_some_and(|message| is_kernel_fault(message.trim_start()))
        });

        let mut event = record(
            ReliabilityKind::UnexpectedShutdown,
            "System".into(),
            "systemd-journald",
            last_ms,
            stable_record_id(id),
        );
        event.message = Some("The system stopped without a clean shutdown.".into());
        let details = &mut event.details;
        insert(details, "Boot id", Some(id.to_owned()));
        insert(details, "Boot started", boot.first.clone());
        insert(details, "Last entry", Some(format_utc(last_ms)));
        insert(
            details,
            "Kernel panic seen",
            Some(if kernel_fault { "Yes" } else { "No" }.into()),
        );
        Ok(Some(event))
    }

    async fn run_boot(
        &self,
        boot_id: &str,
        extra: &[&str],
    ) -> Result<Vec<JournalEntry>, SourceError> {
        let mut args = vec!["-b", boot_id, "-o", "json", "--no-pager"];
        args.extend_from_slice(extra);
        let output = self.runner.run("journalctl", &args).await?;
        Ok(JournalEntry::parse_all(&output))
    }
}

fn status(availability: SourceAvailability) -> SourceStatus {
    SourceStatus {
        source: JournalBoots::source(),
        availability,
        live_changes: false,
    }
}

#[derive(Deserialize)]
struct JsonBoot {
    index: i64,
    boot_id: String,
    first_entry: Option<i64>,
    last_entry: Option<i64>,
}

fn parse_json_list(text: &str) -> Option<Vec<BootInfo>> {
    let boots: Vec<JsonBoot> = serde_json::from_str(text.trim()).ok()?;
    Some(
        boots
            .into_iter()
            .filter(|boot| is_boot_id(&boot.boot_id))
            .map(|boot| BootInfo {
                index: boot.index,
                boot_id: boot.boot_id,
                first: boot.first_entry.map(|usec| format_utc(usec / 1000)),
                last: boot.last_entry.map(|usec| format_utc(usec / 1000)),
            })
            .collect(),
    )
}

fn parse_table_row(line: &str) -> Option<BootInfo> {
    let mut tokens = line.split_whitespace();
    let index = tokens.next()?.parse::<i64>().ok()?;
    let boot_id = tokens.next().filter(|id| is_boot_id(id))?.to_owned();
    let rest: Vec<&str> = tokens.collect();
    let joined = rest.join(" ");
    let (first, last) = match joined.split_once('\u{2014}') {
        Some((first, last)) => (first.trim().to_owned(), last.trim().to_owned()),
        None if rest.len().is_multiple_of(2) => {
            let (first, last) = rest.split_at(rest.len() / 2);
            (first.join(" "), last.join(" "))
        }
        None => (joined, String::new()),
    };
    let non_empty = |text: String| (!text.is_empty()).then_some(text);
    Some(BootInfo {
        index,
        boot_id,
        first: non_empty(first),
        last: non_empty(last),
    })
}

fn is_boot_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::installs::linux::exec::FixedCommandRunner;

    const CURRENT: &str = "e5a1c2d3b4f5061728394a5b6c7d8e9f";
    const CLEAN: &str = "3f1c9a7e2b5d4c6e8f0a1b2c3d4e5f60";
    const CRASHED: &str = "7d2e4f6a8b0c1d3e5f708192a3b4c5d6";
    const SHORT: &str = "0a1b2c3d4e5f60718293a4b5c6d7e8f9";
    /// Last entry of the fixture boots' tails.
    const LAST_MS: i64 = 1_765_004_400_000;

    fn fixture(name: &str) -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/installs/linux/journal")
            .join(name);
        std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()))
    }

    fn key(boot: &str, extra: &str) -> String {
        format!("journalctl -b {boot} -o json --no-pager {extra}")
    }

    const LIST: &str = "journalctl --list-boots --no-pager -o json";
    const TAIL: &str = "-n 10 --reverse";
    const MARKERS: &str =
        "-n 1 MESSAGE_ID=d93fb3c9c24d451a97cea615ce59c00b MESSAGE_ID=98268866d1d54a499c4e98921d93bc40";
    const KERNEL: &str = "_TRANSPORT=kernel PRIORITY=0 PRIORITY=1 PRIORITY=2 PRIORITY=3 PRIORITY=4";

    /// A journal with a clean boot, a crashed boot and a truncated boot.
    fn runner() -> FixedCommandRunner {
        FixedCommandRunner::new()
            .with(LIST, fixture("list_boots.txt"))
            .with(key(CLEAN, TAIL), fixture("boot_tail.jsonl"))
            .with(key(CLEAN, MARKERS), fixture("boot_clean.jsonl"))
            .with(key(CRASHED, TAIL), fixture("boot_tail.jsonl"))
            .with(key(CRASHED, MARKERS), "")
            .with(key(CRASHED, KERNEL), fixture("oops_kernel.jsonl"))
            .with(key(SHORT, TAIL), fixture("boot_short.jsonl"))
    }

    fn boots(runner: FixedCommandRunner) -> JournalBoots {
        JournalBoots::new(Arc::new(runner)).with_persistent_dir(env!("CARGO_MANIFEST_DIR"))
    }

    #[test]
    fn parses_the_table_with_and_without_a_header() {
        let boots = JournalBoots::parse_boot_list(&fixture("list_boots.txt"));
        assert_eq!(
            boots
                .iter()
                .map(|b| (b.index, b.boot_id.as_str()))
                .collect::<Vec<_>>(),
            vec![(-3, SHORT), (-2, CRASHED), (-1, CLEAN), (0, CURRENT)]
        );
        assert_eq!(
            boots[1].first.as_deref(),
            Some("Sat 2025-12-06 06:00:01 UTC")
        );
        assert_eq!(
            boots[1].last.as_deref(),
            Some("Sat 2025-12-06 07:00:00 UTC")
        );

        let legacy = JournalBoots::parse_boot_list(&fixture("list_boots_legacy.txt"));
        assert_eq!(legacy.len(), 2);
        assert_eq!(legacy[0].index, -1);
        assert_eq!(legacy[0].boot_id, CLEAN);
        assert_eq!(
            legacy[0].first.as_deref(),
            Some("Fri 2025-12-05 08:00:00 CET")
        );
        assert_eq!(
            legacy[0].last.as_deref(),
            Some("Fri 2025-12-05 22:10:00 CET")
        );
    }

    #[test]
    fn parses_the_json_list() {
        let boots = JournalBoots::parse_boot_list(&fixture("list_boots.json"));
        assert_eq!(boots.len(), 2);
        assert_eq!(boots[0].index, -1);
        assert_eq!(boots[0].boot_id, CRASHED);
        assert_eq!(boots[0].first.as_deref(), Some("2025-12-06 06:00:01 UTC"));
        assert_eq!(boots[1].index, 0);
    }

    #[tokio::test]
    async fn only_a_boot_without_a_shutdown_marker_is_reported() {
        let check = boots(runner()).check(&[], LAST_MS + 1_000).await;
        assert_eq!(check.status.availability, SourceAvailability::Available);
        assert_eq!(check.events.len(), 1, "{:?}", check.events);

        let event = &check.events[0];
        assert_eq!(event.kind, ReliabilityKind::UnexpectedShutdown);
        assert_eq!(event.provider, "systemd-journald");
        assert_eq!(event.app_name, "System");
        assert_eq!(event.ts_unix_ms, LAST_MS);
        assert_eq!(event.source_record_id, stable_record_id(CRASHED));
        assert_eq!(event.details["Boot id"], CRASHED);
        assert_eq!(event.details["Boot started"], "Sat 2025-12-06 06:00:01 UTC");
        assert_eq!(event.details["Last entry"], "2025-12-06 07:00:00 UTC");
        assert_eq!(event.details["Kernel panic seen"], "Yes");

        // The short boot is judged (as too short) and the current one skipped.
        assert_eq!(check.evaluated, vec![CLEAN, CRASHED, SHORT]);
    }

    #[tokio::test]
    async fn evaluated_boots_are_not_judged_again() {
        let evaluated = vec![CLEAN.to_owned(), CRASHED.to_owned(), SHORT.to_owned()];
        // Only the list is available: any per-boot query would fail the check.
        let runner = FixedCommandRunner::new().with(LIST, fixture("list_boots.txt"));
        let check = boots(runner).check(&evaluated, LAST_MS).await;
        assert!(check.events.is_empty());
        assert_eq!(check.evaluated, evaluated);
    }

    #[tokio::test]
    async fn unreadable_boots_are_retried_on_the_next_check() {
        let runner = FixedCommandRunner::new()
            .with(LIST, fixture("list_boots.txt"))
            .with(key(CLEAN, TAIL), fixture("boot_tail.jsonl"))
            .with(key(CLEAN, MARKERS), fixture("boot_clean.jsonl"));
        let check = boots(runner).check(&[], LAST_MS).await;
        assert!(check.events.is_empty());
        assert_eq!(check.evaluated, vec![CLEAN]);
    }

    #[tokio::test]
    async fn boots_older_than_the_window_are_not_reported() {
        let check = boots(runner()).check(&[], LAST_MS + MAX_AGE_MS + 1).await;
        assert!(check.events.is_empty());
        assert_eq!(check.evaluated.len(), 3);
    }

    #[tokio::test]
    async fn a_volatile_journal_is_unavailable_and_reports_nothing() {
        let single = format!(
            "IDX BOOT ID                          FIRST ENTRY                 LAST ENTRY\n  0 {CURRENT} Sun 2025-12-07 08:00:00 UTC Sun 2025-12-07 09:00:00 UTC\n"
        );
        let runner = FixedCommandRunner::new().with(LIST, single);
        let boots = JournalBoots::new(Arc::new(runner)).with_persistent_dir(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("no-such-dir"),
        );
        let previous = vec![CLEAN.to_owned()];
        let check = boots.check(&previous, LAST_MS).await;
        assert_eq!(
            check.status.availability,
            SourceAvailability::Unavailable {
                reason: NOT_PERSISTENT.into()
            }
        );
        assert!(check.events.is_empty());
        assert_eq!(check.evaluated, previous);
    }

    #[tokio::test]
    async fn an_unreadable_journal_is_unavailable() {
        let check = boots(FixedCommandRunner::new()).check(&[], LAST_MS).await;
        assert_eq!(
            check.status.availability,
            SourceAvailability::Unavailable {
                reason: JOURNAL_NOT_READABLE.into()
            }
        );
        let empty = boots(FixedCommandRunner::new().with(LIST, ""))
            .check(&[], LAST_MS)
            .await;
        assert!(matches!(
            empty.status.availability,
            SourceAvailability::Unavailable { .. }
        ));
    }
}
