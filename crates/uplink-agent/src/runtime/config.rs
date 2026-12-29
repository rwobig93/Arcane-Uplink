//! [`RuntimeConfig`] (resolved before the runtime starts) and
//! [`MaintenanceSettings`] and [`StorageSettingsCell`] (persisted agent
//! settings).

use std::path::Path;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use uplink_collectors::service::{settings_key, SettingsStore};
use uplink_core::collector::PrivilegeMode;
use uplink_proto::agent::{StorageSettings, PILLAR};
use uplink_store::retention::{
    EventsRetention, HistoryRetention, NetworkHistoryRetention, PathHistoryRetention,
    ReachabilityRetention, RetentionJob,
};
use uplink_store::{StoreConfig, StoreError, StoreMode};

use crate::agent_pillar::StorageControl;

/// `--data-dir` env var fallback, checked when no CLI value is given.
pub const DATA_DIR_ENV: &str = "ARCANE_UPLINK_DATA_DIR";

#[derive(Debug, thiserror::Error)]
pub enum RuntimeConfigError {
    #[error(transparent)]
    Store(#[from] StoreError),
    /// A custom data directory was requested for the systemd host
    /// (privileged mode). The packaged default (`/var/lib/arcane-uplink`)
    /// gets its ownership and mode from `sysusers.d`/`tmpfiles.d` at package
    /// install time; the agent has no runtime equivalent for an arbitrary
    /// path on Linux, so - per the same rule `secure_dir.rs` enforces on
    /// Windows - it refuses rather than silently running unsecured.
    #[error(
        "--data-dir/{DATA_DIR_ENV} is not supported for the systemd service (privileged mode): \
         no runtime directory-securing equivalent to secure_dir.rs exists on Linux, and the \
         packaged /var/lib/arcane-uplink permissions come from sysusers.d/tmpfiles.d at install \
         time, not from the agent; use `console` mode against a temp directory instead"
    )]
    UnsecurableOnLinux,
    #[error("securing custom data directory '{path}': {source}")]
    Securing {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    pub privilege_mode: PrivilegeMode,
    pub store: StoreConfig,
    /// How long to wait for another agent to let go of the data folder.
    pub data_lock_wait: Duration,
    /// Legacy `<key>.msgpack` settings files, imported into the store once
    /// and left in place.
    pub settings_dir: PathBuf,
    /// `dbip-city-lite.mmdb` / `dbip-asn-lite.mmdb`.
    pub geoip_dir: PathBuf,
    pub alert_queue_capacity: usize,
    pub clock_refresh_interval: Duration,
    /// Runs the scheduled release checks (startup + every configured check interval while the
    /// `check_enabled` setting is on). The `updates` pillar is registered
    /// either way; tests turn this off so they never reach the network.
    pub update_checks: bool,
    /// Downloads missing or stale GeoIP databases at startup and on a
    /// schedule. Off, the databases are still downloaded on request.
    pub geoip_download: bool,
    /// Serves the fictional demo data set instead of collecting from the
    /// host; see [`super::demo`].
    #[cfg(feature = "demo-data")]
    pub demo: bool,
}

impl RuntimeConfig {
    /// Covers an agent that is just ending: Windows may release the locks of
    /// an ended process with a delay. Short enough for a start under the
    /// service manager to report a folder that stays in use.
    const DATA_LOCK_WAIT: Duration = Duration::from_secs(5);

    /// Privileged agents use the machine-wide data root; degraded (console)
    /// agents use the per-user one. No `--data-dir`/env override.
    pub fn resolve(privilege_mode: PrivilegeMode) -> Result<Self, RuntimeConfigError> {
        Self::resolve_with_override(privilege_mode, None)
    }

