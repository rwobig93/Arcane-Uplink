//! dpkg/apt backend: tails `/var/log/dpkg.log` for `install`/`upgrade`/
//! `remove`/`purge` lines, backfilling rotated `.1` (plain) and `.N.gz`
//! (compressed) files in oldest-first order on first read, then resuming
//! from a persisted byte offset into the live file. `/var/log/apt/
//! history.log` is parsed separately to attach `Commandline:`/
//! `Requested-By:` context to events whose timestamp falls inside a history
//! transaction's `[Start-Date, End-Date]` window.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use time::macros::format_description;
use time::PrimitiveDateTime;
use tokio::sync::Notify;
use uplink_proto::installs::{
    InstallEvent, InstallEventKind, PackageKey, PackageRecord, PackageSourceKind,
    SourceAvailability, SourceStatus, TimestampPrecision,
};
use uplink_proto::query::UnixMs;

use super::exec::{command_exists, CommandRunner, SystemCommandRunner};
use super::watch::FileWatcher;
use crate::error::SourceError;
use crate::installs::common::source::{ChangeStrategy, JournalBatch, PackageSource};
use crate::installs::common::PackageIdentity;

const DEFAULT_LOG_PATH: &str = "/var/log/dpkg.log";
const DEFAULT_HISTORY_PATH: &str = "/var/log/apt/history.log";

pub struct DpkgSource {
    log_path: PathBuf,
    history_path: PathBuf,
    runner: Arc<dyn CommandRunner>,
    signal: Arc<Notify>,
    watching: bool,
}

impl DpkgSource {
    pub fn new() -> Self {
        Self::with_paths(
            PathBuf::from(DEFAULT_LOG_PATH),
            PathBuf::from(DEFAULT_HISTORY_PATH),
        )
    }

    pub fn with_paths(log_path: PathBuf, history_path: PathBuf) -> Self {
        let signal = Arc::new(Notify::new());
        let watching = FileWatcher::watch(std::slice::from_ref(&log_path), signal.clone()).is_ok();
        Self {
            log_path,
            history_path,
            runner: Arc::new(SystemCommandRunner),
            signal,
            watching,
        }
    }

    #[cfg(test)]
    fn with_runner(mut self, runner: Arc<dyn CommandRunner>) -> Self {
        self.runner = runner;
        self
    }
}

impl Default for DpkgSource {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl PackageSource for DpkgSource {
    fn kind(&self) -> PackageSourceKind {
        PackageSourceKind::Dpkg
    }

    fn detect(&self) -> SourceStatus {
        let available = command_exists("dpkg") || self.log_path.exists();
        SourceStatus {
            source: self.kind(),
            availability: if available {
                SourceAvailability::Available
            } else {
                SourceAvailability::Unavailable {
                    reason: "dpkg not found and no dpkg.log present".into(),
                }
            },
            live_changes: self.watching,
        }
    }

    fn strategy(&self) -> ChangeStrategy {
        ChangeStrategy::Journal
    }

    async fn inventory(&self) -> Result<Vec<PackageRecord>, SourceError> {
        let output = self
            .runner
            .run(
                "dpkg-query",
                &[
                    "-W",
                    "-f=${Package}\t${Version}\t${Architecture}\t${Status}\t${Installed-Size}\n",
                ],
            )
            .await?;
        Ok(parse_inventory(&output))
    }

    async fn read_journal(&self, cursor: Option<&str>) -> Result<JournalBatch, SourceError> {
        let log_path = self.log_path.clone();
        let history_path = self.history_path.clone();
        let cursor = cursor.map(str::to_string);
        tokio::task::spawn_blocking(move || {
            read_journal_blocking(&log_path, &history_path, cursor.as_deref())
        })
        .await
        .map_err(|err| SourceError::Io(err.to_string()))?
    }

