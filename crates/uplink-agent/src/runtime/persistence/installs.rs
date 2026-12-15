//! [`InstallsPersistence`] over `InstallsRepo`: events, per-source inventory
//! snapshots and journal cursors, so reconciles diff against the last saved
//! inventory instead of re-reporting every package.

use async_trait::async_trait;
use uplink_collectors::error::PersistError;
use uplink_collectors::installs::common::InstallsPersistence;
use uplink_proto::installs::{
    InstallEvent, InstallEventKind, InstallScope, PackageKey, PackageRecord, PackageSourceKind,
    ReliabilityEvent, ReliabilityKind, TimestampPrecision,
};
use uplink_proto::query::EventQuery;
use uplink_store::repos::installs::{
    InstallChange, InstallEventRow, InstallsRepo, PackageRow, PackageScope, ReliabilityEventRow,
    TimePrecision,
};

use super::labels::StoreLabel;
use super::{BlockingRead, StoreBridge};

pub struct StoreInstallsPersistence {
    repo: InstallsRepo,
}

impl StoreInstallsPersistence {
    pub fn new(repo: InstallsRepo) -> Self {
        Self { repo }
    }
}

/// Proto <-> store row mapping.
pub(crate) struct InstallRows;

impl InstallRows {
    fn package(record: PackageRecord) -> PackageRow {
        PackageRow {
            key: record.key.0,
            name: record.name,
            version: record.version,
            publisher: record.publisher,
            source: record.source.store_label().to_string(),
            attributions: record
                .attributions
                .iter()
                .map(|kind| kind.store_label().to_string())
                .collect(),
            scope: match record.scope {
                InstallScope::System => PackageScope::System,
                InstallScope::User { user } => PackageScope::User { user },
            },
            install_location: record.install_location,
            installed_at_unix_ms: record.installed_at_unix_ms,
            managed: record.managed,
            hidden: record.hidden,
            app_identity_id: record.app_identity_id,
            extra: record.extra,
            size_bytes: record.size_bytes,
            // Store-computed at read time (`InstallsRepo::load_inventory`'s
            // per-package `MAX(ts_unix_ms)`) - never persisted from the
            // caller's value, so a stale/forged one can't stick around.
            last_updated_unix_ms: None,
            first_noticed_unix_ms: None,
        }
    }

    fn record(row: PackageRow) -> Result<PackageRecord, PersistError> {
        Ok(PackageRecord {
            key: PackageKey(row.key),
            name: row.name,
            version: row.version,
            publisher: row.publisher,
            source: PackageSourceKind::from_store_label(&row.source)?,
            attributions: row
                .attributions
                .iter()
                .map(|label| PackageSourceKind::from_store_label(label))
                .collect::<Result<_, _>>()?,
            scope: match row.scope {
                PackageScope::System => InstallScope::System,
                PackageScope::User { user } => InstallScope::User { user },
            },
            install_location: row.install_location,
            installed_at_unix_ms: row.installed_at_unix_ms,
            managed: row.managed,
            hidden: row.hidden,
            app_identity_id: row.app_identity_id,
            extra: row.extra,
            size_bytes: row.size_bytes,
            last_updated_unix_ms: row.last_updated_unix_ms,
            first_noticed_unix_ms: row.first_noticed_unix_ms,
        })
    }

    fn reliability_row(event: ReliabilityEvent) -> Result<ReliabilityEventRow, PersistError> {
        Ok(ReliabilityEventRow {
            ts_unix_ms: event.ts_unix_ms,
            kind: event.kind.store_label().to_string(),
            source_record_id: i64::try_from(event.source_record_id).map_err(|_| {
                PersistError(format!("record id {} out of range", event.source_record_id))
            })?,
            provider: event.provider,
            app_name: event.app_name,
            app_identity_id: event.app_identity_id,
            exe_path: event.exe_path,
            app_version: event.app_version,
            message: event.message,
            details: event.details,
        })
    }

