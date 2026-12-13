//! zypper backend: parses `/var/log/zypp/history` (pipe-separated) for
//! transaction timing, but uses `rpm -qa` for the authoritative inventory
//! snapshot - zypper's history alone is not a reliable inventory source
//! (it never records a clean "current state", only a transaction log).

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

const DEFAULT_HISTORY_PATH: &str = "/var/log/zypp/history";
const RPM_QUERY_FORMAT: &str = "%{NAME}\t%{VERSION}-%{RELEASE}\t%{ARCH}\t%{SIZE}\n";

pub struct ZypperSource {
    history_path: PathBuf,
    runner: Arc<dyn CommandRunner>,
    signal: Arc<Notify>,
    watching: bool,
}

impl ZypperSource {
    pub fn new() -> Self {
        Self::with_path(PathBuf::from(DEFAULT_HISTORY_PATH))
    }

    pub fn with_path(history_path: PathBuf) -> Self {
        let signal = Arc::new(Notify::new());
        let watching =
            FileWatcher::watch(std::slice::from_ref(&history_path), signal.clone()).is_ok();
        Self {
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

impl Default for ZypperSource {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl PackageSource for ZypperSource {
    fn kind(&self) -> PackageSourceKind {
        PackageSourceKind::Zypper
    }

    fn detect(&self) -> SourceStatus {
        let available = command_exists("zypper") || self.history_path.exists();
        SourceStatus {
            source: self.kind(),
            availability: if available {
                SourceAvailability::Available
            } else {
                SourceAvailability::Unavailable {
                    reason: "zypper not found and no zypp history present".into(),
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
                "rpm",
                &["-qa", &format!("--queryformat={RPM_QUERY_FORMAT}")],
            )
            .await?;
        Ok(parse_rpm_inventory(&output))
    }

    async fn read_journal(&self, cursor: Option<&str>) -> Result<JournalBatch, SourceError> {
        let history_path = self.history_path.clone();
        let cursor = cursor.map(str::to_string);
        tokio::task::spawn_blocking(move || read_journal_blocking(&history_path, cursor.as_deref()))
            .await
            .map_err(|err| SourceError::Io(err.to_string()))?
    }

    fn change_signal(&self) -> Option<Arc<Notify>> {
        Some(self.signal.clone())
    }
}

pub fn parse_rpm_inventory(output: &str) -> Vec<PackageRecord> {
    output
        .lines()
        .filter_map(|line| {
            let mut cols = line.split('\t');
            let name = cols.next()?;
            let version = cols.next()?;
            let arch = cols.next()?;
            let kind = PackageSourceKind::Zypper;
            let mut record = PackageRecord::new(PackageKey::source_name(&kind, name), name, kind);
            record.version = Some(version.to_string());
            record.extra.insert("arch".into(), arch.to_string());
            record.size_bytes = cols.next().and_then(|size| size.trim().parse().ok());
            PackageIdentity::attach(&mut record);
            Some(record)
        })
        .collect()
}

fn parse_timestamp(raw: &str) -> Option<UnixMs> {
    const FORMAT: &[time::format_description::FormatItem<'_>] =
        format_description!("[year]-[month]-[day] [hour]:[minute]:[second]");
    let dt = PrimitiveDateTime::parse(raw, FORMAT).ok()?;
    Some(dt.assume_utc().unix_timestamp() * 1000)
}

fn parse_line(line: &str) -> Option<InstallEvent> {
    if line.trim().is_empty() || line.trim_start().starts_with('#') {
        return None;
    }
    let mut fields = line.split('|');
    let ts_raw = fields.next()?;
    // zypper right-pads the action column (e.g. `"remove "` vs `"install"`)
    // so every row lines up when read by a human - trim before matching.
    let action = fields.next()?.trim();
    let name = fields.next()?;
    let version = fields.next()?;
    let arch = fields.next();
    let ts_unix_ms = parse_timestamp(ts_raw)?;

    let event_kind = match action {
        "install" => InstallEventKind::Installed,
        "remove" => InstallEventKind::Uninstalled,
        _ => return None,
    };
    let kind = PackageSourceKind::Zypper;
    let mut record = PackageRecord::new(PackageKey::source_name(&kind, name), name, kind.clone());
    record.version = Some(version.to_string());
    if let Some(arch) = arch.filter(|a| !a.is_empty()) {
        record.extra.insert("arch".into(), arch.to_string());
    }
    PackageIdentity::attach(&mut record);
    Some(InstallEvent {
        package: record,
        kind: event_kind,
        ts_unix_ms,
        precision: TimestampPrecision::Exact,
        detected_by: PackageSourceKind::Zypper,
    })
}

fn read_journal_blocking(path: &Path, cursor: Option<&str>) -> Result<JournalBatch, SourceError> {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else {
        return Ok(JournalBatch::default());
    };
    let len = file.metadata()?.len();
    let offset: u64 = cursor.and_then(|c| c.parse().ok()).unwrap_or(0);
    let start = if offset > len { 0 } else { offset };
    file.seek(SeekFrom::Start(start))?;
    let mut contents = String::new();
    file.read_to_string(&mut contents)?;
    // installonly packages (kernels) log the new version as an install and
    // the evicted old one as a removal.
    let events = super::pair_transactions(contents.lines().filter_map(parse_line).collect());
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
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/installs/linux/zypper/history")
    }

    #[test]
    fn parses_install_and_remove_lines_and_skips_comments() {
        let content = fs::read_to_string(fixture_path()).unwrap();
        let events: Vec<InstallEvent> = content.lines().filter_map(parse_line).collect();
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].package.name, "vim");
        assert_eq!(events[0].kind, InstallEventKind::Installed);
        assert_eq!(events[2].package.name, "nano");
        assert_eq!(events[2].kind, InstallEventKind::Uninstalled);
    }

    #[test]
    fn parses_rpm_qa_inventory_output() {
        let output = "vim\t8.2-1.1\tx86_64\t3510272\ncurl\t8.4.0-2\tx86_64\n";
        let records = parse_rpm_inventory(output);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].extra["arch"], "x86_64");
        assert_eq!(records[0].size_bytes, Some(3_510_272));
        assert_eq!(records[1].size_bytes, None);
    }

    #[tokio::test]
    async fn cursor_survives_a_simulated_restart_without_replay() {
        let dir = std::env::temp_dir().join(format!(
            "uplink-installs-linux-zypper-test-{}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let history_path = dir.join("history");
        fs::copy(fixture_path(), &history_path).unwrap();

        let source = ZypperSource::with_path(history_path.clone());
        let first = source.read_journal(None).await.unwrap();
        assert_eq!(first.events.len(), 3);
        let cursor = first.cursor.unwrap();
        let second = source.read_journal(Some(&cursor)).await.unwrap();
        assert!(second.events.is_empty());

        fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn inventory_uses_rpm_qa_via_the_injected_command_runner() {
        let runner = Arc::new(
            crate::installs::linux::exec::FixedCommandRunner::new().with(
                format!("rpm -qa --queryformat={RPM_QUERY_FORMAT}"),
                "vim\t8.2-1.1\tx86_64\n",
            ),
        );
        let source = ZypperSource::with_path(fixture_path()).with_runner(runner);
        let inventory = source.inventory().await.unwrap();
        assert_eq!(inventory.len(), 1);
        assert_eq!(inventory[0].name, "vim");
    }
}

/// Live matrix test: installs/removes a real package via `zypper` and
/// asserts the zypp history produces exactly one event for each half.
/// `#[ignore]`d by default; `scripts/test-installs-linux.sh` runs it with
/// `--ignored` inside an `opensuse/tumbleweed` container.
#[cfg(test)]
mod live {
    use super::*;

    const TEST_PACKAGE: &str = "cowsay";

    #[tokio::test]
    #[ignore = "installs/removes a real package; run via scripts/test-installs-linux.sh"]
    async fn install_and_remove_a_real_package_is_observed() {
        if std::env::var_os("UPLINK_LIVE_INSTALL_TEST").is_none() || !command_exists("zypper") {
            return;
        }
        let source = ZypperSource::new();
        let baseline = source.read_journal(None).await.expect("baseline read");
        let cursor = baseline.cursor;

        run_zypper(&["--non-interactive", "install", TEST_PACKAGE]);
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

        run_zypper(&["--non-interactive", "remove", TEST_PACKAGE]);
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

    fn run_zypper(args: &[&str]) {
        let status = std::process::Command::new("zypper")
            .args(args)
            .status()
            .expect("spawn zypper");
        assert!(status.success(), "zypper {args:?} failed");
    }
}