    fn change_signal(&self) -> Option<Arc<Notify>> {
        Some(self.signal.clone())
    }
}

fn parse_inventory(output: &str) -> Vec<PackageRecord> {
    output
        .lines()
        .filter_map(|line| {
            let mut cols = line.split('\t');
            let name = cols.next()?;
            let version = cols.next()?;
            let arch = cols.next()?;
            let status = cols.next()?;
            if !status.trim().ends_with("installed") {
                return None;
            }
            let kind = PackageSourceKind::Dpkg;
            let mut record = PackageRecord::new(PackageKey::source_name(&kind, name), name, kind);
            record.version = Some(version.to_string());
            record.extra.insert("arch".into(), arch.to_string());
            // `Installed-Size` is KiB and blank when the control file omits it.
            record.size_bytes = cols
                .next()
                .and_then(|kib| kib.trim().parse::<u64>().ok())
                .map(|kib| kib * 1024);
            PackageIdentity::attach(&mut record);
            Some(record)
        })
        .collect()
}

struct RawChange {
    ts_unix_ms: UnixMs,
    package: String,
    arch: Option<String>,
    old_version: Option<String>,
    new_version: Option<String>,
    kind: InstallEventKind,
    purge: bool,
}

fn none_or(value: &str) -> Option<String> {
    if value == "<none>" {
        None
    } else {
        Some(value.to_string())
    }
}

fn split_pkg_arch(field: &str) -> (String, Option<String>) {
    match field.rsplit_once(':') {
        Some((name, arch)) => (name.to_string(), Some(arch.to_string())),
        None => (field.to_string(), None),
    }
}

fn parse_timestamp(date: &str, time_of_day: &str) -> Option<UnixMs> {
    const FORMAT: &[time::format_description::FormatItem<'_>] =
        format_description!("[year]-[month]-[day] [hour]:[minute]:[second]");
    let combined = format!("{date} {time_of_day}");
    let dt = PrimitiveDateTime::parse(&combined, FORMAT).ok()?;
    Some(dt.assume_utc().unix_timestamp() * 1000)
}

fn parse_line(line: &str) -> Option<RawChange> {
    let mut top = line.trim().splitn(3, ' ');
    let date = top.next()?;
    let time_of_day = top.next()?;
    let rest = top.next()?;
    let ts_unix_ms = parse_timestamp(date, time_of_day)?;

    let mut fields = rest.split_whitespace();
    let action = fields.next()?;
    match action {
        "install" => {
            let pkg_arch = fields.next()?;
            let old = fields.next()?;
            let new = fields.next()?;
            let (package, arch) = split_pkg_arch(pkg_arch);
            Some(RawChange {
                ts_unix_ms,
                package,
                arch,
                old_version: none_or(old),
                new_version: none_or(new),
                kind: InstallEventKind::Installed,
                purge: false,
            })
        }
        "upgrade" => {
            let pkg_arch = fields.next()?;
            let old = fields.next()?;
            let new = fields.next()?;
            let (package, arch) = split_pkg_arch(pkg_arch);
            let from_version = none_or(old);
            Some(RawChange {
                ts_unix_ms,
                package,
                arch,
                old_version: from_version.clone(),
                new_version: none_or(new),
                kind: InstallEventKind::Updated { from_version },
                purge: false,
            })
        }
        "remove" | "purge" => {
            let pkg_arch = fields.next()?;
            let old = fields.next()?;
            let (package, arch) = split_pkg_arch(pkg_arch);
            Some(RawChange {
                ts_unix_ms,
                package,
                arch,
                old_version: none_or(old),
                new_version: None,
                kind: InstallEventKind::Uninstalled,
                purge: action == "purge",
            })
        }
        _ => None,
    }
}

fn to_event(change: RawChange) -> InstallEvent {
    let kind = PackageSourceKind::Dpkg;
    let version = match &change.kind {
        InstallEventKind::Uninstalled => change.old_version.clone(),
        _ => change.new_version.clone(),
    };
    let mut record = PackageRecord::new(
        PackageKey::source_name(&kind, &change.package),
        &change.package,
        kind.clone(),
    );
    record.version = version;
    if let Some(arch) = change.arch {
        record.extra.insert("arch".into(), arch);
    }
    if change.purge {
        record.extra.insert("dpkg_purge".into(), "true".into());
    }
    PackageIdentity::attach(&mut record);
    InstallEvent {
        package: record,
        kind: change.kind,
        ts_unix_ms: change.ts_unix_ms,
        precision: TimestampPrecision::Exact,
        detected_by: kind,
    }
}

/// Rotated log files (`dpkg.log.1`, `dpkg.log.2.gz`, ...), oldest first.
fn discover_rotated(base: &Path) -> Vec<PathBuf> {
    let Some(dir) = base.parent() else {
        return Vec::new();
    };
    let Some(stem) = base.file_name().and_then(|s| s.to_str()) else {
        return Vec::new();
    };
    let prefix = format!("{stem}.");
    let mut rotated: Vec<(u32, PathBuf)> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(rest) = name.strip_prefix(&prefix) else {
                continue;
            };
            let number_part = rest.strip_suffix(".gz").unwrap_or(rest);
            if let Ok(number) = number_part.parse::<u32>() {
                rotated.push((number, entry.path()));
            }
        }
    }
    // Highest suffix number is the oldest rotation.
    rotated.sort_by_key(|(number, _)| std::cmp::Reverse(*number));
    rotated.into_iter().map(|(_, path)| path).collect()
}

