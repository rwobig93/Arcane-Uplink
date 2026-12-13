//! Installs pillar storage: `installs_events` (install/update/uninstall/
//! failure history), `install_inventory` (last persisted inventory per
//! scanning source, so restarts do not re-report existing packages) and
//! `install_cursors` (per-source incremental read positions).
//!
//! Sources are stored as stable labels chosen by the caller (e.g.
//! `PackageSourceKind::label()`). Package fields nobody filters on travel in
//! `package_json`.

use std::collections::BTreeMap;

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::error::StoreError;
use crate::pool::ReaderPool;
use crate::query::RowQuery;
use crate::repos::events::{EventPairRewrite, EventRewriteStats, EventsRepo};
use crate::repos::settings::SettingsRepo;
use crate::repos::ColumnCodec;
use crate::writer::StoreWriter;

/// Who a package is installed for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PackageScope {
    System,
    User { user: String },
}

/// One installed package as seen by a source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageRow {
    pub key: String,
    pub name: String,
    pub version: Option<String>,
    pub publisher: Option<String>,
    pub source: String,
    pub attributions: Vec<String>,
    pub scope: PackageScope,
    pub install_location: Option<String>,
    pub installed_at_unix_ms: Option<i64>,
    pub managed: bool,
    pub hidden: bool,
    pub app_identity_id: Option<String>,
    pub extra: BTreeMap<String, String>,
    pub size_bytes: Option<u64>,
    /// `MAX(ts_unix_ms)` across this package's `installs_events`, computed
    /// at read time (never persisted in `package_json`) - `None` when the
    /// row was populated by `from_row` callers that don't compute it (only
    /// `load_inventory` does).
    pub last_updated_unix_ms: Option<i64>,
    /// `MAX(ts_unix_ms)` of this package's `installed` events recorded with
    /// `detected` precision - the last time the agent saw it appear while
    /// running. Computed at read time by `load_inventory` only.
    pub first_noticed_unix_ms: Option<i64>,
}

/// One application reliability record (crash, hang, installer failure).
/// `kind` is a caller-chosen label; `(provider, source_record_id)` is unique.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReliabilityEventRow {
    pub ts_unix_ms: i64,
    pub kind: String,
    pub provider: String,
    pub source_record_id: i64,
    pub app_name: String,
    pub app_identity_id: Option<String>,
    pub exe_path: Option<String>,
    pub app_version: Option<String>,
    pub message: Option<String>,
    /// Troubleshooting facts; stored inside `details_json`.
    pub details: BTreeMap<String, String>,
}

/// `ReliabilityEventRow` fields stored in `details_json`.
#[derive(Serialize, Deserialize)]
struct ReliabilityDetails {
    exe_path: Option<String>,
    app_version: Option<String>,
    message: Option<String>,
    #[serde(default)]
    details: BTreeMap<String, String>,
}

/// What changed in an [`InstallEventRow`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallChange {
    Installed,
    Updated { from_version: Option<String> },
    Uninstalled,
    Failed { reason: String },
}

impl InstallChange {
    fn label(&self) -> &'static str {
        match self {
            InstallChange::Installed => "installed",
            InstallChange::Updated { .. } => "updated",
            InstallChange::Uninstalled => "uninstalled",
            InstallChange::Failed { .. } => "failed",
        }
    }

    fn previous_version(&self) -> Option<&str> {
        match self {
            InstallChange::Updated { from_version } => from_version.as_deref(),
            _ => None,
        }
    }

    fn failure_reason(&self) -> Option<&str> {
        match self {
            InstallChange::Failed { reason } => Some(reason),
            _ => None,
        }
    }

    fn from_columns(
        label: &str,
        from_version: Option<String>,
        reason: Option<String>,
    ) -> Option<Self> {
        Some(match label {
            "installed" => InstallChange::Installed,
            "updated" => InstallChange::Updated { from_version },
            "uninstalled" => InstallChange::Uninstalled,
            "failed" => InstallChange::Failed {
                reason: reason.unwrap_or_default(),
            },
            _ => return None,
        })
    }
}

/// How trustworthy an event timestamp is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimePrecision {
    Exact,
    Detected,
    ApproximateAtStartup,
}

impl TimePrecision {
    fn label(self) -> &'static str {
        match self {
            TimePrecision::Exact => "exact",
            TimePrecision::Detected => "detected",
            TimePrecision::ApproximateAtStartup => "approximate_at_startup",
        }
    }

    fn parse(label: &str) -> Option<Self> {
        Some(match label {
            "exact" => TimePrecision::Exact,
            "detected" => TimePrecision::Detected,
            "approximate_at_startup" => TimePrecision::ApproximateAtStartup,
            _ => return None,
        })
    }
}

/// One install lifecycle event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallEventRow {
    /// Package state after the change (before it, for uninstalls).
    pub package: PackageRow,
    pub change: InstallChange,
    pub ts_unix_ms: i64,
    pub precision: TimePrecision,
    /// Source label that detected the change.
    pub detected_by: String,
}

/// A stored install event with its row id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredInstallEvent {
    pub id: i64,
    pub event: InstallEventRow,
}

/// A stored removal and install that are one update: the install row
/// becomes `updated` from `from_version` and keeps its id, time, precision
/// and package; the removal row is deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallPairing {
    pub remove_id: i64,
    pub install_id: i64,
    pub from_version: Option<String>,
}