    /// Same as [`Self::resolve`], but `cli_data_dir` (if any) or, for degraded
    /// agents only, the `ARCANE_UPLINK_DATA_DIR` env var - CLI wins - overrides
    /// the data directory. A privileged agent ignores the env var so a
    /// tampered service environment cannot redirect its store. This is the one
    /// place the precedence is resolved; callers (console, Windows service,
    /// systemd) pass their parsed `--data-dir` straight through.
    ///
    /// In privileged mode, a custom directory is secured the same way the
    /// packaged default is (see [`RuntimeConfigError::UnsecurableOnLinux`]
    /// for the Linux exception).
    pub fn resolve_with_override(
        privilege_mode: PrivilegeMode,
        cli_data_dir: Option<PathBuf>,
    ) -> Result<Self, RuntimeConfigError> {
        let env_dir = (privilege_mode == PrivilegeMode::Degraded)
            .then(|| std::env::var_os(DATA_DIR_ENV).map(PathBuf::from))
            .flatten();
        let override_dir = cli_data_dir.or(env_dir);
        let store = match override_dir {
            Some(dir) => {
                if privilege_mode == PrivilegeMode::Privileged {
                    secure_custom_data_dir(&dir)?;
                }
                StoreConfig::at_path(dir.join("store.db"))
            }
            None => {
                let mode = match privilege_mode {
                    PrivilegeMode::Privileged => StoreMode::Agent,
                    PrivilegeMode::Degraded => StoreMode::Degraded,
                };
                StoreConfig::resolve(mode)?
            }
        };
        Ok(Self::at_store(privilege_mode, store))
    }

    /// Settings and GeoIP directories live beside the database.
    pub fn at_store(privilege_mode: PrivilegeMode, store: StoreConfig) -> Self {
        let root = store
            .db_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        Self {
            privilege_mode,
            settings_dir: root.join("settings"),
            geoip_dir: root.join("geoip"),
            store,
            data_lock_wait: Self::DATA_LOCK_WAIT,
            alert_queue_capacity: 4096,
            clock_refresh_interval: Duration::from_secs(300),
            update_checks: true,
            geoip_download: true,
            #[cfg(feature = "demo-data")]
            demo: false,
        }
    }

    /// Same config without unattended network requests: no scheduled
    /// release checks and no unattended GeoIP downloads.
    pub fn without_update_checks(mut self) -> Self {
        self.update_checks = false;
        self.geoip_download = false;
        self
    }

    /// Demo data set, which never makes unattended network requests.
    #[cfg(feature = "demo-data")]
    pub fn with_demo(mut self) -> Self {
        self.demo = true;
        self.without_update_checks()
    }
}

/// Windows: secures a custom `--data-dir`/env-supplied directory exactly as
/// `service_windows::secure_log_dir` secures a custom `--log-dir` - via
/// `secure_dir::ensure_secure_directory` (SYSTEM/Administrators only),
/// refusing to start rather than opening the store in an unsecured location.
#[cfg(windows)]
fn secure_custom_data_dir(dir: &Path) -> Result<(), RuntimeConfigError> {
    crate::secure_dir::ensure_secure_directory(dir).map_err(|source| RuntimeConfigError::Securing {
        path: dir.to_path_buf(),
        source,
    })
}

/// Non-Windows (systemd/Linux is the only other privileged host): no runtime
/// directory-securing equivalent exists (see
/// [`RuntimeConfigError::UnsecurableOnLinux`]), so a custom directory for a
/// privileged host is refused rather than opened unsecured.
#[cfg(not(windows))]
fn secure_custom_data_dir(_dir: &Path) -> Result<(), RuntimeConfigError> {
    Err(RuntimeConfigError::UnsecurableOnLinux)
}

/// Store job cadence, persisted under `settings_key("agent", "maintenance")`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MaintenanceSettings {
    pub rollup_interval_secs: u64,
    pub retention_interval_secs: u64,
}

impl Default for MaintenanceSettings {
    fn default() -> Self {
        Self {
            rollup_interval_secs: 60,
            retention_interval_secs: 3_600,
        }
    }
}

impl MaintenanceSettings {
    pub const PILLAR: &'static str = "agent";
    pub const NAME: &'static str = "maintenance";

