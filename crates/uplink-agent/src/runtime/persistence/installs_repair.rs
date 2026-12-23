//! [`InstallsRepair`]: a one-time repair of install history recorded before
//! removals and installs of one product were paired into updates.
//!
//! Runs at agent start, before the installs collector, once per database:
//!
//! 1. [`RepairPlanner`] finds the stored `uninstalled` plus `installed`
//!    pairs that are one update.
//! 2. Nothing found: the done marker is written and nothing else changes.
//! 3. Otherwise the database is copied to `<db>.pre-install-repair` first;
//!    without a copy (too large, too little free space, copy failed) nothing
//!    changes and the next start tries again.
//! 4. One store write merges every pair (the install row becomes `updated`
//!    and keeps its id, the removal row goes), rewrites the matching rows of
//!    the unified event log the same way, and writes the done marker. It
//!    applies entirely or not at all; a failure is logged and retried on
//!    the next start.
//! 5. The start after a repair deletes the copy.
//!
//! Alert history is left alone: those notifications were really sent.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use uplink_collectors::error::PersistError;
use uplink_collectors::installs::common::{RepairPairing, RepairPlanner};
use uplink_collectors::service::{settings_key, SettingsStore};
use uplink_proto::alerts::AlertInput;
use uplink_proto::codec::FrameCodec;
use uplink_proto::events::{EventSettings, ExclusionMatcher};
use uplink_proto::installs::{InstallEvent, PILLAR};
use uplink_store::repos::events::{EventLocator, EventPairRewrite};
use uplink_store::repos::installs::{InstallPairing, InstallRepair, InstallRepairStats};
use uplink_store::{Store, StoreError};

use super::installs::InstallRows;
use crate::events::adapters::from_alert_input;
use crate::events::{EventDraft, EventsHub};

/// Settings name of the done marker (`installs.repair.pairing`).
pub const PAIRING_MARKER: &str = "repair.pairing";
/// Settings name of the marker asking the next start to delete the copy
/// (`installs.repair.backup_cleanup`).
pub const BACKUP_CLEANUP_MARKER: &str = "repair.backup_cleanup";
/// Appended to the database file name for the pre-repair copy.
pub const BACKUP_SUFFIX: &str = ".pre-install-repair";
/// Largest database that is copied; a larger one is not repaired.
pub const BACKUP_LIMIT_BYTES: u64 = 512 * 1024 * 1024;
/// Free space kept beyond the copy's size, so the copy cannot starve the
/// store itself.
const FREE_SPACE_HEADROOM_BYTES: u64 = 64 * 1024 * 1024;

const MARKER_SET: u8 = 1;
const MARKER_CLEAR: u8 = 0;

/// What one [`InstallsRepair::try_run`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepairOutcome {
    /// An earlier start repaired (or checked) this database.
    AlreadyDone,
    /// No pairs to merge; only the done marker was written.
    NothingToRepair,
    /// Pairs were merged after the database was copied.
    Repaired(InstallRepairStats),
    /// No copy could be taken, so nothing changed.
    BackupUnavailable(String),
}

