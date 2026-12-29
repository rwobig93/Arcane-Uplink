//! Linux reliability records from the systemd journal: crashes, failed
//! units, out-of-memory kills, kernel faults ([`journal`]) and unexpected
//! shutdowns ([`boots`]). Both read through `journalctl`, which needs the
//! service account in the `systemd-journal` group.

mod boots;
mod entry;
mod journal;

use std::collections::BTreeMap;
use std::sync::Arc;

use parking_lot::RwLock;
use uplink_proto::installs::{ReliabilityEvent, ReliabilityKind, SourceAvailability, SourceStatus};

pub use self::boots::JournalBoots;
pub use self::journal::JournalReliability;

use super::exec::{command_exists, CommandRunner, SystemCommandRunner};
use crate::error::SourceError;
use crate::installs::common::InstallsPersistence;

const JOURNAL_NOT_READABLE: &str =
    "The journal is not readable by the service account. Add it to the systemd-journal group.";

/// systemd journal `MESSAGE_ID`s, from `src/systemd/sd-messages.h` and
/// `catalog/systemd.catalog.in` in the systemd sources.
mod message_id {
    /// `SD_MESSAGE_COREDUMP`: systemd-coredump caught a crashing process.
    pub const COREDUMP: &str = "fc2e22bc6ee647b6b90729ab34a250b1";
    /// `SD_MESSAGE_UNIT_FAILURE_RESULT`: "Unit failed", carries `UNIT_RESULT`.
    /// (`be02cf6855d2428ba40df7e9d022f03d` is the start-job failure, which
    /// carries `JOB_RESULT` and repeats this one for services.)
    pub const UNIT_FAILURE_RESULT: &str = "d9b373ed55a64feb8242e02dbe79a49c";
    /// `SD_MESSAGE_UNIT_PROCESS_EXIT`: a unit process exited, with
    /// `EXIT_CODE` and `EXIT_STATUS`.
    pub const UNIT_PROCESS_EXIT: &str = "98e322203f7a4ed290d09fe03c09fe15";
    /// `SD_MESSAGE_UNIT_OOMD_KILL`: systemd-oomd killed a unit's processes.
    pub const UNIT_OOMD_KILL: &str = "d989611b15e44c9dbf31e3c81256e4ed";
    /// `SD_MESSAGE_JOURNAL_STOP`: "Journal stopped".
    pub const JOURNAL_STOP: &str = "d93fb3c9c24d451a97cea615ce59c00b";
    /// `SD_MESSAGE_SHUTDOWN`: "System shutdown initiated" (systemd-logind).
    pub const SHUTDOWN: &str = "98268866d1d54a499c4e98921d93bc40";
}

/// Stable 63-bit record id (FNV-1a 64 with the top bit cleared so it fits
/// the store's signed integer column). `DefaultHasher` is not stable across
/// Rust releases, and the id must not change between agent versions.
pub fn stable_record_id(key: &str) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let hash = key.bytes().fold(OFFSET_BASIS, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(PRIME)
    });
    hash & (u64::MAX >> 1)
}

fn record(
    kind: ReliabilityKind,
    app_name: String,
    provider: &str,
    ts_unix_ms: i64,
    source_record_id: u64,
) -> ReliabilityEvent {
    ReliabilityEvent {
        kind,
        app_name,
        app_identity_id: None,
        exe_path: None,
        app_version: None,
        ts_unix_ms,
        source_record_id,
        provider: provider.into(),
        message: None,
        details: BTreeMap::new(),
    }
}

fn insert(details: &mut BTreeMap<String, String>, key: &str, value: Option<String>) {
    if let Some(value) = value.filter(|value| !value.is_empty()) {
        details.insert(key.to_owned(), value);
    }
}

/// `YYYY-MM-DD HH:MM:SS UTC` for detail values.
fn format_utc(ms: i64) -> String {
    let format =
        time::macros::format_description!("[year]-[month]-[day] [hour]:[minute]:[second] UTC");
    time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
        .ok()
        .and_then(|at| at.format(&format).ok())
        .unwrap_or_else(|| ms.to_string())
}

/// Reads both journal sources into the store and reports their status.
pub struct ReliabilityMonitor {
    journal: JournalReliability,
    boots: JournalBoots,
    /// Result of the last boot history check; `None` until the first one.
    boots_status: RwLock<Option<SourceStatus>>,
}

