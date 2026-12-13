//! dnf5/dnf backend. Inventory always comes from `rpm -qa` (the shared rpmdb
//! underneath every RPM frontend), which works with or without the
//! `rusqlite` build feature. Install/update/remove *history* comes from
//! libdnf5's `/usr/lib/sysimage/libdnf5/transaction_history.sqlite`, falling
//! back to the legacy libdnf `/var/lib/dnf/history.sqlite`, read read-only
//! and guarded by the `config.version` schema check both databases expose.
//!
//! ## Why the sqlite reader is feature-gated
//!
//! `uplink-collectors` intentionally has no unconditional SQLite dependency:
//! `rusqlite`'s `bundled` feature (needed for a portable, read-only reader
//! that doesn't assume a `libsqlite3-dev` package on the target system) runs
//! a C build script that requires a C cross-compiler for
//! `x86_64-unknown-linux-gnu` - unavailable when `cargo check --target
//! x86_64-unknown-linux-gnu -p uplink-collectors` runs from a Windows dev
//! machine (see `docs/architecture/contracts.md`). `rusqlite` is therefore
//! an **optional** dependency (`[features] rusqlite = ["dep:rusqlite"]`)
//! that is off by default and only enabled by the Linux container test
//! image (`scripts/test-installs-linux.sh`), which has a native Linux C
//! toolchain. Without the feature, this backend degrades gracefully:
//! `detect()` reports `SourceAvailability::Degraded` and `read_journal`
//! returns `SourceError::Unsupported`, which the engine treats as "no
//! journal available, fall back to snapshot diffing of `inventory()`".

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::Notify;
use uplink_proto::installs::{
    PackageKey, PackageRecord, PackageSourceKind, SourceAvailability, SourceStatus,
};

use super::exec::{command_exists, CommandRunner, SystemCommandRunner};
use super::watch::FileWatcher;
use crate::error::SourceError;
use crate::installs::common::source::{ChangeStrategy, JournalBatch, PackageSource};
use crate::installs::common::PackageIdentity;

const DNF5_DB_PATH: &str = "/usr/lib/sysimage/libdnf5/transaction_history.sqlite";
const LEGACY_DB_PATH: &str = "/var/lib/dnf/history.sqlite";
const RPM_QUERY_FORMAT: &str = "%{NAME}\t%{EPOCH}\t%{VERSION}-%{RELEASE}\t%{ARCH}\t%{SIZE}\n";

pub struct DnfSource {
    dnf5_db_path: PathBuf,
    legacy_db_path: PathBuf,
    runner: Arc<dyn CommandRunner>,
    signal: Arc<Notify>,
    watching: bool,
}

impl DnfSource {
    pub fn new() -> Self {
        Self::with_paths(PathBuf::from(DNF5_DB_PATH), PathBuf::from(LEGACY_DB_PATH))
    }