/// Everything one history repair changes, applied all or nothing by
/// [`InstallsRepo::apply_pairings`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstallRepair {
    pub pairings: Vec<InstallPairing>,
    /// The matching rows of the unified event log.
    pub events: Vec<EventPairRewrite>,
    /// Settings `(key, value)` committed with the changes, such as a
    /// completion marker.
    pub settings: Vec<(String, Vec<u8>)>,
    pub now_unix_ms: i64,
}

/// What [`InstallsRepo::apply_pairings`] changed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct InstallRepairStats {
    pub pairs_merged: usize,
    pub events: EventRewriteStats,
}

/// `PackageRow` fields stored in `package_json`.
#[derive(Serialize, Deserialize)]
struct PackageDetails {
    publisher: Option<String>,
    attributions: Vec<String>,
    scope: PackageScope,
    install_location: Option<String>,
    installed_at_unix_ms: Option<i64>,
    managed: bool,
    hidden: bool,
    extra: BTreeMap<String, String>,
    /// Absent from rows written before the field existed.
    #[serde(default)]
    size_bytes: Option<u64>,
}

impl PackageDetails {
    /// Rows copied from the pre-0003 table carry no details.
    fn legacy() -> Self {
        Self {
            publisher: None,
            attributions: Vec::new(),
            scope: PackageScope::System,
            install_location: None,
            installed_at_unix_ms: None,
            managed: true,
            hidden: false,
            extra: BTreeMap::new(),
            size_bytes: None,
        }
    }
}

impl PackageRow {
    fn details_json(&self) -> Result<String, StoreError> {
        Ok(serde_json::to_string(&PackageDetails {
            publisher: self.publisher.clone(),
            attributions: self.attributions.clone(),
            scope: self.scope.clone(),
            install_location: self.install_location.clone(),
            installed_at_unix_ms: self.installed_at_unix_ms,
            managed: self.managed,
            hidden: self.hidden,
            extra: self.extra.clone(),
            size_bytes: self.size_bytes,
        })?)
    }

    /// Reads `package_key, name, version, source, app_identity_id, package_json`
    /// starting at column `first`.
    fn from_row(row: &rusqlite::Row<'_>, first: usize) -> rusqlite::Result<Self> {
        let details = match row.get::<_, Option<String>>(first + 5)? {
            Some(text) => ColumnCodec::json(first + 5, &text)?,
            None => PackageDetails::legacy(),
        };
        Ok(PackageRow {
            key: row.get(first)?,
            name: row.get(first + 1)?,
            version: row.get(first + 2)?,
            source: row.get(first + 3)?,
            app_identity_id: row.get(first + 4)?,
            publisher: details.publisher,
            attributions: details.attributions,
            scope: details.scope,
            install_location: details.install_location,
            installed_at_unix_ms: details.installed_at_unix_ms,
            managed: details.managed,
            hidden: details.hidden,
            extra: details.extra,
            size_bytes: details.size_bytes,
            last_updated_unix_ms: None,
            first_noticed_unix_ms: None,
        })
    }
}

/// A stored label the schema CHECK constraint should have rejected (for
/// example after a bad restore), surfaced as a row error instead of a panic.
fn unknown_label(column: usize, what: &str, value: &str) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        column,
        rusqlite::types::Type::Text,
        format!("unknown install event {what} '{value}'").into(),
    )
}

impl InstallEventRow {
    /// Reads `package_key, name, version, source, app_identity_id,
    /// package_json, ts_unix_ms, change_kind, precision, detected_by,
    /// from_version, failure_reason` starting at column `first`.
    fn from_row(row: &rusqlite::Row<'_>, first: usize) -> rusqlite::Result<Self> {
        let change_kind: String = row.get(first + 7)?;
        let precision: String = row.get(first + 8)?;
        Ok(InstallEventRow {
            package: PackageRow::from_row(row, first)?,
            ts_unix_ms: row.get(first + 6)?,
            change: InstallChange::from_columns(
                &change_kind,
                row.get(first + 10)?,
                row.get(first + 11)?,
            )
            .ok_or_else(|| unknown_label(first + 7, "change kind", &change_kind))?,
            precision: TimePrecision::parse(&precision)
                .ok_or_else(|| unknown_label(first + 8, "precision", &precision))?,
            detected_by: row.get(first + 9)?,
        })
    }
}

#[derive(Clone)]
pub struct InstallsRepo {
    pub(crate) writer: StoreWriter,
    pub(crate) pool: ReaderPool,
}

impl InstallsRepo {
    /// Appends install events in one batched write.
    pub async fn record_events(&self, events: Vec<InstallEventRow>) -> Result<(), StoreError> {
        if events.is_empty() {
            return Ok(());
        }
        let encoded = events
            .into_iter()
            .map(|event| Ok((event.package.details_json()?, event)))
            .collect::<Result<Vec<_>, StoreError>>()?;
        self.writer
            .submit(move |tx| {
                let mut stmt = tx.prepare_cached(
                    "INSERT INTO installs_events
                        (ts_unix_ms, change_kind, precision, detected_by, source, package_key, name, version,
                         app_identity_id, from_version, failure_reason, package_json)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                )?;
                for (package_json, event) in &encoded {
                    stmt.execute(params![
                        event.ts_unix_ms,
                        event.change.label(),
                        event.precision.label(),
                        event.detected_by,
                        event.package.source,
                        event.package.key,
                        event.package.name,
                        event.package.version,
                        event.package.app_identity_id,
                        event.change.previous_version(),
                        event.change.failure_reason(),
                        package_json,
                    ])?;
                }
                Ok(())
            })
            .await
    }