    /// At most one minute so no minute bucket is skipped.
    pub fn rollup_interval(&self) -> Duration {
        Duration::from_secs(self.rollup_interval_secs.clamp(1, 60))
    }

    pub fn retention_interval(&self) -> Duration {
        Duration::from_secs(self.retention_interval_secs.max(60))
    }
}

/// The live history retention settings, persisted under
/// `settings_key("agent", "storage")`. Shared between the `agent` pillar
/// (writer) and [`super::maintenance::StoreMaintenance`] (reader), which is
/// woken by [`Self::changed`] so a shrink applies without waiting for the
/// next scheduled pass.
pub struct StorageSettingsCell {
    store: Arc<dyn SettingsStore>,
    current: Mutex<StorageSettings>,
    changed: Notify,
}

impl StorageSettingsCell {
    pub const NAME: &'static str = "storage";

    fn key() -> String {
        settings_key(PILLAR, Self::NAME)
    }

    /// Loads the persisted settings. Unreadable or invalid stored values fall
    /// back to the defaults rather than blocking startup.
    pub async fn load(store: Arc<dyn SettingsStore>) -> Arc<Self> {
        let stored: StorageSettings =
            store
                .load_or_default(&Self::key())
                .await
                .unwrap_or_else(|err| {
                    tracing::warn!(%err, "storage settings unreadable; using defaults");
                    StorageSettings::default()
                });
        let current = match stored.validate() {
            Ok(()) => stored,
            Err(err) => {
                tracing::warn!(%err, "stored storage settings invalid; using defaults");
                StorageSettings::default()
            }
        };
        Arc::new(Self {
            store,
            current: Mutex::new(current),
            changed: Notify::new(),
        })
    }