    pub fn with_paths(dnf5_db_path: PathBuf, legacy_db_path: PathBuf) -> Self {
        let signal = Arc::new(Notify::new());
        let watching = FileWatcher::watch(
            &[dnf5_db_path.clone(), legacy_db_path.clone()],
            signal.clone(),
        )
        .is_ok();
        Self {
            dnf5_db_path,
            legacy_db_path,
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

    /// The status `detect` reports, and whether a degraded one is by design:
    /// a build without the history reader or a history schema this reader
    /// does not know is permanent, an unreadable database is a fault.
    fn probe(&self) -> (SourceStatus, bool) {
        let kind = self.kind();
        let cli_present = command_exists("dnf5") || command_exists("dnf");
        let db_present = self.active_db_path().is_some();
        if !cli_present && !db_present {
            let status = SourceStatus {
                source: kind,
                availability: SourceAvailability::Unavailable {
                    reason:
                        "neither dnf5 nor dnf found, and no transaction history database is present"
                            .into(),
                },
                live_changes: false,
            };
            return (status, false);
        }
        if !cfg!(feature = "rusqlite") {
            let status = SourceStatus {
                source: kind,
                availability: SourceAvailability::Degraded {
                    reason: "built without the `rusqlite` feature: rpm -qa inventory is \
                             available, but dnf transaction history (install/update/remove \
                             events) is not; rebuild with `--features rusqlite` (Linux only)"
                        .into(),
                },
                live_changes: false,
            };
            return (status, true);
        }
        #[cfg(feature = "rusqlite")]
        if let Some(path) = self.active_db_path() {
            let degraded = |reason: String| SourceStatus {
                source: kind.clone(),
                availability: SourceAvailability::Degraded { reason },
                live_changes: self.watching,
            };
            let conn = match sqlite_backend::open_ro(path) {
                Ok(conn) => conn,
                Err(err) => {
                    return (
                        degraded(format!("dnf transaction history unreadable: {err}")),
                        false,
                    )
                }
            };
            if sqlite_backend::detect_schema(&conn).is_err() {
                // The schema check maps every query failure to "unsupported",
                // so tell a database that cannot be read apart from one this
                // reader does not understand.
                return match sqlite_backend::readable(&conn) {
                    Ok(()) => (
                        degraded("unsupported dnf transaction history schema version".into()),
                        true,
                    ),
                    Err(err) => (
                        degraded(format!("dnf transaction history unreadable: {err}")),
                        false,
                    ),
                };
            }
        }
        let status = SourceStatus {
            source: kind,
            availability: SourceAvailability::Available,
            live_changes: self.watching,
        };
        (status, false)
    }

    fn active_db_path(&self) -> Option<&std::path::Path> {
        if self.dnf5_db_path.exists() {
            Some(&self.dnf5_db_path)
        } else if self.legacy_db_path.exists() {
            Some(&self.legacy_db_path)
        } else {
            None
        }
    }
}

impl Default for DnfSource {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl PackageSource for DnfSource {
    fn kind(&self) -> PackageSourceKind {
        PackageSourceKind::Dnf
    }

    fn detect(&self) -> SourceStatus {
        self.probe().0
    }

    fn degraded_by_design(&self) -> bool {
        self.probe().1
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
        Ok(parse_inventory(&output))
    }

    async fn read_journal(&self, cursor: Option<&str>) -> Result<JournalBatch, SourceError> {
        #[cfg(feature = "rusqlite")]
        {
            let dnf5_path = self.dnf5_db_path.clone();
            let legacy_path = self.legacy_db_path.clone();
            let since: i64 = cursor.and_then(|c| c.parse().ok()).unwrap_or(0);
            tokio::task::spawn_blocking(move || {
                let path = if dnf5_path.exists() {
                    dnf5_path
                } else if legacy_path.exists() {
                    legacy_path
                } else {
                    return Err(SourceError::Unavailable(
                        "no dnf transaction history database found".into(),
                    ));
                };
                let conn = sqlite_backend::open_ro(&path)?;
                let schema = sqlite_backend::detect_schema(&conn)?;
                let (events, max_id) = sqlite_backend::read_since(&conn, schema, since)?;
                // installonly packages (kernels) log the new version as an
                // install and the evicted old one as a removal.
                Ok(JournalBatch {
                    events: super::pair_transactions(events),
                    cursor: Some(max_id.to_string()),
                })
            })
            .await
            .map_err(|err| SourceError::Io(err.to_string()))?
        }
        #[cfg(not(feature = "rusqlite"))]
        {
            let _ = cursor;
            Err(SourceError::Unsupported)
        }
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
            let epoch = cols.next()?;
            let version = cols.next()?;
            let arch = cols.next()?;
            let kind = PackageSourceKind::Dnf;
            let mut record = PackageRecord::new(PackageKey::source_name(&kind, name), name, kind);
            record.version = Some(match epoch {
                "0" | "(none)" | "" => version.to_string(),
                epoch => format!("{epoch}:{version}"),
            });
            record.extra.insert("arch".into(), arch.to_string());
            record.size_bytes = cols.next().and_then(|size| size.trim().parse().ok());
            PackageIdentity::attach(&mut record);
            Some(record)
        })
        .collect()
}

/// Real schemas (verified against `rpm-software-management/dnf5` and
/// `rpm-software-management/libdnf`'s `create_tables.sql`, both currently at
/// `config.version = '1.1'`):
/// - dnf5: normalised (`pkg_name`, `arch`, `trans_item_action` lookup tables).
/// - legacy dnf/libdnf: denormalised (`rpm.name`/`rpm.arch` as TEXT columns,
///   `trans_item.action` as a raw enum int with the same ordinals dnf5's
///   `trans_item_action` table assigns).
#[cfg(feature = "rusqlite")]
mod sqlite_backend {
    use std::path::Path;

    use rusqlite::{Connection, OpenFlags};
    use uplink_proto::installs::{
        InstallEvent, InstallEventKind, PackageKey, PackageRecord, PackageSourceKind,
        TimestampPrecision,
    };

    use crate::error::SourceError;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum SchemaKind {
        Dnf5,
        Legacy,
    }

    pub fn open_ro(path: &Path) -> Result<Connection, SourceError> {
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|err| SourceError::Io(format!("opening {}: {err}", path.display())))
    }

    /// Whether `conn` is a SQLite database that can be read at all.
    pub fn readable(conn: &Connection) -> Result<(), SourceError> {
        conn.query_row("SELECT COUNT(*) FROM sqlite_master", [], |r| {
            r.get::<_, i64>(0)
        })
        .map(drop)
        .map_err(|err| SourceError::Io(err.to_string()))
    }

    /// Only major version `1` is understood; anything else degrades rather
    /// than risks misreading a changed schema.
    pub fn detect_schema(conn: &Connection) -> Result<SchemaKind, SourceError> {
        let version: String = conn
            .query_row("SELECT value FROM config WHERE key = 'version'", [], |r| {
                r.get(0)
            })
            .map_err(|_| SourceError::Unsupported)?;
        let major = version.split('.').next().unwrap_or("");
        if major != "1" {
            return Err(SourceError::Unsupported);
        }
        let has_pkg_name: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'pkg_name'",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        Ok(if has_pkg_name > 0 {
            SchemaKind::Dnf5
        } else {
            SchemaKind::Legacy
        })
    }

    fn action_kind(name: &str) -> Option<InstallEventKind> {
        match name {
            "Install" => Some(InstallEventKind::Installed),
            "Upgrade" | "Downgrade" => Some(InstallEventKind::Updated { from_version: None }),
            "Remove" => Some(InstallEventKind::Uninstalled),
            // Reinstall / Replaced / Reason Change carry no visible identity change.
            _ => None,
        }
    }

    /// Maps the legacy schema's raw `trans_item.action` integer to the same
    /// names dnf5's `trans_item_action` lookup table uses.
    fn legacy_action_name(id: i64) -> &'static str {
        match id {
            1 => "Install",
            2 => "Upgrade",
            3 => "Downgrade",
            4 => "Reinstall",
            5 => "Remove",
            6 => "Replaced",
            7 => "Reason Change",
            _ => "Unknown",
        }
    }

    /// Events for every `trans_item` with `trans_id > since`, plus the
    /// highest `trans_id` seen (the next cursor; unchanged if no rows).
    pub fn read_since(
        conn: &Connection,
        schema: SchemaKind,
        since: i64,
    ) -> Result<(Vec<InstallEvent>, i64), SourceError> {
        let sql = match schema {
            SchemaKind::Dnf5 => {
                "SELECT trans_item.trans_id, trans.dt_end, pkg_name.name, rpm.epoch, \
                 rpm.version, rpm.release, arch.name, trans_item_action.name \
                 FROM trans_item \
                 JOIN trans ON trans.id = trans_item.trans_id \
                 JOIN item ON item.id = trans_item.item_id \
                 JOIN rpm ON rpm.item_id = item.id \
                 JOIN pkg_name ON pkg_name.id = rpm.name_id \
                 JOIN arch ON arch.id = rpm.arch_id \
                 JOIN trans_item_action ON trans_item_action.id = trans_item.action_id \
                 WHERE trans_item.trans_id > ?1 \
                 ORDER BY trans_item.trans_id ASC, trans_item.id ASC"
            }
            SchemaKind::Legacy => {
                "SELECT trans_item.trans_id, trans.dt_end, rpm.name, rpm.epoch, \
                 rpm.version, rpm.release, rpm.arch, trans_item.action \
                 FROM trans_item \
                 JOIN trans ON trans.id = trans_item.trans_id \
                 JOIN item ON item.id = trans_item.item_id \
                 JOIN rpm ON rpm.item_id = item.id \
                 WHERE trans_item.trans_id > ?1 \
                 ORDER BY trans_item.trans_id ASC, trans_item.id ASC"
            }
        };
        let mut statement = conn
            .prepare(sql)
            .map_err(|err| SourceError::Parse(err.to_string()))?;
        let is_dnf5 = schema == SchemaKind::Dnf5;
        let rows = statement
            .query_map([since], move |row| {
                let trans_id: i64 = row.get(0)?;
                let dt_end: Option<i64> = row.get(1)?;
                let name: String = row.get(2)?;
                let epoch: i64 = row.get(3)?;
                let version: String = row.get(4)?;
                let release: String = row.get(5)?;
                let arch: String = row.get(6)?;
                let action = if is_dnf5 {
                    row.get::<_, String>(7)?
                } else {
                    legacy_action_name(row.get::<_, i64>(7)?).to_string()
                };
                Ok((
                    trans_id, dt_end, name, epoch, version, release, arch, action,
                ))
            })
            .map_err(|err| SourceError::Parse(err.to_string()))?;

        let mut events = Vec::new();
        let mut max_id = since;
        for row in rows {
            let (trans_id, dt_end, name, epoch, version, release, arch, action) =
                row.map_err(|err| SourceError::Parse(err.to_string()))?;
            max_id = max_id.max(trans_id);
            let Some(kind) = action_kind(&action) else {
                continue;
            };
            let source_kind = PackageSourceKind::Dnf;
            let full_version = if epoch != 0 {
                format!("{epoch}:{version}-{release}")
            } else {
                format!("{version}-{release}")
            };
            let mut record = PackageRecord::new(
                PackageKey::source_name(&source_kind, &name),
                &name,
                source_kind.clone(),
            );
            record.version = Some(full_version);
            record.extra.insert("arch".into(), arch);
            crate::installs::common::PackageIdentity::attach(&mut record);
            events.push(InstallEvent {
                package: record,
                kind,
                ts_unix_ms: dt_end.unwrap_or(0) * 1000,
                precision: TimestampPrecision::Exact,
                detected_by: source_kind,
            });
        }
        Ok((events, max_id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_dir() -> PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/installs/linux/dnf")
    }

    #[test]
    fn parses_rpm_qa_inventory_with_and_without_epoch() {
        let output =
            "vim-enhanced\t0\t9.0-5.fc39\tx86_64\t4035617\ncurl\t1\t8.4.0-2.fc39\tx86_64\t(none)\n";
        let records = parse_inventory(output);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].version.as_deref(), Some("9.0-5.fc39"));
        assert_eq!(records[1].version.as_deref(), Some("1:8.4.0-2.fc39"));
        assert_eq!(records[0].size_bytes, Some(4_035_617));
        assert_eq!(records[1].size_bytes, None);
    }

    #[test]
    fn installonly_kernels_report_the_newest_and_rescans_stay_silent() {
        use crate::installs::common::InventoryDiff;
        use uplink_proto::installs::TimestampPrecision;

        let listing =
            std::fs::read_to_string(fixture_dir().join("rpm_qa_installonly.tsv")).unwrap();
        let forward = parse_inventory(&listing);
        let mut rotated = forward.clone();
        rotated.rotate_left(2);
        let merged = InventoryDiff::merge(forward.clone());
        let kernel = merged.iter().find(|r| r.name == "kernel-core").unwrap();
        assert_eq!(kernel.version.as_deref(), Some("6.11.4-301.fc41"));
        assert_eq!(merged, InventoryDiff::merge(rotated.clone()));
        assert!(InventoryDiff::new()
            .diff(
                &forward,
                &rotated,
                1,
                TimestampPrecision::Detected,
                &PackageSourceKind::Dnf,
            )
            .is_empty());
    }

    #[tokio::test]
    async fn inventory_uses_the_injected_command_runner() {
        let runner = Arc::new(
            crate::installs::linux::exec::FixedCommandRunner::new().with(
                format!("rpm -qa --queryformat={RPM_QUERY_FORMAT}"),
                "vim-enhanced\t0\t9.0-5.fc39\tx86_64\n",
            ),
        );
        let source = DnfSource::with_paths(
            fixture_dir().join("does-not-exist.sqlite"),
            fixture_dir().join("also-does-not-exist.sqlite"),
        )
        .with_runner(runner);
        let inventory = source.inventory().await.unwrap();
        assert_eq!(inventory.len(), 1);
    }

    #[test]
    fn detect_degrades_without_the_rusqlite_feature_when_a_db_exists() {
        if cfg!(feature = "rusqlite") {
            return; // this scenario only applies to the default, feature-off build
        }
        let source = DnfSource::with_paths(
            fixture_dir().join("transaction_history.sqlite"),
            fixture_dir().join("history.sqlite"),
        );
        let status = source.detect();
        assert!(matches!(
            status.availability,
            uplink_proto::installs::SourceAvailability::Degraded { .. }
        ));
        assert!(source.degraded_by_design(), "a build choice, not a fault");
    }

    #[cfg(feature = "rusqlite")]
    mod with_sqlite {
        use super::*;
        use uplink_proto::installs::{InstallEventKind, SourceAvailability};

        #[test]
        fn detects_dnf5_schema_and_reads_install_upgrade_remove() {
            let conn =
                sqlite_backend::open_ro(&fixture_dir().join("transaction_history.sqlite")).unwrap();
            let schema = sqlite_backend::detect_schema(&conn).unwrap();
            assert_eq!(schema, sqlite_backend::SchemaKind::Dnf5);

            let (events, max_id) = sqlite_backend::read_since(&conn, schema, 0).unwrap();
            assert_eq!(max_id, 3);
            assert_eq!(events.len(), 3);
            assert_eq!(events[0].package.name, "vim-enhanced");
            assert_eq!(events[0].kind, InstallEventKind::Installed);
            assert_eq!(events[1].package.name, "curl");
            assert_eq!(
                events[1].kind,
                InstallEventKind::Updated { from_version: None }
            );
            assert_eq!(events[2].package.name, "nano");
            assert_eq!(events[2].kind, InstallEventKind::Uninstalled);
        }

        #[test]
        fn detects_legacy_schema_and_reads_events() {
            let conn = sqlite_backend::open_ro(&fixture_dir().join("history.sqlite")).unwrap();
            let schema = sqlite_backend::detect_schema(&conn).unwrap();
            assert_eq!(schema, sqlite_backend::SchemaKind::Legacy);
            let (events, _) = sqlite_backend::read_since(&conn, schema, 0).unwrap();
            assert_eq!(events.len(), 2);
            assert_eq!(events[0].package.name, "vim-enhanced");
            assert_eq!(events[1].package.name, "nano");
        }

        #[test]
        fn unsupported_major_schema_version_is_reported_gracefully() {
            let conn = sqlite_backend::open_ro(
                &fixture_dir().join("transaction_history_unsupported.sqlite"),
            )
            .unwrap();
            assert_eq!(
                sqlite_backend::detect_schema(&conn),
                Err(SourceError::Unsupported)
            );
        }

        #[test]
        fn an_unknown_schema_is_degraded_by_design() {
            let source = DnfSource::with_paths(
                fixture_dir().join("transaction_history_unsupported.sqlite"),
                fixture_dir().join("does-not-exist.sqlite"),
            );
            assert!(matches!(
                source.detect().availability,
                SourceAvailability::Degraded { reason } if reason.contains("schema version")
            ));
            assert!(source.degraded_by_design());
        }

        #[test]
        fn an_unreadable_history_database_is_a_fault() {
            let source = DnfSource::with_paths(
                fixture_dir().join("does-not-exist.sqlite"),
                fixture_dir().join("../dpkg/dpkg.log"),
            );
            assert!(matches!(
                source.detect().availability,
                SourceAvailability::Degraded { reason } if reason.contains("unreadable")
            ));
            assert!(!source.degraded_by_design());
        }

        #[test]
        fn a_supported_history_database_is_available() {
            let source = DnfSource::with_paths(
                fixture_dir().join("transaction_history.sqlite"),
                fixture_dir().join("history.sqlite"),
            );
            assert_eq!(source.detect().availability, SourceAvailability::Available);
        }

        #[tokio::test]
        async fn cursor_survives_a_simulated_restart_without_replay() {
            let source = DnfSource::with_paths(
                fixture_dir().join("transaction_history.sqlite"),
                fixture_dir().join("history.sqlite"),
            );
            let first = source.read_journal(None).await.unwrap();
            assert_eq!(first.events.len(), 3);
            let cursor = first.cursor.unwrap();
            let second = source.read_journal(Some(&cursor)).await.unwrap();
            assert!(second.events.is_empty());
        }

        #[test]
        fn detect_reports_available_for_a_supported_db() {
            let source = DnfSource::with_paths(
                fixture_dir().join("transaction_history.sqlite"),
                fixture_dir().join("history.sqlite"),
            );
            assert_eq!(source.detect().availability, SourceAvailability::Available);
        }
    }
}