    /// Lists events in `query`'s range newest first, optionally for one package source.
    pub fn query_events(
        &self,
        query: RowQuery,
        source: Option<&str>,
    ) -> Result<Vec<InstallEventRow>, StoreError> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(
            "SELECT package_key, name, version, source, app_identity_id, package_json,
                    ts_unix_ms, change_kind, precision, detected_by, from_version, failure_reason
             FROM installs_events
             WHERE ts_unix_ms >= ?1 AND ts_unix_ms < ?2 AND (?3 IS NULL OR source = ?3)
             ORDER BY ts_unix_ms DESC, id DESC LIMIT ?4",
        )?;
        let rows = stmt
            .query_map(
                params![
                    query.range.start_unix_ms(),
                    query.range.end_unix_ms(),
                    source,
                    query.limit
                ],
                |row| InstallEventRow::from_row(row, 0),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Every event at or after `since_unix_ms` with its row id, oldest
    /// first, for planning a history repair.
    pub fn load_events_for_repair(
        &self,
        since_unix_ms: i64,
    ) -> Result<Vec<StoredInstallEvent>, StoreError> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(
            "SELECT id, package_key, name, version, source, app_identity_id, package_json,
                    ts_unix_ms, change_kind, precision, detected_by, from_version, failure_reason
             FROM installs_events
             WHERE ts_unix_ms >= ?1
             ORDER BY ts_unix_ms, id",
        )?;
        let rows = stmt
            .query_map(params![since_unix_ms], |row| {
                Ok(StoredInstallEvent {
                    id: row.get(0)?,
                    event: InstallEventRow::from_row(row, 1)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Applies `repair` in one write. Every pairing must still find its
    /// `installed` and `uninstalled` rows; if any does not, or any statement
    /// fails, nothing of `repair` is kept (other writes sharing the batch
    /// are unaffected) and the error is returned.
    pub async fn apply_pairings(
        &self,
        repair: InstallRepair,
    ) -> Result<InstallRepairStats, StoreError> {
        let rows = repair.pairings.len() + repair.events.len();
        self.writer
            .submit_rows_returning(rows, move |tx| {
                tx.execute_batch("SAVEPOINT install_repair")?;
                match Self::apply_repair_in(tx, &repair) {
                    Ok(stats) => {
                        tx.execute_batch("RELEASE install_repair")?;
                        Ok(Ok(stats))
                    }
                    Err(message) => {
                        tx.execute_batch("ROLLBACK TO install_repair; RELEASE install_repair")?;
                        Ok(Err(message))
                    }
                }
            })
            .await?
            .map_err(StoreError::WriteFailed)
    }

    fn apply_repair_in(
        tx: &rusqlite::Transaction<'_>,
        repair: &InstallRepair,
    ) -> Result<InstallRepairStats, String> {
        let sql = |err: rusqlite::Error| err.to_string();
        let mut stats = InstallRepairStats::default();
        for pairing in &repair.pairings {
            let updated = tx
                .execute(
                    "UPDATE installs_events SET change_kind = 'updated', from_version = ?2
                     WHERE id = ?1 AND change_kind = 'installed'",
                    params![pairing.install_id, pairing.from_version],
                )
                .map_err(sql)?;
            let deleted = tx
                .execute(
                    "DELETE FROM installs_events WHERE id = ?1 AND change_kind = 'uninstalled'",
                    params![pairing.remove_id],
                )
                .map_err(sql)?;
            if updated != 1 || deleted != 1 {
                return Err(format!(
                    "install event {} or removal {} is no longer stored as planned",
                    pairing.install_id, pairing.remove_id
                ));
            }
            stats.pairs_merged += 1;
        }
        for rewrite in &repair.events {
            stats.events += EventsRepo::rewrite_pair_in(tx, rewrite).map_err(sql)?;
        }
        for (key, value) in &repair.settings {
            SettingsRepo::set_in(tx, key, value, repair.now_unix_ms).map_err(sql)?;
        }
        Ok(stats)
    }

    /// Returns the last saved inventory for `scan_source` in saved order
    /// (empty on first run). Each row's `last_updated_unix_ms` is the
    /// `MAX(ts_unix_ms)` across that package's `installs_events` - `None`
    /// when the package has no recorded event (e.g. reconciled at startup
    /// before event tracking, or the install itself predates event tracking).
    pub fn load_inventory(&self, scan_source: &str) -> Result<Vec<PackageRow>, StoreError> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(
            "SELECT ii.package_key, ii.name, ii.version, ii.source, ii.app_identity_id, ii.package_json,
                    (SELECT MAX(ie.ts_unix_ms) FROM installs_events ie WHERE ie.package_key = ii.package_key),
                    (SELECT MAX(ie.ts_unix_ms) FROM installs_events ie
                      WHERE ie.package_key = ii.package_key
                        AND ie.change_kind = 'installed' AND ie.precision = 'detected')
             FROM install_inventory ii WHERE ii.scan_source = ?1 ORDER BY ii.ordinal",
        )?;
        let rows = stmt
            .query_map(params![scan_source], |row| {
                let mut package = PackageRow::from_row(row, 0)?;
                package.last_updated_unix_ms = row.get(6)?;
                package.first_noticed_unix_ms = row.get(7)?;
                Ok(package)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Atomically replaces the saved inventory for `scan_source`.
    pub async fn save_inventory(
        &self,
        scan_source: impl Into<String>,
        records: Vec<PackageRow>,
    ) -> Result<(), StoreError> {
        let scan_source = scan_source.into();
        let encoded = records
            .into_iter()
            .map(|record| Ok((record.details_json()?, record)))
            .collect::<Result<Vec<_>, StoreError>>()?;
        self.writer
            .submit(move |tx| {
                tx.execute(
                    "DELETE FROM install_inventory WHERE scan_source = ?1",
                    params![scan_source],
                )?;
                let mut stmt = tx.prepare_cached(
                    "INSERT INTO install_inventory
                        (scan_source, ordinal, package_key, name, version, source, app_identity_id, package_json)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                )?;
                for (ordinal, (package_json, record)) in encoded.iter().enumerate() {
                    stmt.execute(params![
                        scan_source,
                        ordinal as i64,
                        record.key,
                        record.name,
                        record.version,
                        record.source,
                        record.app_identity_id,
                        package_json,
                    ])?;
                }
                Ok(())
            })
            .await
    }

    /// Appends reliability records in one batched write; records already
    /// stored (same provider and record id) are skipped.
    pub async fn record_reliability(
        &self,
        events: Vec<ReliabilityEventRow>,
    ) -> Result<(), StoreError> {
        if events.is_empty() {
            return Ok(());
        }
        let encoded = events
            .into_iter()
            .map(|event| {
                let details = serde_json::to_string(&ReliabilityDetails {
                    exe_path: event.exe_path.clone(),
                    app_version: event.app_version.clone(),
                    message: event.message.clone(),
                    details: event.details.clone(),
                })?;
                Ok((details, event))
            })
            .collect::<Result<Vec<_>, StoreError>>()?;
        self.writer
            .submit(move |tx| {
                let mut stmt = tx.prepare_cached(
                    "INSERT OR IGNORE INTO reliability_events
                        (ts_unix_ms, kind, provider, source_record_id, app_name, app_identity_id, details_json)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                )?;
                for (details_json, event) in &encoded {
                    stmt.execute(params![
                        event.ts_unix_ms,
                        event.kind,
                        event.provider,
                        event.source_record_id,
                        event.app_name,
                        event.app_identity_id,
                        details_json,
                    ])?;
                }
                Ok(())
            })
            .await
    }

    /// Lists reliability records in `query`'s range newest first.
    pub fn query_reliability(
        &self,
        query: RowQuery,
    ) -> Result<Vec<ReliabilityEventRow>, StoreError> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(
            "SELECT ts_unix_ms, kind, provider, source_record_id, app_name, app_identity_id, details_json
             FROM reliability_events
             WHERE ts_unix_ms >= ?1 AND ts_unix_ms < ?2
             ORDER BY ts_unix_ms DESC, id DESC LIMIT ?3",
        )?;
        let rows = stmt
            .query_map(
                params![
                    query.range.start_unix_ms(),
                    query.range.end_unix_ms(),
                    query.limit
                ],
                |row| {
                    let details: ReliabilityDetails =
                        ColumnCodec::json(6, &row.get::<_, String>(6)?)?;
                    Ok(ReliabilityEventRow {
                        ts_unix_ms: row.get(0)?,
                        kind: row.get(1)?,
                        provider: row.get(2)?,
                        source_record_id: row.get(3)?,
                        app_name: row.get(4)?,
                        app_identity_id: row.get(5)?,
                        exe_path: details.exe_path,
                        app_version: details.app_version,
                        message: details.message,
                        details: details.details,
                    })
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Returns the saved read cursor for `source`, if any.
    pub fn load_cursor(&self, source: &str) -> Result<Option<String>, StoreError> {
        let conn = self.pool.get()?;
        conn.query_row(
            "SELECT cursor FROM install_cursors WHERE source = ?1",
            params![source],
            |row| row.get(0),
        )
        .optional()
        .map_err(StoreError::from)
    }

    /// Inserts or replaces the read cursor for `source`.
    pub async fn save_cursor(
        &self,
        source: impl Into<String>,
        cursor: impl Into<String>,
    ) -> Result<(), StoreError> {
        let source = source.into();
        let cursor = cursor.into();
        self.writer
            .submit(move |tx| {
                tx.execute(
                    "INSERT INTO install_cursors (source, cursor) VALUES (?1, ?2)
                     ON CONFLICT(source) DO UPDATE SET cursor = excluded.cursor",
                    params![source, cursor],
                )?;
                Ok(())
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::TimeRange;
    use crate::test_support::{open_test_store, open_test_store_at};

    fn full_package() -> PackageRow {
        PackageRow {
            key: "msi:abc-123".into(),
            name: "Test App".into(),
            version: Some("1.2.3".into()),
            publisher: Some("ACME".into()),
            source: "msi".into(),
            attributions: vec!["winget".into(), "registry".into()],
            scope: PackageScope::User {
                user: "S-1-5-21-1".into(),
            },
            install_location: Some(r"C:\Program Files\Test".into()),
            installed_at_unix_ms: Some(1_700_000_000_123),
            managed: false,
            hidden: true,
            app_identity_id: Some("app-1".into()),
            extra: BTreeMap::from([
                ("arch".into(), "x64".into()),
                ("uninstall_string".into(), "msiexec /x".into()),
            ]),
            size_bytes: Some(u64::MAX),
            last_updated_unix_ms: None,
            first_noticed_unix_ms: None,
        }
    }

    fn sparse_package() -> PackageRow {
        PackageRow {
            key: "dpkg:openssl".into(),
            name: "openssl".into(),
            version: None,
            publisher: None,
            source: "dpkg".into(),
            attributions: Vec::new(),
            scope: PackageScope::System,
            install_location: None,
            installed_at_unix_ms: None,
            managed: true,
            hidden: false,
            app_identity_id: None,
            extra: BTreeMap::new(),
            size_bytes: None,
            last_updated_unix_ms: None,
            first_noticed_unix_ms: None,
        }
    }

    fn all_range() -> RowQuery {
        RowQuery::new(TimeRange::from_unix_ms(i64::MIN, i64::MAX), 100)
    }

    #[tokio::test]
    async fn events_round_trip_every_change_kind_newest_first() {
        let store = open_test_store().await;
        let events = vec![
            InstallEventRow {
                package: sparse_package(),
                change: InstallChange::Installed,
                ts_unix_ms: 1_000,
                precision: TimePrecision::Exact,
                detected_by: "dpkg".into(),
            },
            InstallEventRow {
                package: full_package(),
                change: InstallChange::Updated {
                    from_version: Some("1.0".into()),
                },
                ts_unix_ms: 2_000,
                precision: TimePrecision::ApproximateAtStartup,
                detected_by: "registry".into(),
            },
            InstallEventRow {
                package: sparse_package(),
                change: InstallChange::Updated { from_version: None },
                ts_unix_ms: 3_000,
                precision: TimePrecision::Detected,
                detected_by: "dpkg".into(),
            },
            InstallEventRow {
                package: full_package(),
                change: InstallChange::Failed {
                    reason: "MSI 1603".into(),
                },
                ts_unix_ms: 4_000,
                precision: TimePrecision::Exact,
                detected_by: "msi".into(),
            },
            InstallEventRow {
                package: full_package(),
                change: InstallChange::Uninstalled,
                ts_unix_ms: 5_000,
                precision: TimePrecision::Detected,
                detected_by: "registry".into(),
            },
        ];
        store
            .installs()
            .record_events(events.clone())
            .await
            .expect("record events");

        let mut newest_first = events.clone();
        newest_first.reverse();
        assert_eq!(
            store
                .installs()
                .query_events(all_range(), None)
                .expect("query"),
            newest_first
        );

        let dpkg_only: Vec<_> = newest_first
            .iter()
            .filter(|e| e.package.source == "dpkg")
            .cloned()
            .collect();
        assert_eq!(
            store
                .installs()
                .query_events(all_range(), Some("dpkg"))
                .expect("query by source"),
            dpkg_only
        );

        let window = RowQuery::new(TimeRange::from_unix_ms(2_000, 4_000), 1);
        assert_eq!(
            store
                .installs()
                .query_events(window, None)
                .expect("query window"),
            vec![events[2].clone()],
            "range is half-open and limit applies after newest-first ordering"
        );
    }

    #[tokio::test]
    async fn reliability_records_round_trip_skip_duplicates_and_sort_newest_first() {
        let store = open_test_store().await;
        let repo = store.installs();
        let crash = ReliabilityEventRow {
            ts_unix_ms: 1_000,
            kind: "crash".into(),
            provider: "Application Error".into(),
            source_record_id: 309_721,
            app_name: "app.exe".into(),
            app_identity_id: Some("exe:app".into()),
            exe_path: Some(r"C:\app.exe".into()),
            app_version: Some("1.0".into()),
            message: Some("c0000005".into()),
            details: BTreeMap::from([
                ("Exception code".to_string(), "c0000005".to_string()),
                ("Severity".to_string(), "Error".to_string()),
            ]),
        };
        let failure = ReliabilityEventRow {
            ts_unix_ms: 2_000,
            kind: "disk_error".into(),
            provider: "MsiInstaller".into(),
            source_record_id: 309_721,
            app_name: "Tool".into(),
            app_identity_id: None,
            exe_path: None,
            app_version: None,
            message: None,
            details: BTreeMap::new(),
        };
        repo.record_reliability(vec![crash.clone(), failure.clone()])
            .await
            .expect("record");
        let mut duplicate = crash.clone();
        duplicate.app_name = "renamed".into();
        repo.record_reliability(vec![duplicate])
            .await
            .expect("duplicate ignored");

        assert_eq!(
            repo.query_reliability(all_range()).expect("query"),
            vec![failure, crash.clone()]
        );
        let window = RowQuery::new(TimeRange::from_unix_ms(0, 2_000), 10);
        assert_eq!(repo.query_reliability(window).expect("window"), vec![crash]);
    }

    #[tokio::test]
    async fn reliability_rows_saved_without_details_read_back_with_an_empty_map() {
        let store = open_test_store().await;
        store
            .writer()
            .submit(|tx| {
                tx.execute(
                    "INSERT INTO reliability_events (ts_unix_ms, kind, provider, source_record_id, app_name, app_identity_id, details_json)
                     VALUES (5, 'crash', 'Application Error', 1, 'old.exe', NULL, ?1)",
                    [r#"{"exe_path":null,"app_version":null,"message":"m"}"#],
                )?;
                Ok(())
            })
            .await
            .expect("legacy row");
        let rows = store
            .installs()
            .query_reliability(all_range())
            .expect("query");
        assert_eq!(rows.len(), 1);
        assert!(rows[0].details.is_empty());
        assert_eq!(rows[0].message.as_deref(), Some("m"));
    }

    #[tokio::test]
    async fn packages_saved_before_size_bytes_existed_read_back_as_unknown() {
        let store = open_test_store().await;
        store
            .writer()
            .submit(|tx| {
                tx.execute(
                    "INSERT INTO install_inventory (scan_source, ordinal, package_key, name, source, package_json)
                     VALUES ('dpkg', 0, 'dpkg:openssl', 'openssl', 'dpkg', ?1)",
                    [r#"{"publisher":null,"attributions":[],"scope":"System","install_location":null,"installed_at_unix_ms":null,"managed":true,"hidden":false,"extra":{}}"#],
                )?;
                Ok(())
            })
            .await
            .expect("pre-2-13 row");
        assert_eq!(
            store.installs().load_inventory("dpkg").expect("load"),
            vec![sparse_package()]
        );
    }

    #[tokio::test]
    async fn inventory_and_cursors_survive_a_restart() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("store.db");
        let inventory = vec![full_package(), sparse_package()];
        {
            let store = open_test_store_at(&db_path).await;
            let repo = store.installs();
            assert!(repo.load_inventory("msi").expect("empty").is_empty());
            assert_eq!(repo.load_cursor("msi").expect("no cursor"), None);
            repo.save_inventory("msi", vec![sparse_package()])
                .await
                .expect("first save");
            repo.save_inventory("msi", inventory.clone())
                .await
                .expect("replace");
            repo.save_inventory("dpkg", vec![sparse_package()])
                .await
                .expect("other source");
            repo.save_cursor("msi", "record-1").await.expect("cursor");
            repo.save_cursor("msi", "record-2").await.expect("cursor 2");
        }

        let store = open_test_store_at(&db_path).await;
        let repo = store.installs();
        assert_eq!(repo.load_inventory("msi").expect("load"), inventory);
        assert_eq!(
            repo.load_inventory("dpkg").expect("load dpkg"),
            vec![sparse_package()]
        );
        assert_eq!(
            repo.load_cursor("msi").expect("cursor"),
            Some("record-2".into())
        );
    }

    #[tokio::test]
    async fn load_inventory_reports_the_latest_event_per_package() {
        let store = open_test_store().await;
        let repo = store.installs();

        // `full_package()`'s key gets two events plus a third, unrelated
        // key's event with a later timestamp - the query must key strictly
        // off `package_key`, not table order or row count, and take the max
        // rather than the latest-inserted row. `sparse_package()` gets no
        // events at all, so it must stay `None`.
        let updated_key = full_package().key;
        let mut other_key_package = sparse_package();
        other_key_package.key = "dpkg:unrelated".into();
        let events = vec![
            InstallEventRow {
                package: full_package(),
                change: InstallChange::Installed,
                ts_unix_ms: 1_000,
                precision: TimePrecision::Exact,
                detected_by: "msi".into(),
            },
            InstallEventRow {
                package: full_package(),
                change: InstallChange::Updated { from_version: None },
                ts_unix_ms: 3_000,
                precision: TimePrecision::Detected,
                detected_by: "msi".into(),
            },
            // A different package's later event must not leak into
            // `updated_key`'s max.
            InstallEventRow {
                package: other_key_package,
                change: InstallChange::Installed,
                ts_unix_ms: 9_000,
                precision: TimePrecision::Exact,
                detected_by: "dpkg".into(),
            },
        ];
        repo.record_events(events).await.expect("record events");
        repo.save_inventory("msi", vec![full_package(), sparse_package()])
            .await
            .expect("save inventory");

        let inventory = repo.load_inventory("msi").expect("load");
        let updated = inventory
            .iter()
            .find(|row| row.key == updated_key)
            .expect("updated package present");
        assert_eq!(updated.last_updated_unix_ms, Some(3_000));

        let unchanged = inventory
            .iter()
            .find(|row| row.key == sparse_package().key)
            .expect("unchanged package present");
        assert_eq!(
            unchanged.last_updated_unix_ms, None,
            "sparse_package has no recorded events"
        );
    }

    #[tokio::test]
    async fn load_inventory_reports_when_an_install_was_first_noticed() {
        let store = open_test_store().await;
        let repo = store.installs();
        let event = |package: PackageRow, ts_unix_ms, precision| InstallEventRow {
            package,
            change: InstallChange::Installed,
            ts_unix_ms,
            precision,
            detected_by: "test".into(),
        };
        let mut baseline = sparse_package();
        baseline.key = "dpkg:baseline".into();
        let mut reinstalled = sparse_package();
        reinstalled.key = "dpkg:reinstalled".into();
        let mut dated = full_package();
        dated.key = "msi:dated".into();
        repo.record_events(vec![
            event(baseline.clone(), 1_000, TimePrecision::ApproximateAtStartup),
            event(reinstalled.clone(), 2_000, TimePrecision::Detected),
            event(reinstalled.clone(), 5_000, TimePrecision::Detected),
            event(dated.clone(), 3_000, TimePrecision::Detected),
        ])
        .await
        .expect("record events");
        repo.save_inventory("all", vec![baseline, reinstalled, dated])
            .await
            .expect("save inventory");

        let inventory = repo.load_inventory("all").expect("load");
        let noticed: Vec<_> = inventory.iter().map(|r| r.first_noticed_unix_ms).collect();
        assert_eq!(noticed, vec![None, Some(5_000), Some(3_000)]);
        assert_eq!(
            inventory[2].installed_at_unix_ms,
            Some(1_700_000_000_123),
            "a registry install date is left untouched"
        );
    }

    mod repair {
        use super::*;
        use crate::query::TimeRange;
        use crate::repos::events::{
            EventCriticality, EventFilter, EventLocator, EventPairRewrite, NewEvent,
        };

        const USER: &str = "win:S-1-5-21-1-1001";
        const MARKER: &str = "installs.repair.pairing";

        fn change(key: &str, version: &str, change: InstallChange, ts: i64) -> InstallEventRow {
            let mut package = sparse_package();
            package.key = key.into();
            package.name = key.into();
            package.version = Some(version.into());
            InstallEventRow {
                package,
                change,
                ts_unix_ms: ts,
                precision: TimePrecision::Detected,
                detected_by: "dpkg".into(),
            }
        }

        fn row(kind: &str, ts: i64, key: &str, version: &str) -> NewEvent {
            NewEvent {
                ts_unix_ms: ts,
                kind: kind.into(),
                criticality: EventCriticality::Notify,
                title: format!("{kind}: {key}"),
                summary: format!("{key} {version}"),
                details: None,
                source_ref: Some(format!(r#"{{"InstallPackage":{{"key":"{key}"}}}}"#)),
                dedup_key: Some(format!("install:{kind}:{key}:{version}")),
                fields: Vec::new(),
                path: None,
            }
        }

        fn locate(event: &NewEvent) -> EventLocator {
            EventLocator {
                kind: event.kind.clone(),
                ts_unix_ms: event.ts_unix_ms,
                dedup_key: event.dedup_key.clone().expect("dedup key"),
            }
        }

        fn updated_row(ts: i64) -> NewEvent {
            NewEvent {
                fields: vec![("from_version".into(), "1.0".into())],
                ..row("install_updated", ts, "dpkg:tool-2", "2.0")
            }
        }

        /// Removal of `tool-1` 1.0, install of `tool-2` 2.0 a minute later,
        /// and an unrelated install, in both tables. Returns the store, the
        /// three install event ids and the two event-log ids of the pair.
        async fn fixture() -> (crate::Store, [i64; 3], [i64; 2]) {
            let store = open_test_store().await;
            store
                .installs()
                .record_events(vec![
                    change("dpkg:tool-1", "1.0", InstallChange::Uninstalled, 1_000),
                    change("dpkg:tool-2", "2.0", InstallChange::Installed, 61_000),
                    change("dpkg:other", "5.0", InstallChange::Installed, 62_000),
                ])
                .await
                .expect("record");
            let ids: Vec<i64> = store
                .installs()
                .load_events_for_repair(i64::MIN)
                .expect("load")
                .iter()
                .map(|stored| stored.id)
                .collect();
            let events = store.events();
            events.ensure_user(USER, 0).await.expect("user");
            let removed = events
                .insert(row("install_removed", 1_000, "dpkg:tool-1", "1.0"))
                .await
                .expect("removed row");
            let added = events
                .insert(row("install_added", 61_000, "dpkg:tool-2", "2.0"))
                .await
                .expect("added row");
            events
                .insert(row("install_added", 62_000, "dpkg:other", "5.0"))
                .await
                .expect("other");
            (store, [ids[0], ids[1], ids[2]], [removed, added])
        }

        fn pair_repair(ids: [i64; 3]) -> InstallRepair {
            InstallRepair {
                pairings: vec![InstallPairing {
                    remove_id: ids[0],
                    install_id: ids[1],
                    from_version: Some("1.0".into()),
                }],
                events: vec![EventPairRewrite {
                    kept: Some(locate(&row("install_added", 61_000, "dpkg:tool-2", "2.0"))),
                    dropped: Some(locate(&row("install_removed", 1_000, "dpkg:tool-1", "1.0"))),
                    replacement: Some(updated_row(61_000)),
                }],
                settings: vec![(MARKER.into(), vec![1])],
                now_unix_ms: 99,
            }
        }

        fn snapshot(store: &crate::Store) -> (Vec<StoredInstallEvent>, Vec<(i64, String, bool)>) {
            let installs = store
                .installs()
                .load_events_for_repair(i64::MIN)
                .expect("load");
            let events = store
                .events()
                .list(
                    USER,
                    &EventFilter::new(TimeRange::from_unix_ms(i64::MIN, i64::MAX), 100),
                )
                .expect("list")
                .into_iter()
                .map(|row| (row.id, row.kind, row.read))
                .collect();
            (installs, events)
        }

        #[tokio::test]
        async fn load_for_repair_returns_ids_oldest_first() {
            let (store, ids, _) = fixture().await;
            let loaded = store
                .installs()
                .load_events_for_repair(61_000)
                .expect("load");
            let seen: Vec<_> = loaded.iter().map(|s| (s.id, s.event.ts_unix_ms)).collect();
            assert_eq!(seen, vec![(ids[1], 61_000), (ids[2], 62_000)]);
            assert!(ids[0] < ids[1] && ids[1] < ids[2]);
        }

        #[tokio::test]
        async fn a_pairing_merges_into_the_install_row_and_keeps_its_read_state() {
            let (store, ids, [removed, added]) = fixture().await;
            let events = store.events();
            events.mark_read(USER, vec![added], 5).await.expect("read");
            assert_eq!(events.unread_count(USER).expect("count"), 2);

            let stats = store
                .installs()
                .apply_pairings(pair_repair(ids))
                .await
                .expect("apply");
            assert_eq!(stats.pairs_merged, 1);
            assert_eq!(stats.events.rewritten, 1);
            assert_eq!(stats.events.deleted, 1);

            let (installs, rows) = snapshot(&store);
            assert_eq!(installs.len(), 2);
            assert_eq!(installs[0].id, ids[1], "the install row keeps its id");
            assert_eq!(
                installs[0].event.change,
                InstallChange::Updated {
                    from_version: Some("1.0".into())
                }
            );
            assert_eq!(installs[0].event.ts_unix_ms, 61_000);
            assert_eq!(installs[0].event.precision, TimePrecision::Detected);
            assert_eq!(installs[0].event.package.key, "dpkg:tool-2");
            assert_eq!(installs[1].id, ids[2]);
            assert_eq!(installs[1].event.change, InstallChange::Installed);

            assert!(rows.iter().all(|(id, _, _)| *id != removed));
            assert!(rows.contains(&(added, "install_updated".into(), true)));
            assert_eq!(events.unread_count(USER).expect("count"), 1);
            let merged = events.get(USER, added).expect("get").expect("row");
            assert_eq!(
                merged.dedup_key.as_deref(),
                Some("install:install_updated:dpkg:tool-2:2.0")
            );
            assert_eq!(
                merged.fields,
                vec![("from_version".to_string(), "1.0".to_string())]
            );
            assert_eq!(merged.criticality, EventCriticality::Notify);

            let marker = store.settings().get(MARKER).expect("get").expect("marker");
            assert_eq!(marker.value, vec![1]);
            assert_eq!(marker.updated_at_unix_ms, 99);
        }

        #[tokio::test]
        async fn a_stale_pairing_leaves_everything_untouched() {
            let (store, ids, _) = fixture().await;
            let before = snapshot(&store);
            let mut repair = pair_repair(ids);
            repair.pairings.push(InstallPairing {
                remove_id: ids[2],
                install_id: ids[1],
                from_version: None,
            });

            let err = store
                .installs()
                .apply_pairings(repair)
                .await
                .expect_err("stale");
            assert!(
                err.to_string().contains("no longer stored as planned"),
                "{err}"
            );
            assert_eq!(snapshot(&store), before);
            assert!(store.settings().get(MARKER).expect("get").is_none());
        }

        #[tokio::test]
        async fn a_failed_repair_does_not_fail_other_writes_in_its_batch() {
            let (store, ids, _) = fixture().await;
            let mut repair = pair_repair(ids);
            repair.pairings[0].remove_id = ids[2];
            let installs = store.installs();
            let other = installs.save_cursor("dpkg", "cursor-1");
            let (repaired, saved) = tokio::join!(installs.apply_pairings(repair), other);
            assert!(repaired.is_err());
            saved.expect("the unrelated write commits");
            assert_eq!(
                installs.load_cursor("dpkg").expect("cursor").as_deref(),
                Some("cursor-1")
            );
            assert_eq!(
                installs
                    .load_events_for_repair(i64::MIN)
                    .expect("load")
                    .len(),
                3
            );
        }

        #[tokio::test]
        async fn a_missing_kept_row_rewrites_the_dropped_one_and_no_replacement_deletes_both() {
            let (store, ids, [removed, _]) = fixture().await;
            let mut repair = pair_repair(ids);
            repair.events[0].kept = Some(locate(&row("install_added", 61_000, "dpkg:gone", "2.0")));
            let stats = store
                .installs()
                .apply_pairings(repair)
                .await
                .expect("apply");
            assert_eq!((stats.events.rewritten, stats.events.deleted), (1, 0));
            let merged = store
                .events()
                .get(USER, removed)
                .expect("get")
                .expect("row");
            assert_eq!(merged.kind, "install_updated");
            assert_eq!(merged.ts_unix_ms, 61_000);

            let (store, ids, [removed, added_again]) = fixture().await;
            let mut repair = pair_repair(ids);
            repair.events[0].replacement = None;
            let stats = store
                .installs()
                .apply_pairings(repair)
                .await
                .expect("apply");
            assert_eq!((stats.events.rewritten, stats.events.deleted), (0, 2));
            assert!(store.events().get(USER, removed).expect("get").is_none());
            assert!(store
                .events()
                .get(USER, added_again)
                .expect("get")
                .is_none());
        }
    }
}