    pub fn get(&self) -> StorageSettings {
        *self.current.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Resolves once settings were changed since the last wake (a change made
    /// while nobody waits is remembered).
    pub async fn changed(&self) {
        self.changed.notified().await;
    }

    /// Validates, persists and publishes `settings`, then wakes the waiting
    /// maintenance job.
    pub async fn set(&self, settings: StorageSettings) -> Result<StorageSettings, String> {
        settings.validate().map_err(|err| err.message)?;
        self.store
            .save_typed(&Self::key(), &settings)
            .await
            .map_err(|err| err.to_string())?;
        *self.current.lock().unwrap_or_else(|e| e.into_inner()) = settings;
        self.changed.notify_one();
        Ok(settings)
    }

    /// `base` with the retention windows and size cap replaced.
    pub fn retention_job(&self, base: &StoreConfig) -> RetentionJob {
        let settings = self.get();
        let mut job = RetentionJob::new(base);
        job.raw_retention = time::Duration::hours(i64::from(settings.detailed_history_hours));
        job.rollup_1m_retention = time::Duration::days(i64::from(settings.minute_history_days));
        job.rollup_1h_retention = time::Duration::days(i64::from(settings.hourly_history_days));
        job.max_db_size_bytes = u64::from(settings.max_database_gb) * GIB;
        job
    }

    pub fn events_retention(&self) -> EventsRetention {
        EventsRetention {
            max_age: time::Duration::days(i64::from(self.get().event_log_days)),
            ..EventsRetention::default()
        }
    }

    /// Alerts, install events and reliability records share the event log's
    /// age limit.
    pub fn history_retention(&self) -> HistoryRetention {
        HistoryRetention::with_max_age(time::Duration::days(i64::from(self.get().event_log_days)))
    }

    pub fn path_history_retention(&self) -> PathHistoryRetention {
        PathHistoryRetention {
            max_age: time::Duration::days(i64::from(self.get().path_history_days)),
        }
    }

    pub fn network_history_retention(&self) -> NetworkHistoryRetention {
        NetworkHistoryRetention {
            max_age: time::Duration::days(i64::from(self.get().network_history_days)),
        }
    }

    pub fn reachability_retention(&self) -> ReachabilityRetention {
        let settings = self.get();
        ReachabilityRetention {
            detail_max_age: time::Duration::days(i64::from(settings.probe_detail_days)),
            events_max_age: time::Duration::days(i64::from(settings.event_log_days)),
        }
    }
}

const GIB: u64 = 1024 * 1024 * 1024;

#[async_trait]
impl StorageControl for StorageSettingsCell {
    async fn view(&self) -> Result<StorageSettings, String> {
        Ok(self.get())
    }

    async fn set(&self, settings: StorageSettings) -> Result<StorageSettings, String> {
        StorageSettingsCell::set(self, settings).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_collectors::service::MemorySettingsStore;

    #[tokio::test]
    async fn storage_settings_persist_and_reload() {
        let backing: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        let cell = StorageSettingsCell::load(backing.clone()).await;
        assert_eq!(cell.get(), StorageSettings::default());

        let wanted = StorageSettings {
            max_database_gb: 8,
            ..StorageSettings::default()
        };
        cell.set(wanted).await.expect("valid settings are stored");
        assert_eq!(cell.get(), wanted);
        assert_eq!(StorageSettingsCell::load(backing).await.get(), wanted);
    }

    #[tokio::test]
    async fn invalid_storage_settings_are_refused_and_not_applied() {
        let backing: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        let cell = StorageSettingsCell::load(backing.clone()).await;
        let bad = StorageSettings {
            max_database_gb: 0,
            ..StorageSettings::default()
        };
        assert!(cell.set(bad).await.is_err());
        assert_eq!(cell.get(), StorageSettings::default());
        assert!(backing
            .load(&StorageSettingsCell::key())
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn stored_values_that_fail_validation_load_as_defaults() {
        let backing: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        let bad = StorageSettings {
            event_log_days: 1,
            ..StorageSettings::default()
        };
        backing
            .save_typed(&StorageSettingsCell::key(), &bad)
            .await
            .unwrap();
        let cell = StorageSettingsCell::load(backing).await;
        assert_eq!(cell.get(), StorageSettings::default());
    }

    #[tokio::test]
    async fn jobs_are_built_from_the_current_settings() {
        let backing: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        let cell = StorageSettingsCell::load(backing).await;
        cell.set(StorageSettings {
            detailed_history_hours: 2,
            minute_history_days: 3,
            hourly_history_days: 40,
            event_log_days: 10,
            path_history_days: 20,
            probe_detail_days: 5,
            max_database_gb: 2,
            network_history_days: 6,
        })
        .await
        .unwrap();
        let job = cell.retention_job(&StoreConfig::at_path(PathBuf::from("x.db")));
        assert_eq!(job.raw_retention, time::Duration::hours(2));
        assert_eq!(job.rollup_1m_retention, time::Duration::days(3));
        assert_eq!(job.rollup_1h_retention, time::Duration::days(40));
        assert_eq!(job.max_db_size_bytes, 2 * 1024 * 1024 * 1024);
        assert_eq!(cell.events_retention().max_age, time::Duration::days(10));
        assert_eq!(cell.history_retention().max_age, time::Duration::days(10));
        assert_eq!(
            cell.path_history_retention().max_age,
            time::Duration::days(20)
        );
        assert_eq!(
            cell.network_history_retention().max_age,
            time::Duration::days(6)
        );
        assert_eq!(
            cell.reachability_retention(),
            ReachabilityRetention {
                detail_max_age: time::Duration::days(5),
                events_max_age: time::Duration::days(10),
            }
        );
    }

    #[test]
    fn directories_sit_beside_the_database() {
        let config = RuntimeConfig::at_store(
            PrivilegeMode::Degraded,
            StoreConfig::at_path(Path::new("root").join("store.db")),
        );
        assert_eq!(config.settings_dir, Path::new("root").join("settings"));
        assert_eq!(config.geoip_dir, Path::new("root").join("geoip"));
    }

    #[test]
    fn defaults_download_geoip_and_tests_opt_out_of_all_unattended_requests() {
        let config = RuntimeConfig::at_store(
            PrivilegeMode::Degraded,
            StoreConfig::at_path(PathBuf::from("store.db")),
        );
        assert!(config.update_checks && config.geoip_download);
        let config = config.without_update_checks();
        assert!(!config.update_checks && !config.geoip_download);
    }

    #[test]
    fn maintenance_intervals_are_clamped() {
        let settings = MaintenanceSettings {
            rollup_interval_secs: 3_600,
            retention_interval_secs: 0,
        };
        assert_eq!(settings.rollup_interval(), Duration::from_secs(60));
        assert_eq!(settings.retention_interval(), Duration::from_secs(60));
    }

    /// Serializes the tests below: `ARCANE_UPLINK_DATA_DIR` is process-global
    /// and cargo runs tests in the same module on separate threads by
    /// default.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Unsets `DATA_DIR_ENV` on drop, even if an assertion inside the guarded
    /// region panics.
    struct ClearDataDirEnvOnDrop;
    impl Drop for ClearDataDirEnvOnDrop {
        fn drop(&mut self) {
            std::env::remove_var(DATA_DIR_ENV);
        }
    }

    #[test]
    fn cli_data_dir_wins_over_env_and_default() {
        let _lock = ENV_LOCK.lock().unwrap();
        let _clear = ClearDataDirEnvOnDrop;
        std::env::set_var(DATA_DIR_ENV, "env-dir");

        let config = RuntimeConfig::resolve_with_override(
            PrivilegeMode::Degraded,
            Some(PathBuf::from("cli-dir")),
        )
        .unwrap();

        assert_eq!(
            config.store.db_path,
            PathBuf::from("cli-dir").join("store.db")
        );
    }

    #[test]
    fn env_var_wins_over_the_default_when_no_cli_value_is_given() {
        let _lock = ENV_LOCK.lock().unwrap();
        let _clear = ClearDataDirEnvOnDrop;
        std::env::set_var(DATA_DIR_ENV, "env-dir");

        let config = RuntimeConfig::resolve_with_override(PrivilegeMode::Degraded, None).unwrap();

        assert_eq!(
            config.store.db_path,
            PathBuf::from("env-dir").join("store.db")
        );
    }

    #[test]
    fn no_override_falls_back_to_the_documented_default() {
        let _lock = ENV_LOCK.lock().unwrap();
        std::env::remove_var(DATA_DIR_ENV);

        let config = RuntimeConfig::resolve_with_override(PrivilegeMode::Degraded, None).unwrap();

        assert_ne!(
            config.store.db_path,
            PathBuf::from("cli-dir").join("store.db")
        );
        assert_ne!(
            config.store.db_path,
            PathBuf::from("env-dir").join("store.db")
        );
    }

    #[test]
    fn privileged_mode_ignores_the_data_dir_env_var() {
        let _lock = ENV_LOCK.lock().unwrap();
        let _clear = ClearDataDirEnvOnDrop;
        std::env::set_var(DATA_DIR_ENV, "env-dir");

        let config = RuntimeConfig::resolve_with_override(PrivilegeMode::Privileged, None).unwrap();

        assert_ne!(
            config.store.db_path,
            PathBuf::from("env-dir").join("store.db")
        );
    }

    #[test]
    fn privileged_mode_on_linux_refuses_a_custom_data_dir() {
        // `secure_custom_data_dir` is the Windows-only branch on Windows
        // hosts (exercised through `secure_dir.rs`'s own tests instead,
        // since it touches the filesystem/ACLs); every other target refuses.
        #[cfg(not(windows))]
        {
            let _lock = ENV_LOCK.lock().unwrap();
            let result = RuntimeConfig::resolve_with_override(
                PrivilegeMode::Privileged,
                Some(PathBuf::from("custom-dir")),
            );
            assert!(matches!(
                result,
                Err(RuntimeConfigError::UnsecurableOnLinux)
            ));
        }
    }
}