impl ReliabilityMonitor {
    pub fn new(journal: JournalReliability, boots: JournalBoots) -> Self {
        Self {
            journal,
            boots,
            boots_status: RwLock::new(None),
        }
    }

    pub fn system() -> Self {
        let runner: Arc<dyn CommandRunner> = Arc::new(SystemCommandRunner);
        Self::new(
            JournalReliability::new(runner.clone(), command_exists("journalctl")),
            JournalBoots::new(runner),
        )
    }

    /// False on systems without `journalctl` (no systemd journal to read).
    pub fn enabled(&self) -> bool {
        self.journal.present()
    }

    /// Records journal entries after the saved cursor and advances it once
    /// they are stored. Returns true when the read was full, so the caller
    /// should read again at once.
    pub async fn sync_journal(&self, store: &dyn InstallsPersistence) -> bool {
        let source = JournalReliability::source();
        let cursor = store.load_cursor(&source).await.ok().flatten();
        let batch = match self.journal.read_after(cursor.as_deref()).await {
            Ok(batch) => batch,
            // A slow journal has not rejected the cursor.
            Err(SourceError::TimedOut(_)) => return false,
            // A cursor the journal no longer accepts (journal deleted or
            // rebuilt) would block every later read; start over instead.
            // Stored records are unique per (provider, record id).
            Err(_) if cursor.is_some() && self.journal.readable().await => {
                match self.journal.read_after(None).await {
                    Ok(batch) => batch,
                    Err(_) => return false,
                }
            }
            Err(_) => return false,
        };
        let full = batch.is_full();
        let events = batch.events;
        if !events.is_empty() && store.record_reliability(events).await.is_err() {
            return false;
        }
        match batch.cursor {
            Some(cursor) => store.save_cursor(&source, cursor).await.is_ok() && full,
            None => false,
        }
    }

    /// Judges previous boots not judged before and records unexpected
    /// shutdowns.
    pub async fn sync_boots(&self, store: &dyn InstallsPersistence, now_ms: i64) {
        let source = JournalBoots::source();
        let evaluated: Vec<String> = store
            .load_cursor(&source)
            .await
            .ok()
            .flatten()
            .map(|saved| saved.lines().map(str::to_owned).collect())
            .unwrap_or_default();
        let check = self.boots.check(&evaluated, now_ms).await;
        *self.boots_status.write() = Some(check.status);
        if !check.events.is_empty() && store.record_reliability(check.events).await.is_err() {
            return;
        }
        if check.evaluated != evaluated {
            let _ = store.save_cursor(&source, check.evaluated.join("\n")).await;
        }
    }

    /// The journal source status, probed now, and the boot history status
    /// once it was checked.
    pub async fn statuses(&self) -> Vec<SourceStatus> {
        let mut statuses = vec![self.journal.status().await];
        statuses.extend(self.boots_status.read().clone());
        statuses
    }