fn read_maybe_gz(path: &Path) -> Result<String, SourceError> {
    if path.extension().and_then(|e| e.to_str()) == Some("gz") {
        let file = std::fs::File::open(path)?;
        let mut decoder = flate2::read::GzDecoder::new(file);
        let mut contents = String::new();
        decoder.read_to_string(&mut contents)?;
        Ok(contents)
    } else {
        Ok(std::fs::read_to_string(path)?)
    }
}

/// Reads `path` from byte `offset` to EOF, returning the new tail content and
/// the file's new total length (the next cursor). If `offset` is beyond the
/// current file length (rotation replaced it with a shorter file), falls
/// back to reading the whole file to avoid silently dropping events.
fn read_from_offset(path: &Path, offset: u64) -> Result<(String, u64), SourceError> {
    use std::io::{Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else {
        return Ok((String::new(), 0));
    };
    let len = file.metadata()?.len();
    let start = if offset > len { 0 } else { offset };
    file.seek(SeekFrom::Start(start))?;
    let mut contents = String::new();
    file.read_to_string(&mut contents)?;
    Ok((contents, len))
}

fn read_journal_blocking(
    log_path: &Path,
    history_path: &Path,
    cursor: Option<&str>,
) -> Result<JournalBatch, SourceError> {
    let mut changes = Vec::new();
    if cursor.is_none() {
        for rotated in discover_rotated(log_path) {
            let content = read_maybe_gz(&rotated)?;
            changes.extend(content.lines().filter_map(parse_line));
        }
    }
    let offset: u64 = cursor.and_then(|c| c.parse().ok()).unwrap_or(0);
    let (tail, new_offset) = read_from_offset(log_path, offset)?;
    changes.extend(tail.lines().filter_map(parse_line));

    let mut events: Vec<InstallEvent> = changes.into_iter().map(to_event).collect();
    if let Ok(history) = std::fs::read_to_string(history_path) {
        enrich_with_history(&mut events, &history);
    }
    // A kernel ABI bump or a t64 library transition is logged as a remove of
    // one package name and an install of another.
    let events = super::pair_transactions(events);
    Ok(JournalBatch {
        events,
        cursor: Some(new_offset.to_string()),
    })
}

struct HistoryBlock {
    start_ms: UnixMs,
    end_ms: UnixMs,
    commandline: Option<String>,
    requested_by: Option<String>,
}

fn parse_history(content: &str) -> Vec<HistoryBlock> {
    let mut blocks = Vec::new();
    let mut start_ms = None;
    let mut commandline = None;
    let mut requested_by = None;
    for line in content.lines() {
        if let Some(value) = line.strip_prefix("Start-Date: ") {
            let mut parts = value.splitn(2, "  ");
            if let (Some(date), Some(time_of_day)) = (parts.next(), parts.next()) {
                start_ms = parse_timestamp(date, time_of_day);
            }
        } else if let Some(value) = line.strip_prefix("Commandline: ") {
            commandline = Some(value.trim().to_string());
        } else if let Some(value) = line.strip_prefix("Requested-By: ") {
            requested_by = Some(value.trim().to_string());
        } else if let Some(value) = line.strip_prefix("End-Date: ") {
            if let Some(start) = start_ms {
                let mut parts = value.splitn(2, "  ");
                if let (Some(date), Some(time_of_day)) = (parts.next(), parts.next()) {
                    if let Some(end) = parse_timestamp(date, time_of_day) {
                        blocks.push(HistoryBlock {
                            start_ms: start,
                            end_ms: end,
                            commandline: commandline.take(),
                            requested_by: requested_by.take(),
                        });
                    }
                }
            }
            start_ms = None;
        }
    }
    blocks
}

fn enrich_with_history(events: &mut [InstallEvent], history: &str) {
    let blocks = parse_history(history);
    for event in events.iter_mut() {
        let Some(block) = blocks
            .iter()
            .find(|b| event.ts_unix_ms >= b.start_ms - 1000 && event.ts_unix_ms <= b.end_ms + 1000)
        else {
            continue;
        };
        if let Some(cmd) = &block.commandline {
            event
                .package
                .extra
                .insert("apt_commandline".into(), cmd.clone());
        }
        if let Some(who) = &block.requested_by {
            event
                .package
                .extra
                .insert("apt_requested_by".into(), who.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn fixture_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/installs/linux/dpkg")
    }

    /// Copies the fixture dpkg/apt logs into a scratch directory so
    /// filesystem-based backfill logic (rotation discovery, byte-offset
    /// cursors) can be exercised without touching the real system paths.
    fn scratch_copy(name: &str) -> PathBuf {
        let src = fixture_dir();
        let dst = std::env::temp_dir().join(format!(
            "uplink-installs-linux-dpkg-test-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dst);
        fs::create_dir_all(&dst).unwrap();
        for entry in fs::read_dir(&src).unwrap() {
            let entry = entry.unwrap();
            fs::copy(entry.path(), dst.join(entry.file_name())).unwrap();
        }
        dst
    }

    #[test]
    fn parses_install_upgrade_remove_purge_lines() {
        let content = fs::read_to_string(fixture_dir().join("dpkg.log")).unwrap();
        let changes: Vec<RawChange> = content.lines().filter_map(parse_line).collect();
        assert_eq!(changes.len(), 4);
        assert_eq!(changes[0].package, "vim");
        assert!(matches!(changes[0].kind, InstallEventKind::Installed));
        assert_eq!(
            changes[0].new_version.as_deref(),
            Some("2:8.2.3995-1ubuntu2.15")
        );

        assert_eq!(changes[1].package, "curl");
        assert_eq!(
            changes[1].kind,
            InstallEventKind::Updated {
                from_version: Some("7.88.1-1".into())
            }
        );

        assert_eq!(changes[2].package, "nano");
        assert!(matches!(changes[2].kind, InstallEventKind::Uninstalled));
        assert!(!changes[2].purge);

        assert_eq!(changes[3].package, "tree");
        assert!(matches!(changes[3].kind, InstallEventKind::Uninstalled));
        assert!(changes[3].purge);
    }

    #[test]
    fn ignores_status_and_configure_noise_lines() {
        let line = "2024-01-15 10:23:46 status half-installed vim:amd64 2:8.2.3995-1ubuntu2.15";
        assert!(parse_line(line).is_none());
        let line = "2024-01-15 10:23:44 startup archives unpack";
        assert!(parse_line(line).is_none());
    }

    #[test]
    fn parses_dpkg_query_inventory_output() {
        let output = "vim\t2:8.2.3995-1ubuntu2.15\tamd64\tinstall ok installed\t3804\n\
                       linux-headers\t6.2.0\tamd64\tdeinstall ok config-files\t\n\
                       meta\t1.0\tall\tinstall ok installed\t\n";
        let records = parse_inventory(output);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].name, "vim");
        assert_eq!(records[0].extra["arch"], "amd64");
        assert_eq!(records[0].size_bytes, Some(3_804 * 1024));
        assert_eq!(records[1].size_bytes, None);
    }

    #[test]
    fn kernel_and_t64_transitions_read_as_updates() {
        let log = fixture_dir().join("kernel_t64_upgrade.log");
        let batch = read_journal_blocking(&log, &fixture_dir().join("missing.log"), None).unwrap();
        let summary: Vec<(&str, InstallEventKind)> = batch
            .events
            .iter()
            .map(|e| (e.package.name.as_str(), e.kind.clone()))
            .collect();
        let updated = |from: &str| InstallEventKind::Updated {
            from_version: Some(from.into()),
        };
        assert_eq!(
            summary,
            vec![
                ("linux-image-6.8.0-50-generic", updated("6.8.0-45.45")),
                ("linux-modules-6.8.0-50-generic", updated("6.8.0-45.45")),
                ("libssl3t64", updated("3.0.13-0ubuntu3.1")),
                ("jq", InstallEventKind::Installed),
                ("nano", InstallEventKind::Uninstalled),
            ]
        );
        assert_eq!(
            batch.events[0].package.extra["identity"],
            "lx:dpkg:linux-image-*-generic:amd64"
        );
    }

    #[test]
    fn a_multiarch_listing_merges_the_same_in_any_order_and_rescans_silently() {
        use crate::installs::common::InventoryDiff;

        let listing = fs::read_to_string(fixture_dir().join("inventory_multiarch.tsv")).unwrap();
        let forward = parse_inventory(&listing);
        let mut reversed = forward.clone();
        reversed.reverse();
        assert_eq!(
            InventoryDiff::merge(forward.clone()),
            InventoryDiff::merge(reversed.clone())
        );
        let merged = InventoryDiff::merge(forward.clone());
        let libc = merged.iter().find(|r| r.name == "libc6").unwrap();
        assert_eq!(libc.extra["arch"], "amd64");
        assert_eq!(libc.extra["other_arch"], "i386");

        let diff = |previous: &[PackageRecord], current: &[PackageRecord]| {
            InventoryDiff::new().diff(
                previous,
                current,
                1,
                TimestampPrecision::Detected,
                &PackageSourceKind::Dpkg,
            )
        };
        assert!(diff(&forward, &reversed).is_empty());
        assert!(diff(&forward, &parse_inventory(&listing)).is_empty());
    }

    #[test]
    fn attaches_apt_history_context_within_the_transaction_window() {
        let history = fs::read_to_string(fixture_dir().join("history.log")).unwrap();
        let mut events = vec![to_event(
            parse_line("2024-01-15 10:23:45 install vim:amd64 <none> 2:8.2.3995-1ubuntu2.15")
                .unwrap(),
        )];
        enrich_with_history(&mut events, &history);
        assert_eq!(
            events[0].package.extra["apt_commandline"],
            "apt install vim"
        );
        assert_eq!(events[0].package.extra["apt_requested_by"], "alice (1000)");
    }

    #[tokio::test]
    async fn backfills_rotated_logs_then_resumes_from_cursor_without_replay() {
        let dir = scratch_copy("backfill");
        let source = DpkgSource::with_paths(dir.join("dpkg.log"), dir.join("history.log"));

        let first = source.read_journal(None).await.unwrap();
        // 2 backfilled installs (jq, htop) + 4 from the current log (vim
        // install, curl upgrade, nano remove, tree purge).
        assert_eq!(first.events.len(), 6);
        let cursor = first.cursor.clone().unwrap();

        // Simulated restart: same cursor, no new lines appended -> no events.
        let second = source.read_journal(Some(&cursor)).await.unwrap();
        assert!(second.events.is_empty());

        // A genuinely new line appended after "restart" is picked up once.
        use std::io::Write;
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(dir.join("dpkg.log"))
            .unwrap();
        writeln!(file, "2024-01-15 11:00:00 install jq:amd64 <none> 1.7-1").unwrap();
        drop(file);
        let third = source.read_journal(Some(&cursor)).await.unwrap();
        assert_eq!(third.events.len(), 1);
        assert_eq!(third.events[0].package.name, "jq");

        fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn inventory_uses_the_injected_command_runner() {
        let runner = Arc::new(
            crate::installs::linux::exec::FixedCommandRunner::new().with(
                "dpkg-query -W -f=${Package}\t${Version}\t${Architecture}\t${Status}\t${Installed-Size}\n",
                "vim\t2:8.2.3995-1ubuntu2.15\tamd64\tinstall ok installed\n",
            ),
        );
        let source = DpkgSource::with_paths(
            fixture_dir().join("dpkg.log"),
            fixture_dir().join("history.log"),
        )
        .with_runner(runner);
        let inventory = source.inventory().await.unwrap();
        assert_eq!(inventory.len(), 1);
        assert_eq!(inventory[0].name, "vim");
    }
}

/// Live matrix tests: install/remove a real, tiny, dependency-free package
/// via the real `apt-get` on the running system and assert dpkg.log
/// produces exactly one event for each half. `#[ignore]`d by default;
/// `scripts/test-installs-linux.sh` runs these with `--ignored` inside
/// `debian:12`/`ubuntu:24.04` containers, setting `UPLINK_LIVE_INSTALL_TEST`.
/// A no-op (not a failure) everywhere else: outside that opt-in env var, and
/// when `apt-get` isn't the system's package manager.
#[cfg(test)]
mod live {
    use super::*;

    const TEST_PACKAGE: &str = "cowsay";

    #[tokio::test]
    #[ignore = "installs/removes a real package; run via scripts/test-installs-linux.sh"]
    async fn install_and_remove_a_real_package_is_observed() {
        if std::env::var_os("UPLINK_LIVE_INSTALL_TEST").is_none() || !command_exists("apt-get") {
            return;
        }
        let source = DpkgSource::new();
        let baseline = source.read_journal(None).await.expect("baseline read");
        let cursor = baseline.cursor;

        run_apt(&["update"]);
        run_apt(&["install", "-y", TEST_PACKAGE]);
        let after_install = source
            .read_journal(cursor.as_deref())
            .await
            .expect("read after install");
        let installs: Vec<_> = after_install
            .events
            .iter()
            .filter(|e| e.package.name == TEST_PACKAGE)
            .collect();
        assert_eq!(installs.len(), 1, "expected exactly one install event");
        assert_eq!(installs[0].kind, InstallEventKind::Installed);
        let cursor = after_install.cursor.or(cursor);

        run_apt(&["remove", "-y", TEST_PACKAGE]);
        let after_remove = source
            .read_journal(cursor.as_deref())
            .await
            .expect("read after remove");
        let removals: Vec<_> = after_remove
            .events
            .iter()
            .filter(|e| e.package.name == TEST_PACKAGE)
            .collect();
        assert_eq!(removals.len(), 1, "expected exactly one remove event");
        assert_eq!(removals[0].kind, InstallEventKind::Uninstalled);
    }

    fn run_apt(args: &[&str]) {
        let status = std::process::Command::new("apt-get")
            .env("DEBIAN_FRONTEND", "noninteractive")
            .args(args)
            .status()
            .expect("spawn apt-get");
        assert!(status.success(), "apt-get {args:?} failed");
    }
}