#[derive(Debug, thiserror::Error)]
pub enum RepairError {
    #[error("store: {0}")]
    Store(#[from] StoreError),
    #[error("settings: {0}")]
    Settings(#[from] PersistError),
    #[error("encoding marker: {0}")]
    Marker(String),
}

pub struct InstallsRepair {
    store: Arc<Store>,
    settings: Arc<dyn SettingsStore>,
    planner: RepairPlanner,
    backup_path: PathBuf,
    backup_limit_bytes: u64,
}

impl InstallsRepair {
    pub fn new(store: Arc<Store>, settings: Arc<dyn SettingsStore>) -> Self {
        let backup_path = Self::backup_path_for(&store.config().db_path);
        Self {
            store,
            settings,
            planner: RepairPlanner::default(),
            backup_path,
            backup_limit_bytes: BACKUP_LIMIT_BYTES,
        }
    }

    /// `<db_path>.pre-install-repair`.
    pub fn backup_path_for(db_path: &Path) -> PathBuf {
        let mut name = OsString::from(db_path.as_os_str());
        name.push(BACKUP_SUFFIX);
        PathBuf::from(name)
    }

    pub fn with_backup_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.backup_path = path.into();
        self
    }

    pub fn with_backup_limit(mut self, bytes: u64) -> Self {
        self.backup_limit_bytes = bytes;
        self
    }

    pub fn backup_path(&self) -> &Path {
        &self.backup_path
    }

    /// [`Self::try_run`], logging the outcome instead of failing startup.
    pub async fn run(&self, events: &EventSettings) -> Option<RepairOutcome> {
        match self.try_run(events).await {
            Ok(outcome) => {
                match &outcome {
                    RepairOutcome::Repaired(stats) => tracing::info!(
                        pairs_merged = stats.pairs_merged,
                        events_rewritten = stats.events.rewritten,
                        events_deleted = stats.events.deleted,
                        backup = %self.backup_path.display(),
                        "merged earlier install removal and install pairs into updates"
                    ),
                    RepairOutcome::BackupUnavailable(reason) => tracing::warn!(
                        %reason,
                        "install history repair postponed: no database copy could be taken"
                    ),
                    RepairOutcome::NothingToRepair => {
                        tracing::debug!("install history needs no repair")
                    }
                    RepairOutcome::AlreadyDone => {}
                }
                Some(outcome)
            }
            Err(err) => {
                tracing::error!(
                    %err,
                    "install history repair failed; nothing was changed, retrying on next start"
                );
                None
            }
        }
    }

    /// Repairs the database unless an earlier start did; see the module
    /// docs. `events` decides how rewritten event log rows are stored.
    pub async fn try_run(&self, events: &EventSettings) -> Result<RepairOutcome, RepairError> {
        if self.marker(PAIRING_MARKER).await? == Some(MARKER_SET) {
            self.clean_up_backup().await;
            return Ok(RepairOutcome::AlreadyDone);
        }
        let pairings = self.planner.plan(&self.stored_events()?);
        if pairings.is_empty() {
            self.settings
                .save_typed(&settings_key(PILLAR, PAIRING_MARKER), &MARKER_SET)
                .await?;
            return Ok(RepairOutcome::NothingToRepair);
        }
        if let Err(reason) = self.back_up().await {
            return Ok(RepairOutcome::BackupUnavailable(reason));
        }
        let marker = Self::encode(MARKER_SET)?;
        let exclusions = EventsHub::compile_exclusions(events);
        let repair = InstallRepair {
            events: pairings
                .iter()
                .map(|pairing| Self::event_rewrite(pairing, events, &exclusions))
                .collect(),
            pairings: pairings
                .iter()
                .map(|pairing| InstallPairing {
                    remove_id: pairing.remove_id,
                    install_id: pairing.install_id,
                    from_version: pairing.removed.package.version.clone(),
                })
                .collect(),
            settings: vec![
                (settings_key(PILLAR, PAIRING_MARKER), marker.clone()),
                (settings_key(PILLAR, BACKUP_CLEANUP_MARKER), marker),
            ],
            now_unix_ms: uplink_core::time::now_unix_ms(),
        };
        let stats = self.store.installs().apply_pairings(repair).await?;
        Ok(RepairOutcome::Repaired(stats))
    }

    /// Stored events with their ids. Rows the agent cannot read back (an
    /// unknown source label) are left out and so are never changed.
    fn stored_events(&self) -> Result<Vec<(i64, InstallEvent)>, RepairError> {
        let stored = self.store.installs().load_events_for_repair(i64::MIN)?;
        let total = stored.len();
        let events: Vec<_> = stored
            .into_iter()
            .filter_map(|stored| {
                InstallRows::from_event(stored.event)
                    .ok()
                    .map(|event| (stored.id, event))
            })
            .collect();
        if events.len() < total {
            tracing::debug!(
                skipped = total - events.len(),
                "install events with unreadable fields left out of the repair"
            );
        }
        Ok(events)
    }

    /// The event log rows of `pairing`, located by the dedup keys the
    /// adapter gave them, become the row the adapter and `settings` would
    /// record for the merged update.
    fn event_rewrite(
        pairing: &RepairPairing,
        settings: &EventSettings,
        exclusions: &ExclusionMatcher,
    ) -> EventPairRewrite {
        EventPairRewrite {
            kept: Self::draft(&pairing.installed).and_then(Self::locator),
            dropped: Self::draft(&pairing.removed).and_then(Self::locator),
            replacement: Self::draft(&pairing.merged())
                .and_then(|draft| EventsHub::stored_row(settings, exclusions, &draft)),
        }
    }

    fn draft(event: &InstallEvent) -> Option<EventDraft> {
        from_alert_input(&AlertInput::Install(Box::new(event.clone())))
    }

    fn locator(draft: EventDraft) -> Option<EventLocator> {
        Some(EventLocator {
            kind: draft.kind.id().into_owned(),
            ts_unix_ms: draft.ts_unix_ms,
            dedup_key: draft.dedup_key?,
        })
    }

    /// Copies the database to [`Self::backup_path`] when it is within the
    /// size limit and the volume has room; the reason otherwise.
    async fn back_up(&self) -> Result<(), String> {
        let db_path = &self.store.config().db_path;
        let mut wal = OsString::from(db_path.as_os_str());
        wal.push("-wal");
        let size = [db_path.as_path(), Path::new(&wal)]
            .iter()
            .filter_map(|path| std::fs::metadata(path).ok())
            .map(|meta| meta.len())
            .sum::<u64>();
        if size > self.backup_limit_bytes {
            return Err(format!(
                "the database is {size} bytes, over the {} byte copy limit",
                self.backup_limit_bytes
            ));
        }
        let folder = self
            .backup_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        if let Some(free) = VolumeSpace::available(folder) {
            let needed = size.saturating_add(FREE_SPACE_HEADROOM_BYTES);
            if free < needed {
                return Err(format!(
                    "{free} bytes free on the database volume, {needed} needed"
                ));
            }
        }
        let path = self.backup_path.clone();
        Self::remove(&path).map_err(|err| format!("removing an old copy: {err}"))?;
        let store = Arc::clone(&self.store);
        let target = path.clone();
        let copied = tokio::task::spawn_blocking(move || store.snapshot_to(&target))
            .await
            .map_err(|err| err.to_string())
            .and_then(|copied| copied.map_err(|err| err.to_string()));
        if let Err(err) = copied {
            let _ = Self::remove(&path);
            return Err(format!("copying to {}: {err}", path.display()));
        }
        Ok(())
    }

    /// Deletes the copy left by the previous start's repair. A failure is
    /// logged and retried on the next start.
    async fn clean_up_backup(&self) {
        match self.marker(BACKUP_CLEANUP_MARKER).await {
            Ok(Some(MARKER_SET)) => {}
            Ok(_) => return,
            Err(err) => {
                tracing::warn!(%err, "install repair copy cleanup marker unreadable");
                return;
            }
        }
        if let Err(err) = Self::remove(&self.backup_path) {
            tracing::warn!(
                %err,
                path = %self.backup_path.display(),
                "could not delete the pre-repair database copy"
            );
            return;
        }
        if let Err(err) = self
            .settings
            .save_typed(&settings_key(PILLAR, BACKUP_CLEANUP_MARKER), &MARKER_CLEAR)
            .await
        {
            tracing::warn!(%err, "install repair copy cleanup marker not cleared");
        }
    }

    async fn marker(&self, name: &str) -> Result<Option<u8>, RepairError> {
        let value: Option<u8> = self
            .settings
            .load_or_default(&settings_key(PILLAR, name))
            .await?;
        Ok(value)
    }

    fn encode(value: u8) -> Result<Vec<u8>, RepairError> {
        FrameCodec::encode(&value).map_err(|err| RepairError::Marker(err.to_string()))
    }

    /// Removes `path`; a missing file is not an error.
    fn remove(path: &Path) -> std::io::Result<()> {
        match std::fs::remove_file(path) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err),
            _ => Ok(()),
        }
    }
}