    /// Reliability is available when the journal records can be read; the
    /// boot history has its own status.
    pub fn available(statuses: &[SourceStatus]) -> bool {
        let journal = JournalReliability::source();
        statuses.iter().any(|status| {
            status.source == journal && status.availability == SourceAvailability::Available
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::PersistError;
    use crate::installs::linux::exec::FixedCommandRunner;
    use std::collections::HashMap;
    use tokio::sync::Mutex;
    use uplink_proto::installs::{InstallEvent, PackageRecord, PackageSourceKind};
    use uplink_proto::query::EventQuery;

    #[test]
    fn record_ids_are_pinned_fnv1a_values_without_the_top_bit() {
        // FNV-1a 64 reference vectors: "" = cbf29ce484222325,
        // "a" = af63dc4c8601ec8c, "foobar" = 85944171f73967e8.
        assert_eq!(stable_record_id(""), 0x4bf2_9ce4_8422_2325);
        assert_eq!(stable_record_id("a"), 0x2f63_dc4c_8601_ec8c);
        assert_eq!(stable_record_id("foobar"), 0x0594_4171_f739_67e8);
        assert!(i64::try_from(stable_record_id("s=1;i=2;b=3;m=4;t=5;x=6")).is_ok());
    }

    #[test]
    fn utc_details_are_formatted_in_utc() {
        assert_eq!(format_utc(1_765_004_400_000), "2025-12-06 07:00:00 UTC");
    }

    /// Store with per-source cursors and duplicate-free reliability rows.
    #[derive(Default)]
    struct MemoryStore {
        cursors: Mutex<HashMap<String, String>>,
        reliability: Mutex<Vec<ReliabilityEvent>>,
    }

    #[async_trait::async_trait]
    impl InstallsPersistence for MemoryStore {
        async fn record_events(&self, _events: Vec<InstallEvent>) -> Result<(), PersistError> {
            Ok(())
        }
        async fn query_events(
            &self,
            _query: EventQuery,
            _source: Option<PackageSourceKind>,
        ) -> Result<Vec<InstallEvent>, PersistError> {
            Ok(Vec::new())
        }
        async fn load_inventory(
            &self,
            _source: &PackageSourceKind,
        ) -> Result<Vec<PackageRecord>, PersistError> {
            Ok(Vec::new())
        }
        async fn save_inventory(
            &self,
            _source: &PackageSourceKind,
            _records: Vec<PackageRecord>,
        ) -> Result<(), PersistError> {
            Ok(())
        }
        async fn load_cursor(
            &self,
            source: &PackageSourceKind,
        ) -> Result<Option<String>, PersistError> {
            Ok(self.cursors.lock().await.get(source.label()).cloned())
        }
        async fn save_cursor(
            &self,
            source: &PackageSourceKind,
            cursor: String,
        ) -> Result<(), PersistError> {
            self.cursors
                .lock()
                .await
                .insert(source.label().to_owned(), cursor);
            Ok(())
        }
        async fn record_reliability(
            &self,
            events: Vec<ReliabilityEvent>,
        ) -> Result<(), PersistError> {
            let mut stored = self.reliability.lock().await;
            for event in events {
                let duplicate = stored.iter().any(|existing| {
                    existing.provider == event.provider
                        && existing.source_record_id == event.source_record_id
                });
                if !duplicate {
                    stored.push(event);
                }
            }
            Ok(())
        }
    }

    fn fixture(name: &str) -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/installs/linux/journal")
            .join(name);
        std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()))
    }

    const MATCHES: &str = "MESSAGE_ID=fc2e22bc6ee647b6b90729ab34a250b1 MESSAGE_ID=d9b373ed55a64feb8242e02dbe79a49c MESSAGE_ID=98e322203f7a4ed290d09fe03c09fe15 MESSAGE_ID=d989611b15e44c9dbf31e3c81256e4ed + _TRANSPORT=kernel PRIORITY=0 PRIORITY=1 PRIORITY=2 PRIORITY=3 PRIORITY=4";
    const COREDUMP_CURSOR: &str =
        "s=6c3e0b1a;i=1a2b;b=3f1c9a7e2b5d4c6e8f0a1b2c3d4e5f60;m=5f5e100;t=643a8b1c00000;x=1";

    fn monitor(runner: FixedCommandRunner) -> ReliabilityMonitor {
        let runner: Arc<dyn CommandRunner> = Arc::new(runner);
        ReliabilityMonitor::new(
            JournalReliability::new(runner.clone(), true),
            JournalBoots::new(runner).with_persistent_dir(env!("CARGO_MANIFEST_DIR")),
        )
    }

    #[tokio::test]
    async fn journal_sync_stores_records_once_and_resumes_from_the_saved_cursor() {
        let first = format!("journalctl -o json --no-pager --since=-30d -n 2000 {MATCHES}");
        let next = format!(
            "journalctl -o json --no-pager --after-cursor={COREDUMP_CURSOR} -n 2000 {MATCHES}"
        );
        let monitor = monitor(
            FixedCommandRunner::new()
                .with(first, fixture("coredump.jsonl"))
                .with(next, ""),
        );
        let store = MemoryStore::default();

        monitor.sync_journal(&store).await;
        assert_eq!(store.reliability.lock().await.len(), 1);
        assert_eq!(
            store
                .cursors
                .lock()
                .await
                .get(JournalReliability::SOURCE_LABEL),
            Some(&COREDUMP_CURSOR.to_owned())
        );

        // The second poll reads after the cursor (an empty result) and keeps it.
        monitor.sync_journal(&store).await;
        assert_eq!(store.reliability.lock().await.len(), 1);
        assert_eq!(
            store
                .cursors
                .lock()
                .await
                .get(JournalReliability::SOURCE_LABEL),
            Some(&COREDUMP_CURSOR.to_owned())
        );
    }