/// Live matrix test: installs/removes a real package via `dnf`/`dnf5` and
/// asserts the transaction history database produces exactly one event for
/// each half. `#[ignore]`d by default, and only compiled with the
/// `rusqlite` feature (see the module doc comment); scripts/
/// test-installs-linux.sh builds and runs it with `--features rusqlite
/// --ignored` inside a `fedora:latest` container.
#[cfg(all(test, feature = "rusqlite"))]
mod live {
    use super::*;
    use uplink_proto::installs::InstallEventKind;

    const TEST_PACKAGE: &str = "cowsay";

    #[tokio::test]
    #[ignore = "installs/removes a real package; run via scripts/test-installs-linux.sh"]
    async fn install_and_remove_a_real_package_is_observed() {
        let dnf_bin = if command_exists("dnf5") {
            "dnf5"
        } else if command_exists("dnf") {
            "dnf"
        } else {
            return;
        };
        if std::env::var_os("UPLINK_LIVE_INSTALL_TEST").is_none() {
            return;
        }
        let source = DnfSource::new();
        let baseline = source.read_journal(None).await.expect("baseline read");
        let cursor = baseline.cursor;

        run_dnf(dnf_bin, &["install", "-y", TEST_PACKAGE]);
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

        run_dnf(dnf_bin, &["remove", "-y", TEST_PACKAGE]);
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

    fn run_dnf(bin: &str, args: &[&str]) {
        let status = std::process::Command::new(bin)
            .args(args)
            .status()
            .expect("spawn dnf");
        assert!(status.success(), "{bin} {args:?} failed");
    }
}