/// Free space on the volume holding a folder.
pub(crate) struct VolumeSpace;

impl VolumeSpace {
    /// Bytes available to this process, `None` when the OS does not say.
    #[cfg(windows)]
    pub(crate) fn available(folder: &Path) -> Option<u64> {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

        let wide: Vec<u16> = folder.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut available = 0u64;
        // SAFETY: a NUL-terminated path that outlives the call and one out
        // parameter.
        unsafe { GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut available), None, None) }
            .ok()?;
        Some(available)
    }

    #[cfg(target_os = "linux")]
    #[allow(clippy::unnecessary_cast)]
    pub(crate) fn available(folder: &Path) -> Option<u64> {
        let stat = nix::sys::statvfs::statvfs(folder).ok()?;
        Some((stat.blocks_available() as u64).saturating_mul(stat.fragment_size() as u64))
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    pub(crate) fn available(_folder: &Path) -> Option<u64> {
        None
    }
}

#[cfg(test)]
mod tests {
    use uplink_collectors::installs::common::InstallsPersistence;
    use uplink_proto::events::{field, Criticality, EventKind, KindSetting};
    use uplink_proto::installs::{
        InstallEventKind, PackageKey, PackageRecord, PackageSourceKind, TimestampPrecision,
    };
    use uplink_store::repos::events::{EventFilter, EventRow};
    use uplink_store::repos::installs::{InstallChange, StoredInstallEvent};
    use uplink_store::TimeRange;