    fn reliability(row: ReliabilityEventRow) -> Result<ReliabilityEvent, PersistError> {
        Ok(ReliabilityEvent {
            kind: ReliabilityKind::from_store_label(&row.kind)?,
            source_record_id: u64::try_from(row.source_record_id).map_err(|_| {
                PersistError(format!("record id {} out of range", row.source_record_id))
            })?,
            provider: row.provider,
            app_name: row.app_name,
            app_identity_id: row.app_identity_id,
            exe_path: row.exe_path,
            app_version: row.app_version,
            ts_unix_ms: row.ts_unix_ms,
            message: row.message,
            details: row.details,
        })
    }

    fn event(event: InstallEvent) -> InstallEventRow {
        InstallEventRow {
            detected_by: event.detected_by.store_label().to_string(),
            package: Self::package(event.package),
            change: match event.kind {
                InstallEventKind::Installed => InstallChange::Installed,
                InstallEventKind::Updated { from_version } => {
                    InstallChange::Updated { from_version }
                }
                InstallEventKind::Uninstalled => InstallChange::Uninstalled,
                InstallEventKind::Failed { reason } => InstallChange::Failed { reason },
            },
            ts_unix_ms: event.ts_unix_ms,
            precision: match event.precision {
                TimestampPrecision::Exact => TimePrecision::Exact,
                TimestampPrecision::Detected => TimePrecision::Detected,
                TimestampPrecision::ApproximateAtStartup => TimePrecision::ApproximateAtStartup,
            },
        }
    }

    pub(crate) fn from_event(row: InstallEventRow) -> Result<InstallEvent, PersistError> {
        Ok(InstallEvent {
            detected_by: PackageSourceKind::from_store_label(&row.detected_by)?,
            package: Self::record(row.package)?,
            kind: match row.change {
                InstallChange::Installed => InstallEventKind::Installed,
                InstallChange::Updated { from_version } => {
                    InstallEventKind::Updated { from_version }
                }
                InstallChange::Uninstalled => InstallEventKind::Uninstalled,
                InstallChange::Failed { reason } => InstallEventKind::Failed { reason },
            },
            ts_unix_ms: row.ts_unix_ms,
            precision: match row.precision {
                TimePrecision::Exact => TimestampPrecision::Exact,
                TimePrecision::Detected => TimestampPrecision::Detected,
                TimePrecision::ApproximateAtStartup => TimestampPrecision::ApproximateAtStartup,
            },
        })
    }
}

#[async_trait]
impl InstallsPersistence for StoreInstallsPersistence {
    async fn record_events(&self, events: Vec<InstallEvent>) -> Result<(), PersistError> {
        let rows = events.into_iter().map(InstallRows::event).collect();
        self.repo
            .record_events(rows)
            .await
            .map_err(StoreBridge::error)
    }

    async fn query_events(
        &self,
        query: EventQuery,
        source: Option<PackageSourceKind>,
    ) -> Result<Vec<InstallEvent>, PersistError> {
        let source = source.as_ref().map(|kind| kind.store_label().to_string());
        BlockingRead::run(&self.repo, move |repo| {
            repo.query_events(StoreBridge::rows(query), source.as_deref())
                .map_err(StoreBridge::error)?
                .into_iter()
                .map(InstallRows::from_event)
                .collect()
        })
        .await
    }

    async fn load_inventory(
        &self,
        source: &PackageSourceKind,
    ) -> Result<Vec<PackageRecord>, PersistError> {
        let source = source.store_label().to_string();
        BlockingRead::run(&self.repo, move |repo| {
            repo.load_inventory(&source)
                .map_err(StoreBridge::error)?
                .into_iter()
                .map(InstallRows::record)
                .collect()
        })
        .await
    }

    async fn save_inventory(
        &self,
        source: &PackageSourceKind,
        records: Vec<PackageRecord>,
    ) -> Result<(), PersistError> {
        let rows = records.into_iter().map(InstallRows::package).collect();
        self.repo
            .save_inventory(source.store_label(), rows)
            .await
            .map_err(StoreBridge::error)
    }

    async fn load_cursor(
        &self,
        source: &PackageSourceKind,
    ) -> Result<Option<String>, PersistError> {
        let source = source.store_label().to_string();
        BlockingRead::run(&self.repo, move |repo| {
            repo.load_cursor(&source).map_err(StoreBridge::error)
        })
        .await
    }

