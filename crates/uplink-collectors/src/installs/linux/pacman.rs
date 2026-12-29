//! pacman backend: tails `/var/log/pacman.log`, parsing
//! `[ALPM] installed|upgraded|removed` lines. Byte-offset cursor, no
//! rotation handling (pacman does not rotate this log by default).
//! Inventory sizes come from `%SIZE%` (bytes) in the local database's
//! `<name>-<version>/desc` files.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use time::macros::format_description;
use time::OffsetDateTime;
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
use crate::installs::log_text;

const DEFAULT_LOG_PATH: &str = "/var/log/pacman.log";
const DEFAULT_LOCAL_DB_DIR: &str = "/var/lib/pacman/local";

pub struct PacmanSource {
    log_path: PathBuf,
    local_db_dir: PathBuf,
    runner: Arc<dyn CommandRunner>,
    signal: Arc<Notify>,
    watching: bool,
}

impl PacmanSource {
    pub fn new() -> Self {
        Self::with_path(PathBuf::from(DEFAULT_LOG_PATH))
    }

    pub fn with_path(log_path: PathBuf) -> Self {
        let signal = Arc::new(Notify::new());
        let watching = FileWatcher::watch(std::slice::from_ref(&log_path), signal.clone()).is_ok();
        Self {
            log_path,
            local_db_dir: PathBuf::from(DEFAULT_LOCAL_DB_DIR),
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

    #[cfg(test)]
    fn with_local_db_dir(mut self, local_db_dir: PathBuf) -> Self {
        self.local_db_dir = local_db_dir;
        self
    }
}

impl Default for PacmanSource {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl PackageSource for PacmanSource {
    fn kind(&self) -> PackageSourceKind {
        PackageSourceKind::Pacman
    }

    fn detect(&self) -> SourceStatus {
        let available = command_exists("pacman") || self.log_path.exists();
        SourceStatus {
            source: self.kind(),
            availability: if available {
                SourceAvailability::Available
            } else {
                SourceAvailability::Unavailable {
                    reason: "pacman not found and no pacman.log present".into(),
                }
            },
            live_changes: self.watching,
        }
    }

    fn strategy(&self) -> ChangeStrategy {
        ChangeStrategy::Journal
    }

    async fn inventory(&self) -> Result<Vec<PackageRecord>, SourceError> {
        let output = self.runner.run("pacman", &["-Q"]).await?;
        let mut records = parse_inventory(&output);
        let local_db_dir = self.local_db_dir.clone();
        tokio::task::spawn_blocking(move || {
            for record in &mut records {
                record.size_bytes = local_db_size(&local_db_dir, record);
            }
            records
        })
        .await
        .map_err(|err| SourceError::Io(err.to_string()))
    }

    async fn read_journal(&self, cursor: Option<&str>) -> Result<JournalBatch, SourceError> {
        let log_path = self.log_path.clone();
        let cursor = cursor.map(str::to_string);
        tokio::task::spawn_blocking(move || read_journal_blocking(&log_path, cursor.as_deref()))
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
            let mut parts = line.split_whitespace();
            let name = parts.next()?;
            let version = parts.next()?;
            let kind = PackageSourceKind::Pacman;
            let mut record = PackageRecord::new(PackageKey::source_name(&kind, name), name, kind);
            record.version = Some(version.to_string());
            PackageIdentity::attach(&mut record);
            Some(record)
        })
        .collect()
}

/// `%SIZE%` from `<local_db_dir>/<name>-<version>/desc`; `None` when absent.
fn local_db_size(local_db_dir: &Path, record: &PackageRecord) -> Option<u64> {
    let version = record.version.as_deref()?;
    let desc = std::fs::read_to_string(
        local_db_dir
            .join(format!("{}-{version}", record.name))
            .join("desc"),
    )
    .ok()?;
    let mut lines = desc.lines();
    lines.find(|line| line.trim() == "%SIZE%")?;
    lines.next()?.trim().parse().ok()
}

fn parse_timestamp(raw: &str) -> Option<UnixMs> {
    // `2024-01-15T10:23:45+0000`
    const FORMAT: &[time::format_description::FormatItem<'_>] = format_description!(
        "[year]-[month]-[day]T[hour]:[minute]:[second][offset_hour sign:mandatory][offset_minute]"
    );
    let dt = OffsetDateTime::parse(raw, FORMAT).ok()?;
    Some(dt.unix_timestamp() * 1000)
}

fn parse_line(line: &str) -> Option<InstallEvent> {
    let line = line.trim();
    let (ts_raw, rest) = line
        .strip_prefix('[')
        .and_then(|s| s.split_once(']'))
        .map(|(ts, rest)| (ts, rest.trim_start()))?;
    let rest = rest.strip_prefix("[ALPM]")?.trim_start();
    let ts_unix_ms = parse_timestamp(ts_raw)?;

    let kind = PackageSourceKind::Pacman;
    if let Some(body) = rest.strip_prefix("installed ") {
        let (name, version) = split_name_version(body)?;
        let mut record =
            PackageRecord::new(PackageKey::source_name(&kind, &name), &name, kind.clone());
        record.version = Some(version);
        return Some(InstallEvent {
            package: record,
            kind: InstallEventKind::Installed,
            ts_unix_ms,
            precision: TimestampPrecision::Exact,
            detected_by: PackageSourceKind::Pacman,
        });
    }
    if let Some(body) = rest.strip_prefix("upgraded ") {
        let (name, versions) = body.split_once(' ')?;
        let versions = versions.trim_start_matches('(').trim_end_matches(')');
        let (from_version, to_version) = versions.split_once(" -> ")?;
        let mut record =
            PackageRecord::new(PackageKey::source_name(&kind, name), name, kind.clone());
        record.version = Some(to_version.to_string());
        return Some(InstallEvent {
            package: record,
            kind: InstallEventKind::Updated {
                from_version: Some(from_version.to_string()),
            },
            ts_unix_ms,
            precision: TimestampPrecision::Exact,
            detected_by: PackageSourceKind::Pacman,
        });
    }
    if let Some(body) = rest.strip_prefix("removed ") {
        let (name, version) = split_name_version(body)?;
        let mut record =
            PackageRecord::new(PackageKey::source_name(&kind, &name), &name, kind.clone());
        record.version = Some(version);
        return Some(InstallEvent {
            package: record,
            kind: InstallEventKind::Uninstalled,
            ts_unix_ms,
            precision: TimestampPrecision::Exact,
            detected_by: PackageSourceKind::Pacman,
        });
    }
    None
}

fn split_name_version(body: &str) -> Option<(String, String)> {
    let (name, version) = body.split_once(' ')?;
    let version = version.trim_start_matches('(').trim_end_matches(')');
    Some((name.to_string(), version.to_string()))
}

fn read_journal_blocking(
    log_path: &Path,
    cursor: Option<&str>,
) -> Result<JournalBatch, SourceError> {
    use std::io::{Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(log_path) else {
        return Ok(JournalBatch::default());
    };
    let len = file.metadata()?.len();
    let offset: u64 = cursor.and_then(|c| c.parse().ok()).unwrap_or(0);
    let start = if offset > len { 0 } else { offset };
    file.seek(SeekFrom::Start(start))?;
    let contents = log_text::read_to_end(file)?;
    let events = contents
        .lines()
        .filter_map(parse_line)
        .map(|mut event| {
            PackageIdentity::attach(&mut event.package);
            event
        })
        .collect();
    Ok(JournalBatch {
        events,
        cursor: Some(len.to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn fixture_path() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/installs/linux/pacman/pacman.log")
    }

    #[test]
    fn parses_installed_upgraded_removed_and_ignores_transaction_noise() {
        let content = fs::read_to_string(fixture_path()).unwrap();
        let events: Vec<InstallEvent> = content.lines().filter_map(parse_line).collect();
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].package.name, "vim");
        assert_eq!(events[0].kind, InstallEventKind::Installed);
        assert_eq!(events[0].package.version.as_deref(), Some("2:9.0.1000-1"));

        assert_eq!(events[1].package.name, "curl");
        assert_eq!(
            events[1].kind,
            InstallEventKind::Updated {
                from_version: Some("8.4.0-1".into())
            }
        );
        assert_eq!(events[1].package.version.as_deref(), Some("8.4.0-2"));

        assert_eq!(events[2].package.name, "nano");
        assert_eq!(events[2].kind, InstallEventKind::Uninstalled);
    }

    #[test]
    fn parses_pacman_dash_q_inventory_output() {
        let output = "vim 2:9.0.1000-1\ncurl 8.4.0-2\n";
        let records = parse_inventory(output);
        assert_eq!(records.len(), 2);
        assert_eq!(records[1].name, "curl");
    }

    #[tokio::test]
    async fn cursor_survives_a_simulated_restart_without_replay() {
        let dir = std::env::temp_dir().join(format!(
            "uplink-installs-linux-pacman-test-{}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let log_path = dir.join("pacman.log");
        fs::copy(fixture_path(), &log_path).unwrap();

        let source = PacmanSource::with_path(log_path.clone());
        let first = source.read_journal(None).await.unwrap();
        assert_eq!(first.events.len(), 3);
        let cursor = first.cursor.unwrap();

        let second = source.read_journal(Some(&cursor)).await.unwrap();
        assert!(second.events.is_empty());

        fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn invalid_bytes_in_the_log_do_not_block_the_journal() {
        let dir = std::env::temp_dir().join(format!(
            "uplink-installs-linux-pacman-bytes-{}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let log_path = dir.join("pacman.log");
        let mut log = b"[2024-01-15T10:00:00+0000] [ALPM-SCRIPTLET] \xff\xfe\n".to_vec();
        log.extend(fs::read(fixture_path()).unwrap());
        fs::write(&log_path, log).unwrap();

        let source = PacmanSource::with_path(log_path);
        let batch = source.read_journal(None).await.unwrap();
        assert_eq!(batch.events.len(), 3);

        fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn inventory_uses_the_injected_command_runner() {
        let runner = Arc::new(
            crate::installs::linux::exec::FixedCommandRunner::new()
                .with("pacman -Q", "git 2.43.0-1\nvim 2:9.0.1000-1\n"),
        );
        let source = PacmanSource::with_path(fixture_path())
            .with_runner(runner)
            .with_local_db_dir(fixture_path().with_file_name("local"));
        let inventory = source.inventory().await.unwrap();
        assert_eq!(inventory.len(), 2);
        assert_eq!(inventory[0].name, "git");
        assert_eq!(inventory[0].size_bytes, Some(29_471_342));
        assert_eq!(inventory[1].size_bytes, None, "no desc file for vim");
    }
}

/// Live matrix test: installs/removes a real package via `pacman` and
/// asserts `pacman.log` produces exactly one event for each half.
/// `#[ignore]`d by default; `scripts/test-installs-linux.sh` runs it with
/// `--ignored` inside an `archlinux:latest` container.
#[cfg(test)]
mod live {
    use super::*;

    const TEST_PACKAGE: &str = "cowsay";

    #[tokio::test]
    #[ignore = "installs/removes a real package; run via scripts/test-installs-linux.sh"]
    async fn install_and_remove_a_real_package_is_observed() {
        if std::env::var_os("UPLINK_LIVE_INSTALL_TEST").is_none() || !command_exists("pacman") {
            return;
        }
        let source = PacmanSource::new();
        let baseline = source.read_journal(None).await.expect("baseline read");
        let cursor = baseline.cursor;

        run_pacman(&["-Sy", "--noconfirm", TEST_PACKAGE]);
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

        run_pacman(&["-R", "--noconfirm", TEST_PACKAGE]);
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

    fn run_pacman(args: &[&str]) {
        let status = std::process::Command::new("pacman")
            .args(args)
            .status()
            .expect("spawn pacman");
        assert!(status.success(), "pacman {args:?} failed");
    }
}