    use super::*;
    use crate::runtime::persistence::StoreInstallsPersistence;
    use crate::runtime::settings::StoreSettingsStore;
    use crate::runtime::test_support::TempStore;

    const USER: &str = "win:S-1-5-21-1-1001";
    const T0: i64 = 1_700_000_000_000;
    const MINUTE: i64 = 60_000;
    const DAY: i64 = 24 * 60 * MINUTE;

    /// Builds stored install history the way the agent records it: each
    /// event goes to `installs_events` and, when the event settings admit
    /// it, to the unified event log through the same adapter.
    struct HistoryFixture {
        temp: TempStore,
        settings: Arc<dyn SettingsStore>,
        events: Vec<InstallEvent>,
    }

    impl HistoryFixture {
        async fn new() -> Self {
            let temp = TempStore::open().await;
            let settings: Arc<dyn SettingsStore> =
                Arc::new(StoreSettingsStore::new(temp.store.settings()));
            temp.store
                .events()
                .ensure_user(USER, 0)
                .await
                .expect("user");
            Self {
                temp,
                settings,
                events: Vec::new(),
            }
        }

        fn with(mut self, package: PackageRecord, kind: InstallEventKind, ts: i64) -> Self {
            self.events.push(InstallEvent {
                detected_by: package.source.clone(),
                package,
                kind,
                ts_unix_ms: ts,
                precision: TimestampPrecision::Detected,
            });
            self
        }

        fn removed(self, package: PackageRecord, ts: i64) -> Self {
            self.with(package, InstallEventKind::Uninstalled, ts)
        }

        fn installed(self, package: PackageRecord, ts: i64) -> Self {
            self.with(package, InstallEventKind::Installed, ts)
        }