    async fn save_cursor(
        &self,
        source: &PackageSourceKind,
        cursor: String,
    ) -> Result<(), PersistError> {
        self.repo
            .save_cursor(source.store_label(), cursor)
            .await
            .map_err(StoreBridge::error)
    }

    async fn record_reliability(&self, events: Vec<ReliabilityEvent>) -> Result<(), PersistError> {
        let rows = events
            .into_iter()
            .map(InstallRows::reliability_row)
            .collect::<Result<_, _>>()?;
        self.repo
            .record_reliability(rows)
            .await
            .map_err(StoreBridge::error)
    }

    async fn query_reliability(
        &self,
        query: EventQuery,
    ) -> Result<Vec<ReliabilityEvent>, PersistError> {
        BlockingRead::run(&self.repo, move |repo| {
            repo.query_reliability(StoreBridge::rows(query))
                .map_err(StoreBridge::error)?
                .into_iter()
                .map(InstallRows::reliability)
                .collect()
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::runtime::test_support::TempStore;
    use uplink_collectors::installs::common::InventoryDiff;
    use uplink_proto::query::TimeRange;

    fn full_record() -> PackageRecord {
        PackageRecord {
            key: PackageKey::product_code("{ABC-123}"),
            name: "Test App".into(),
            version: Some("1.2.3".into()),
            publisher: Some("ACME".into()),
            source: PackageSourceKind::Msi,
            attributions: vec![
                PackageSourceKind::Winget,
                PackageSourceKind::Other("nix".into()),
            ],
            scope: InstallScope::User {
                user: "S-1-5-21-1".into(),
            },
            install_location: Some(r"C:\Program Files\Test".into()),
            installed_at_unix_ms: Some(1_700_000_000_123),
            managed: false,
            hidden: true,
            app_identity_id: Some("app-1".into()),
            extra: BTreeMap::from([("arch".into(), "x64".into())]),
            size_bytes: Some(52_428_800),
            last_updated_unix_ms: None,
            first_noticed_unix_ms: None,
        }
    }

    fn sparse_record(name: &str) -> PackageRecord {
        PackageRecord::new(
            PackageKey::source_name(&PackageSourceKind::Dpkg, name),
            name,
            PackageSourceKind::Dpkg,
        )
    }

    fn all() -> EventQuery {
        EventQuery::new(TimeRange::new(i64::MIN, i64::MAX), 100)
    }

    #[tokio::test]
    async fn events_inventory_and_cursors_round_trip() {
        let temp = TempStore::open().await;
        let store = StoreInstallsPersistence::new(temp.store.installs());
        let event = |package, kind, ts_unix_ms, precision, detected_by| InstallEvent {
            package,
            kind,
            ts_unix_ms,
            precision,
            detected_by,
        };
        let events = vec![
            event(
                sparse_record("openssl"),
                InstallEventKind::Installed,
                1_000,
                TimestampPrecision::Exact,
                PackageSourceKind::Dpkg,
            ),
            event(
                full_record(),
                InstallEventKind::Updated {
                    from_version: Some("1.0".into()),
                },
                2_000,
                TimestampPrecision::ApproximateAtStartup,
                PackageSourceKind::WindowsRegistry,
            ),
            event(
                full_record(),
                InstallEventKind::Failed {
                    reason: "MSI 1603".into(),
                },
                3_000,
                TimestampPrecision::Detected,
                PackageSourceKind::Other("custom".into()),
            ),
            event(
                sparse_record("curl"),
                InstallEventKind::Uninstalled,
                4_000,
                TimestampPrecision::Detected,
                PackageSourceKind::Dpkg,
            ),
        ];
        store.record_events(events.clone()).await.unwrap();

        let mut newest_first = events.clone();
        newest_first.reverse();
        assert_eq!(store.query_events(all(), None).await.unwrap(), newest_first);
        assert_eq!(
            store
                .query_events(all(), Some(PackageSourceKind::Msi))
                .await
                .unwrap(),
            vec![events[2].clone(), events[1].clone()]
        );
        let window = EventQuery::new(TimeRange::new(2_000, 4_000), 0);
        assert_eq!(
            store.query_events(window, None).await.unwrap(),
            vec![events[2].clone()],
            "a zero limit is clamped to one row"
        );

        let inventory = vec![full_record(), sparse_record("openssl")];
        let msi = PackageSourceKind::Msi;
        assert!(store.load_inventory(&msi).await.unwrap().is_empty());
        store.save_inventory(&msi, inventory.clone()).await.unwrap();

        // `load_inventory` fills `last_updated_unix_ms` from the events
        // recorded above (`MAX(ts_unix_ms)` per `package_key`), even though
        // neither `full_record()` nor `sparse_record()` set it - full_record's
        // "msi:abc-123" key last moved at ts 3_000, sparse_record("openssl")'s
        // "dpkg:openssl" key only ever fired the ts 1_000 install.
        let mut expected_inventory = inventory;
        expected_inventory[0].last_updated_unix_ms = Some(3_000);
        expected_inventory[1].last_updated_unix_ms = Some(1_000);
        assert_eq!(
            store.load_inventory(&msi).await.unwrap(),
            expected_inventory
        );

        assert_eq!(store.load_cursor(&msi).await.unwrap(), None);
        store.save_cursor(&msi, "record-9".into()).await.unwrap();
        assert_eq!(
            store.load_cursor(&msi).await.unwrap(),
            Some("record-9".into())
        );
    }

    #[tokio::test]
    async fn reliability_records_round_trip_newest_first_without_duplicates() {
        let temp = TempStore::open().await;
        let store = StoreInstallsPersistence::new(temp.store.installs());
        let hang = ReliabilityEvent {
            kind: ReliabilityKind::Hang,
            app_name: "p4v.exe".into(),
            app_identity_id: Some("exe:p4v".into()),
            exe_path: Some(r"C:\Program Files\Perforce\p4v.exe".into()),
            app_version: Some("2026.2".into()),
            ts_unix_ms: 2_000,
            source_record_id: 309_311,
            provider: "Application Hang".into(),
            message: Some("Top level window is idle".into()),
            details: BTreeMap::from([("Severity".to_string(), "Error".to_string())]),
        };
        let failure = ReliabilityEvent {
            kind: ReliabilityKind::HardwareError,
            app_name: "Tool".into(),
            app_identity_id: None,
            exe_path: None,
            app_version: None,
            ts_unix_ms: 1_000,
            source_record_id: 12,
            provider: "MsiInstaller".into(),
            message: None,
            details: BTreeMap::new(),
        };
        store
            .record_reliability(vec![failure.clone(), hang.clone()])
            .await
            .unwrap();
        store.record_reliability(vec![hang.clone()]).await.unwrap();
        assert_eq!(
            store.query_reliability(all()).await.unwrap(),
            vec![hang, failure]
        );
    }

    /// Mirrors the OS backends' reconcile: load the saved inventory, diff,
    /// record events, save the current inventory.
    async fn reconcile(store: &dyn InstallsPersistence, current: &[PackageRecord]) -> usize {
        let kind = PackageSourceKind::Dpkg;
        let previous = store.load_inventory(&kind).await.unwrap();
        let events = InventoryDiff::new().diff(
            &previous,
            current,
            1_000,
            TimestampPrecision::Detected,
            &kind,
        );
        store.record_events(events.clone()).await.unwrap();
        store.save_inventory(&kind, current.to_vec()).await.unwrap();
        events.len()
    }

    #[tokio::test]
    async fn an_unchanged_inventory_reports_no_events_on_later_cycles() {
        let temp = TempStore::open().await;
        let current = [sparse_record("openssl"), sparse_record("curl")];

        let first = StoreInstallsPersistence::new(temp.store.installs());
        assert_eq!(reconcile(&first, &current).await, 2);
        assert_eq!(reconcile(&first, &current).await, 0);

        let restarted = StoreInstallsPersistence::new(temp.store.installs());
        assert_eq!(reconcile(&restarted, &current).await, 0);
        assert_eq!(restarted.query_events(all(), None).await.unwrap().len(), 2);
    }
}