    #[tokio::test]
    async fn a_full_read_asks_for_another_one_at_once() {
        let first = format!("journalctl -o json --no-pager --since=-30d -n 2000 {MATCHES}");
        let line = fixture("coredump.jsonl");
        let full = monitor(
            FixedCommandRunner::new()
                .with(first.clone(), format!("{}\n", line.trim_end()).repeat(2000)),
        );
        assert!(full.sync_journal(&MemoryStore::default()).await);

        let partial = monitor(FixedCommandRunner::new().with(first, line));
        assert!(!partial.sync_journal(&MemoryStore::default()).await);
    }

    #[tokio::test]
    async fn a_rejected_cursor_restarts_from_the_bounded_first_read() {
        let first = format!("journalctl -o json --no-pager --since=-30d -n 2000 {MATCHES}");
        let probe = "journalctl -o json -n 1 --no-pager _PID=1 + _TRANSPORT=kernel";
        let monitor = monitor(
            FixedCommandRunner::new()
                .with(first, fixture("coredump.jsonl"))
                .with(probe, fixture("coredump.jsonl")),
        );
        let store = MemoryStore::default();
        store.cursors.lock().await.insert(
            JournalReliability::SOURCE_LABEL.to_owned(),
            "stale".to_owned(),
        );

        monitor.sync_journal(&store).await;
        assert_eq!(store.reliability.lock().await.len(), 1);
        assert_eq!(
            store
                .cursors
                .lock()
                .await
                .get(JournalReliability::SOURCE_LABEL),
            Some(&COREDUMP_CURSOR.to_owned())
        );
    }

    #[tokio::test]
    async fn boot_sync_records_each_unexpected_shutdown_once() {
        let crashed = "7d2e4f6a8b0c1d3e5f708192a3b4c5d6";
        let clean = "3f1c9a7e2b5d4c6e8f0a1b2c3d4e5f60";
        let short = "0a1b2c3d4e5f60718293a4b5c6d7e8f9";
        let boot = |id: &str, extra: &str| format!("journalctl -b {id} -o json --no-pager {extra}");
        let markers = "-n 1 MESSAGE_ID=d93fb3c9c24d451a97cea615ce59c00b MESSAGE_ID=98268866d1d54a499c4e98921d93bc40";
        let runner = FixedCommandRunner::new()
            .with(
                "journalctl --list-boots --no-pager -o json",
                fixture("list_boots.txt"),
            )
            .with(boot(clean, "-n 10 --reverse"), fixture("boot_tail.jsonl"))
            .with(boot(clean, markers), fixture("boot_clean.jsonl"))
            .with(boot(crashed, "-n 10 --reverse"), fixture("boot_tail.jsonl"))
            .with(boot(crashed, markers), "")
            .with(
                boot(
                    crashed,
                    "_TRANSPORT=kernel PRIORITY=0 PRIORITY=1 PRIORITY=2 PRIORITY=3 PRIORITY=4",
                ),
                "",
            )
            .with(boot(short, "-n 10 --reverse"), fixture("boot_short.jsonl"));
        let monitor = monitor(runner);
        let store = MemoryStore::default();
        assert_eq!(monitor.statuses().await.len(), 1);

        monitor.sync_boots(&store, 1_765_004_500_000).await;
        monitor.sync_boots(&store, 1_765_004_600_000).await;

        let stored = store.reliability.lock().await;
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].kind, ReliabilityKind::UnexpectedShutdown);
        assert_eq!(stored[0].details["Kernel panic seen"], "No");
        assert_eq!(
            store.cursors.lock().await.get(JournalBoots::SOURCE_LABEL),
            Some(&format!("{clean}\n{crashed}\n{short}"))
        );
        let statuses = monitor.statuses().await;
        assert_eq!(statuses.len(), 2);
        assert_eq!(statuses[1].source, JournalBoots::source());
        assert_eq!(statuses[1].availability, SourceAvailability::Available);
    }

    #[test]
    fn availability_follows_only_the_journal_records_source() {
        let status = |source: PackageSourceKind, availability| SourceStatus {
            source,
            availability,
            live_changes: false,
        };
        let unavailable = SourceAvailability::Unavailable { reason: "x".into() };
        assert!(ReliabilityMonitor::available(&[
            status(JournalReliability::source(), SourceAvailability::Available),
            status(JournalBoots::source(), unavailable.clone()),
        ]));
        assert!(!ReliabilityMonitor::available(&[
            status(JournalReliability::source(), unavailable),
            status(JournalBoots::source(), SourceAvailability::Available),
        ]));
    }
}