        /// Every pattern the repair must handle, oldest first.
        fn observed_patterns(self) -> Self {
            self
                // Versioned DisplayName under a stable uninstall key: merges.
                .removed(keyed("7-Zip 23.01 (x64)", "23.01", "7-Zip"), T0)
                .installed(keyed("7-Zip 24.08 (x64)", "24.08", "7-Zip"), T0)
                // New MSI ProductCode for the same product: merges.
                .removed(
                    msi("11111111-1111-1111-1111-111111111111", "3.12.4"),
                    T0 + MINUTE,
                )
                .installed(
                    msi("22222222-2222-2222-2222-222222222222", "3.12.5"),
                    T0 + 3 * MINUTE,
                )
                // MSIX folder change: merges.
                .removed(msix("1.2.3.0"), T0 + 10 * MINUTE)
                .installed(msix("1.3.0.0"), T0 + 10 * MINUTE)
                // Multi-root version flip: already updates, untouched.
                .with(
                    keyed("Tool", "1.1", "Tool"),
                    InstallEventKind::Updated {
                        from_version: Some("1.0".into()),
                    },
                    T0 + DAY,
                )
                .with(
                    keyed("Tool", "1.0", "Tool"),
                    InstallEventKind::Updated {
                        from_version: Some("1.1".into()),
                    },
                    T0 + DAY + MINUTE,
                )
                // Genuine uninstall then an unrelated install: untouched.
                .removed(keyed("Paint 1.0", "1.0", "Paint"), T0 + 2 * DAY)
                .installed(keyed("Notepad 2.0", "2.0", "Notepad"), T0 + 2 * DAY)
                // Install then uninstall days apart: untouched.
                .installed(keyed("Game 1.0", "1.0", "Game"), T0 + 3 * DAY)
                .removed(keyed("Game 1.0", "1.0", "Game"), T0 + 6 * DAY)
                // Debian kernel ABI bump: merges.
                .removed(
                    dpkg("linux-image-6.8.0-45-generic", "6.8.0-45.45"),
                    T0 + 7 * DAY,
                )
                .installed(
                    dpkg("linux-image-6.8.0-50-generic", "6.8.0-50.51"),
                    T0 + 7 * DAY,
                )
        }

        async fn record(self) -> Self {
            StoreInstallsPersistence::new(self.temp.store.installs())
                .record_events(self.events.clone())
                .await
                .expect("record install events");
            let settings = EventSettings::default();
            let exclusions = ExclusionMatcher::default();
            for event in &self.events {
                let row = from_alert_input(&AlertInput::Install(Box::new(event.clone())))
                    .and_then(|draft| EventsHub::stored_row(&settings, &exclusions, &draft));
                if let Some(row) = row {
                    self.temp
                        .store
                        .events()
                        .insert(row)
                        .await
                        .expect("event row");
                }
            }
            self
        }

        fn repair(&self) -> InstallsRepair {
            InstallsRepair::new(self.temp.store.clone(), self.settings.clone())
        }

        fn installs(&self) -> Vec<StoredInstallEvent> {
            self.temp
                .store
                .installs()
                .load_events_for_repair(i64::MIN)
                .expect("installs")
        }

        fn rows(&self) -> Vec<EventRow> {
            let mut rows = self
                .temp
                .store
                .events()
                .list(
                    USER,
                    &EventFilter::new(TimeRange::from_unix_ms(i64::MIN, i64::MAX), 500),
                )
                .expect("rows");
            rows.reverse();
            rows
        }

        fn unread(&self) -> u32 {
            self.temp.store.events().unread_count(USER).expect("unread")
        }

        async fn marker(&self, name: &str) -> Option<u8> {
            self.settings
                .load_or_default(&settings_key(PILLAR, name))
                .await
                .expect("marker")
        }
    }

    fn registry(key: &str, name: &str, version: &str, publisher: &str) -> PackageRecord {
        let mut record = PackageRecord::new(
            PackageKey(key.into()),
            name,
            PackageSourceKind::WindowsRegistry,
        );
        record.version = Some(version.into());
        record.publisher = Some(publisher.into());
        record.extra.insert("registry_root".into(), "hklm".into());
        record
    }

    fn keyed(name: &str, version: &str, key_name: &str) -> PackageRecord {
        let key = PackageKey::name_publisher(name, Some("Contoso"));
        let mut record = registry(&key.0, name, version, "Contoso");
        record.extra.insert("registry_key".into(), key_name.into());
        record
    }

    fn msi(product_code: &str, version: &str) -> PackageRecord {
        let key = PackageKey::product_code(product_code);
        let name = format!("Python {version} (64-bit)");
        let mut record = registry(&key.0, &name, version, "Python Software Foundation");
        record.extra.insert("windows_installer".into(), "1".into());
        record
            .extra
            .insert("registry_key".into(), format!("{{{product_code}}}"));
        record
    }

    fn msix(version: &str) -> PackageRecord {
        let mut record = PackageRecord::new(
            PackageKey("msix:Contoso.App_8wekyb3d8bbwe".into()),
            "Contoso App",
            PackageSourceKind::Msix,
        );
        record.version = Some(version.into());
        record.install_location = Some(format!(
            r"C:\Program Files\WindowsApps\Contoso.App_{version}_x64__8wekyb3d8bbwe"
        ));
        record.extra.insert(
            "msix_family_name".into(),
            "Contoso.App_8wekyb3d8bbwe".into(),
        );
        record
    }

    fn dpkg(name: &str, version: &str) -> PackageRecord {
        let source = PackageSourceKind::Dpkg;
        let mut record = PackageRecord::new(PackageKey::source_name(&source, name), name, source);
        record.version = Some(version.into());
        record.extra.insert("arch".into(), "amd64".into());
        record
    }

    fn changes(installs: &[StoredInstallEvent]) -> Vec<(String, InstallChange)> {
        installs
            .iter()
            .map(|stored| {
                (
                    stored.event.package.name.clone(),
                    stored.event.change.clone(),
                )
            })
            .collect()
    }

    fn updated(from: &str) -> InstallChange {
        InstallChange::Updated {
            from_version: Some(from.into()),
        }
    }

    fn field_value<'a>(row: &'a EventRow, key: &str) -> Option<&'a str> {
        row.fields
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    #[tokio::test]
    async fn observed_patterns_merge_once_and_keep_genuine_history() {
        let fixture = HistoryFixture::new()
            .await
            .observed_patterns()
            .record()
            .await;
        let before = fixture.installs();
        let rows_before = fixture.rows();
        assert_eq!(fixture.unread(), 14);

        let outcome = fixture
            .repair()
            .try_run(&EventSettings::default())
            .await
            .expect("repair");
        let RepairOutcome::Repaired(stats) = outcome else {
            panic!("expected a repair, got {outcome:?}");
        };
        assert_eq!(stats.pairs_merged, 4);
        assert_eq!((stats.events.rewritten, stats.events.deleted), (4, 4));

        let after = fixture.installs();
        assert_eq!(
            changes(&after),
            vec![
                ("7-Zip 24.08 (x64)".into(), updated("23.01")),
                ("Python 3.12.5 (64-bit)".into(), updated("3.12.4")),
                ("Contoso App".into(), updated("1.2.3.0")),
                ("Tool".into(), updated("1.0")),
                ("Tool".into(), updated("1.1")),
                ("Paint 1.0".into(), InstallChange::Uninstalled),
                ("Notepad 2.0".into(), InstallChange::Installed),
                ("Game 1.0".into(), InstallChange::Installed),
                ("Game 1.0".into(), InstallChange::Uninstalled),
                (
                    "linux-image-6.8.0-50-generic".into(),
                    updated("6.8.0-45.45")
                ),
            ]
        );
        let kept: Vec<i64> = after.iter().map(|stored| stored.id).collect();
        let installs_kept: Vec<i64> = [1, 3, 5, 6, 7, 8, 9, 10, 11, 13]
            .iter()
            .map(|index| before[*index].id)
            .collect();
        assert_eq!(
            kept, installs_kept,
            "merged updates keep the install row id"
        );
        assert_eq!(
            after[1].event.ts_unix_ms,
            T0 + 3 * MINUTE,
            "the install's time"
        );

        let rows = fixture.rows();
        assert_eq!(rows.len(), rows_before.len() - 4);
        assert_eq!(fixture.unread(), 10);
        let zip = rows
            .iter()
            .find(|row| row.title == "Updated: 7-Zip 24.08 (x64)")
            .expect("merged row");
        assert_eq!(zip.kind, "install_updated");
        assert_eq!(zip.summary, "7-Zip 24.08 (x64) updated from 23.01 to 24.08");
        assert_eq!(field_value(zip, field::FROM_VERSION), Some("23.01"));
        assert!(
            zip.dedup_key.as_deref().is_some_and(
                |key| key == "install:install_updated:np:7-zip 24.08 (x64)|contoso:24.08"
            )
        );
        let added_zip = rows_before
            .iter()
            .find(|row| row.title == "Installed: 7-Zip 24.08 (x64)")
            .expect("original row");
        assert_eq!(zip.id, added_zip.id, "the added row keeps its id");
        assert!(rows.iter().all(|row| row.kind != "install_removed"
            || row.title == "Removed: Paint 1.0"
            || row.title == "Removed: Game 1.0"));

        assert_eq!(fixture.marker(PAIRING_MARKER).await, Some(MARKER_SET));
        assert_eq!(
            fixture.marker(BACKUP_CLEANUP_MARKER).await,
            Some(MARKER_SET)
        );
        let repair = fixture.repair();
        assert!(
            repair.backup_path().exists(),
            "copy taken before the change"
        );

        let copy = rusqlite::Connection::open(repair.backup_path()).expect("open copy");
        let copied: i64 = copy
            .query_row("SELECT COUNT(*) FROM installs_events", [], |row| row.get(0))
            .expect("count");
        assert_eq!(
            copied,
            before.len() as i64,
            "the copy holds the history before the repair"
        );
        drop(copy);

        let again = repair
            .try_run(&EventSettings::default())
            .await
            .expect("again");
        assert_eq!(again, RepairOutcome::AlreadyDone);
        assert!(
            !repair.backup_path().exists(),
            "the next start deletes the copy"
        );
        assert_eq!(
            fixture.marker(BACKUP_CLEANUP_MARKER).await,
            Some(MARKER_CLEAR)
        );
        assert_eq!(changes(&fixture.installs()), changes(&after));
    }

    #[tokio::test]
    async fn planning_repaired_history_again_finds_nothing() {
        let fixture = HistoryFixture::new()
            .await
            .observed_patterns()
            .record()
            .await;
        fixture
            .repair()
            .try_run(&EventSettings::default())
            .await
            .expect("repair");
        fixture
            .settings
            .save_typed(&settings_key(PILLAR, PAIRING_MARKER), &MARKER_CLEAR)
            .await
            .expect("clear marker");
        let rerun = fixture
            .repair()
            .try_run(&EventSettings::default())
            .await
            .expect("rerun");
        assert_eq!(rerun, RepairOutcome::NothingToRepair);
    }

    #[tokio::test]
    async fn a_clean_history_is_marked_without_a_copy() {
        let fixture = HistoryFixture::new()
            .await
            .installed(keyed("Tool", "1.0", "Tool"), T0)
            .record()
            .await;
        let repair = fixture.repair();
        let outcome = repair
            .try_run(&EventSettings::default())
            .await
            .expect("run");
        assert_eq!(outcome, RepairOutcome::NothingToRepair);
        assert!(!repair.backup_path().exists());
        assert_eq!(fixture.marker(PAIRING_MARKER).await, Some(MARKER_SET));
        assert_eq!(
            repair
                .try_run(&EventSettings::default())
                .await
                .expect("again"),
            RepairOutcome::AlreadyDone
        );
    }

    async fn assert_untouched(fixture: &HistoryFixture, outcome: RepairOutcome) {
        assert!(
            matches!(outcome, RepairOutcome::BackupUnavailable(_)),
            "{outcome:?}"
        );
        assert_eq!(fixture.installs().len(), 4);
        assert_eq!(fixture.rows().len(), 4);
        assert_eq!(fixture.marker(PAIRING_MARKER).await, None);
    }

    /// A Windows and a Linux pair, both merged by a repair.
    async fn two_pairs() -> HistoryFixture {
        HistoryFixture::new()
            .await
            .removed(keyed("7-Zip 23.01 (x64)", "23.01", "7-Zip"), T0)
            .installed(keyed("7-Zip 24.08 (x64)", "24.08", "7-Zip"), T0)
            .removed(
                dpkg("linux-image-6.8.0-45-generic", "6.8.0-45.45"),
                T0 + DAY,
            )
            .installed(
                dpkg("linux-image-6.8.0-50-generic", "6.8.0-50.51"),
                T0 + DAY,
            )
            .record()
            .await
    }

    #[tokio::test]
    async fn a_failed_copy_aborts_without_changes() {
        let fixture = two_pairs().await;
        let unreachable = fixture.temp.path("missing").join("folder").join("copy.db");
        let outcome = fixture
            .repair()
            .with_backup_path(&unreachable)
            .try_run(&EventSettings::default())
            .await
            .expect("run");
        assert_untouched(&fixture, outcome).await;
        assert!(!unreachable.exists());
    }

    #[tokio::test]
    async fn a_database_over_the_copy_limit_is_not_repaired() {
        let fixture = two_pairs().await;
        let repair = fixture.repair().with_backup_limit(1);
        let outcome = repair
            .try_run(&EventSettings::default())
            .await
            .expect("run");
        assert_untouched(&fixture, outcome).await;
        assert!(!repair.backup_path().exists());
    }

    #[tokio::test]
    async fn a_store_failure_leaves_data_and_marker_untouched() {
        let fixture = two_pairs().await;
        // A trigger makes the install row rewrite fail inside the repair's
        // write, after the copy was taken.
        let conn = rusqlite::Connection::open(&fixture.temp.store.config().db_path).expect("open");
        conn.execute_batch(
            "CREATE TRIGGER refuse_updates BEFORE UPDATE ON installs_events
             BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
        )
        .expect("trigger");
        drop(conn);

        let repair = fixture.repair();
        let err = repair
            .try_run(&EventSettings::default())
            .await
            .expect_err("injected failure");
        assert!(err.to_string().contains("injected failure"), "{err}");
        assert_eq!(fixture.installs().len(), 4);
        assert_eq!(fixture.rows().len(), 4);
        assert_eq!(fixture.marker(PAIRING_MARKER).await, None);
        assert_eq!(fixture.marker(BACKUP_CLEANUP_MARKER).await, None);
        assert!(
            repair.run(&EventSettings::default()).await.is_none(),
            "logged, not raised"
        );
    }

    #[tokio::test]
    async fn rewritten_rows_follow_the_event_settings() {
        let fixture = two_pairs().await;
        let mut settings = EventSettings::default();
        settings.kinds.insert(
            EventKind::InstallUpdated,
            KindSetting::new(true, Criticality::Log),
        );
        fixture.repair().try_run(&settings).await.expect("repair");
        let rows = fixture.rows();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row.kind == "install_updated"
            && row.criticality == uplink_store::repos::events::EventCriticality::Log));
        assert_eq!(fixture.unread(), 0);

        let fixture = two_pairs().await;
        let mut settings = EventSettings::default();
        settings.kinds.insert(
            EventKind::InstallUpdated,
            KindSetting::new(false, Criticality::Notify),
        );
        fixture.repair().try_run(&settings).await.expect("repair");
        assert!(fixture.rows().is_empty(), "a disabled kind is never stored");
        assert_eq!(fixture.installs().len(), 2, "install history still merges");
    }
}
