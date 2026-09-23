//! [`AutoUpdateScheduler`]: 12-6's [`UpdateTick`] hook.
//!
//! Attempts at most one install per newer version, and only while
//! `auto_update` is on and the local clock
//! ([`crate::local_clock::LocalClock`]) is inside "Auto Update Allowed
//! Hours" ([`QuietHours::contains`]). A failed attempt is already surfaced
//! through [`UpdatesHub`]'s status ([`InstallState::Failed`]) and is never
//! retried for the same version; the marker is kept in memory and persisted
//! through [`UpdatesHub::settings_store`] (the same store
//! [`super::settings::UpdateSettingsRepo`] uses), so a restart mid-window
//! after a failure does not loop. A successful install restarts the agent at
//! the new version, which is naturally no longer newer, so nothing extra is
//! needed for that case.

use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use uplink_collectors::service::{settings_key, SettingsStore};
use uplink_proto::query::UnixMs;
use uplink_proto::updates::PILLAR;

use super::hub::{UpdateTick, UpdatesHub};

const STATE_NAME: &str = "auto_update_attempt";

/// Persisted marker: the last version an install was attempted for.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct AttemptState {
    /// Empty = none yet.
    version: String,
}

enum Cache {
    Unloaded,
    Loaded(Option<String>),
}

/// Starts at most one install per newer version, inside the allowed hours.
pub struct AutoUpdateScheduler {
    attempted: Mutex<Cache>,
}

impl Default for AutoUpdateScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl AutoUpdateScheduler {
    pub fn new() -> Self {
        Self {
            attempted: Mutex::new(Cache::Unloaded),
        }
    }

    fn key() -> String {
        settings_key(PILLAR, STATE_NAME)
    }

    /// The last attempted version, loading it from `store` once and caching
    /// it in memory for later ticks.
    async fn attempted_version(&self, store: &Arc<dyn SettingsStore>) -> Option<String> {
        let mut cache = self.attempted.lock().await;
        if matches!(*cache, Cache::Unloaded) {
            let state: AttemptState =
                store
                    .load_or_default(&Self::key())
                    .await
                    .unwrap_or_else(|err| {
                        tracing::warn!(
                            %err,
                            "auto-update attempt marker unreadable; treating as none"
                        );
                        AttemptState::default()
                    });
            let version = (!state.version.is_empty()).then_some(state.version);
            *cache = Cache::Loaded(version);
        }
        match &*cache {
            Cache::Loaded(version) => version.clone(),
            Cache::Unloaded => unreachable!("just loaded above"),
        }
    }

    /// Records `version` as attempted, in memory and in `store`, before the
    /// install call so a crash between the two does not loop.
    async fn record_attempt(&self, store: &Arc<dyn SettingsStore>, version: &str) {
        *self.attempted.lock().await = Cache::Loaded(Some(version.to_string()));
        let state = AttemptState {
            version: version.to_string(),
        };
        if let Err(err) = store.save_typed(&Self::key(), &state).await {
            tracing::warn!(%err, "failed to persist the auto-update attempt marker");
        }
    }
}

#[async_trait]
impl UpdateTick for AutoUpdateScheduler {
    async fn tick(&self, hub: &Arc<UpdatesHub>, now: UnixMs) {
        let settings = hub.settings();
        if !settings.auto_update {
            return;
        }
        let Some(release) = hub.latest_release() else {
            // Unknown latest: do nothing.
            return;
        };
        if !release.info.update_available {
            return;
        }
        if hub.status().install.in_progress() {
            return;
        }
        let minute = hub.local_clock().minute_of_day(now);
        if !settings.allowed_hours.contains(minute) {
            return;
        }
        let version = release.version.to_string();
        let store = hub.settings_store();
        if self.attempted_version(&store).await.as_deref() == Some(version.as_str()) {
            return;
        }
        self.record_attempt(&store, &version).await;
        if let Err(err) = hub.install(&version).await {
            // Already surfaced via `UpdatesHub`'s status; this is just a
            // trace of the scheduler's own request being refused.
            tracing::warn!(%err, version = %version, "auto-update install request was refused");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_clock::LocalClock;
    use crate::updates::checker::test_support::manifest;
    use crate::updates::checker::{CheckError, ReleaseEndpoints};
    use crate::updates::download::VerifiedPackage;
    use crate::updates::hub::test_support::{deps, TestClock};
    use crate::updates::hub::UpdatesDeps;
    use crate::updates::installer::{InstallError, PlatformInstaller};
    use jiff::tz::TimeZone;
    use serde_json::json;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
    use uplink_collectors::service::MemorySettingsStore;
    use uplink_proto::schedule::QuietHours;
    use uplink_proto::updates::{InstallState, UpdateSettings};

    const KEY: &str = "windows-x86_64-nsis";

    fn unix_ms(rfc3339: &str) -> UnixMs {
        rfc3339.parse::<jiff::Timestamp>().unwrap().as_millisecond()
    }

    fn test_clock() -> Arc<TestClock> {
        Arc::new(TestClock(AtomicI64::new(1_000_000)))
    }

    /// Counts real install attempts. `staging_dir` runs once per attempt,
    /// win or lose, before the package is fetched, so it stands in as the
    /// attempt counter; `install` is never reached because the manifest
    /// entry [`unverifiable_manifest`] builds fails `UpdateVerifier::precheck`
    /// (a malformed signature) before any network access, and no signed
    /// fixture exists for a version other than 9.9.9 (12-1's signing keys
    /// were deleted after signing).
    struct CountingInstaller {
        dir: tempfile::TempDir,
        attempts: AtomicUsize,
    }

    impl CountingInstaller {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                dir: tempfile::tempdir().unwrap(),
                attempts: AtomicUsize::new(0),
            })
        }

        fn count(&self) -> usize {
            self.attempts.load(Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl PlatformInstaller for CountingInstaller {
        fn manifest_key(&self) -> Option<&'static str> {
            Some(KEY)
        }

        fn staging_dir(&self) -> Result<PathBuf, InstallError> {
            self.attempts.fetch_add(1, Ordering::SeqCst);
            Ok(self.dir.path().to_path_buf())
        }

        async fn install(&self, _package: VerifiedPackage) -> Result<(), InstallError> {
            unreachable!("precheck always fails first in these tests")
        }
    }

    /// A release manifest naming a package that fails verification (a
    /// signature that is not valid minisign text), so `UpdatesHub::install`
    /// still claims and starts an attempt but it fails fast, without a
    /// network call.
    fn unverifiable_manifest(endpoints: &ReleaseEndpoints, version: &str) -> Vec<u8> {
        let v = semver::Version::parse(version).unwrap();
        let file_name = crate::updates::checker::asset_file_name(KEY, &v).unwrap();
        let url = endpoints.asset_url(&v, &file_name);
        manifest(
            version,
            json!({ KEY: {
                "url": url,
                "signature": "bm90IGEgcmVhbCBzaWduYXR1cmU=",
                "sha256": "0".repeat(64),
            }}),
        )
    }

    fn allowed_hours(start: u16, end: u16) -> QuietHours {
        QuietHours {
            enabled: true,
            start_minute_of_day: start,
            end_minute_of_day: end,
        }
    }

    async fn set_settings(hub: &UpdatesHub, auto_update: bool, allowed_hours: QuietHours) {
        hub.set_settings(UpdateSettings {
            auto_update,
            allowed_hours,
            ..UpdateSettings::default()
        })
        .await
        .unwrap();
    }

    async fn hub_with(
        version: &str,
        clock: Arc<TestClock>,
        local_clock: LocalClock,
        store: Arc<dyn SettingsStore>,
    ) -> (Arc<CountingInstaller>, Arc<UpdatesHub>) {
        let installer = CountingInstaller::new();
        let endpoints = ReleaseEndpoints::production();
        let bytes = unverifiable_manifest(&endpoints, version);
        let mut d: UpdatesDeps = deps(Ok(bytes), installer.clone(), endpoints, clock);
        d.local_clock = Arc::new(local_clock);
        d.settings = store;
        let hub = UpdatesHub::load(d).await;
        hub.check_now().await;
        (installer, hub)
    }

    /// Waits until an install attempt settles as `Failed` (verification
    /// always fails fast for these fixtures; see [`unverifiable_manifest`]).
    async fn wait_for_failure(hub: &UpdatesHub) {
        let mut rx = hub.subscribe();
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            rx.wait_for(|s| matches!(s.install, InstallState::Failed { .. })),
        )
        .await
        .unwrap()
        .unwrap();
    }

    #[tokio::test]
    async fn inside_the_window_a_newer_release_is_attempted_once() {
        let store: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        let (installer, hub) = hub_with("9.9.9", test_clock(), LocalClock::utc(), store).await;
        set_settings(&hub, true, allowed_hours(3 * 60, 5 * 60)).await;
        let scheduler = AutoUpdateScheduler::new();

        // 04:00 UTC (minute 240) is inside 03:00-05:00.
        let now = unix_ms("1970-01-01T04:00:00Z");
        scheduler.tick(&hub, now).await;
        wait_for_failure(&hub).await;
        assert_eq!(installer.count(), 1);
        let settled = hub.status().install;

        // A second tick for the same version does not retry. The claim in
        // `UpdatesHub::install` (status -> `Downloading`) is synchronous, so
        // if the in-memory attempt guard were bypassed the status would
        // already show a fresh attempt right here, before any spawned work
        // runs.
        scheduler.tick(&hub, now).await;
        assert_eq!(hub.status().install, settled, "same version is not retried");
        assert_eq!(installer.count(), 1, "same version is not retried");
    }

    /// The scheduler's own in-progress guard must not let a tick race an
    /// install claimed directly (e.g. a manual request) into recording the
    /// version as attempted: once that install settles, the version still
    /// owes the scheduler a real attempt.
    #[tokio::test]
    async fn an_install_already_in_progress_is_not_retried() {
        let store: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        let (installer, hub) = hub_with("9.9.9", test_clock(), LocalClock::utc(), store).await;
        set_settings(&hub, true, allowed_hours(3 * 60, 5 * 60)).await;
        let scheduler = AutoUpdateScheduler::new();
        let now = unix_ms("1970-01-01T04:00:00Z");

        // Claim the install directly (not through the scheduler), so the
        // status is `Downloading` before the spawned `perform_install` task
        // has had a chance to run.
        let started = hub.install("9.9.9").await.unwrap();
        assert_eq!(
            started.install,
            InstallState::Downloading {
                version: "9.9.9".into()
            }
        );

        scheduler.tick(&hub, now).await;
        assert_eq!(
            hub.status().install,
            InstallState::Downloading {
                version: "9.9.9".into()
            },
            "an install already in progress is not retried"
        );

        wait_for_failure(&hub).await;
        assert_eq!(
            installer.count(),
            1,
            "only the direct call attempted so far"
        );

        // Now that the direct install has settled, the scheduler still owes
        // this version a real attempt: the in-progress guard must not have
        // falsely recorded it as already attempted above.
        scheduler.tick(&hub, now).await;
        wait_for_failure(&hub).await;
        assert_eq!(
            installer.count(),
            2,
            "the in-progress guard must not mark the version as attempted"
        );
    }

    #[tokio::test]
    async fn outside_the_window_nothing_happens() {
        let store: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        let (installer, hub) = hub_with("9.9.9", test_clock(), LocalClock::utc(), store).await;
        set_settings(&hub, true, allowed_hours(3 * 60, 5 * 60)).await;
        let scheduler = AutoUpdateScheduler::new();

        // 10:00 UTC is outside 03:00-05:00.
        let now = unix_ms("1970-01-01T10:00:00Z");
        scheduler.tick(&hub, now).await;
        assert_eq!(installer.count(), 0);
        assert_eq!(hub.status().install, InstallState::Idle);
    }

    #[tokio::test]
    async fn a_window_crossing_midnight_wraps() {
        let store: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        let (installer, hub) = hub_with("9.9.9", test_clock(), LocalClock::utc(), store).await;
        // 23:00-02:00.
        set_settings(&hub, true, allowed_hours(23 * 60, 2 * 60)).await;
        let scheduler = AutoUpdateScheduler::new();

        scheduler.tick(&hub, unix_ms("1970-01-01T12:00:00Z")).await;
        assert_eq!(installer.count(), 0, "noon is outside the wrapped window");
        assert_eq!(hub.status().install, InstallState::Idle);

        scheduler.tick(&hub, unix_ms("1970-01-01T00:30:00Z")).await;
        wait_for_failure(&hub).await;
        assert_eq!(installer.count(), 1, "00:30 is inside 23:00-02:00");
    }

    #[tokio::test]
    async fn a_disabled_window_never_installs() {
        let store: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        let (installer, hub) = hub_with("9.9.9", test_clock(), LocalClock::utc(), store).await;
        let window = QuietHours {
            enabled: false,
            ..allowed_hours(0, 24 * 60 - 1)
        };
        set_settings(&hub, true, window).await;
        let scheduler = AutoUpdateScheduler::new();

        scheduler.tick(&hub, unix_ms("1970-01-01T04:00:00Z")).await;
        assert_eq!(installer.count(), 0);
        assert_eq!(hub.status().install, InstallState::Idle);
    }

    #[tokio::test]
    async fn auto_update_off_never_installs() {
        let store: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        let (installer, hub) = hub_with("9.9.9", test_clock(), LocalClock::utc(), store).await;
        set_settings(&hub, false, allowed_hours(3 * 60, 5 * 60)).await;
        let scheduler = AutoUpdateScheduler::new();

        scheduler.tick(&hub, unix_ms("1970-01-01T04:00:00Z")).await;
        assert_eq!(installer.count(), 0);
        assert_eq!(hub.status().install, InstallState::Idle);
    }

    #[tokio::test]
    async fn unknown_latest_does_nothing() {
        let installer = CountingInstaller::new();
        let endpoints = ReleaseEndpoints::production();
        let mut d: UpdatesDeps = deps(
            Err(CheckError::TimedOut),
            installer.clone(),
            endpoints,
            test_clock(),
        );
        d.settings = Arc::new(MemorySettingsStore::default());
        let hub = UpdatesHub::load(d).await;
        // No successful check ever ran, so `latest_release()` is `None`.
        set_settings(&hub, true, allowed_hours(3 * 60, 5 * 60)).await;
        let scheduler = AutoUpdateScheduler::new();

        scheduler.tick(&hub, unix_ms("1970-01-01T04:00:00Z")).await;
        assert_eq!(installer.count(), 0);
        assert_eq!(hub.status().install, InstallState::Idle);
    }

    #[tokio::test]
    async fn a_newer_version_is_retried_after_a_failure() {
        let store: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        let (installer, hub) =
            hub_with("9.9.9", test_clock(), LocalClock::utc(), store.clone()).await;
        set_settings(&hub, true, allowed_hours(3 * 60, 5 * 60)).await;
        let scheduler = AutoUpdateScheduler::new();
        let now = unix_ms("1970-01-01T04:00:00Z");

        scheduler.tick(&hub, now).await;
        wait_for_failure(&hub).await;
        assert_eq!(installer.count(), 1);

        // A fresh check finds a newer release (a new hub stands in for the
        // running hub's next scheduled check finding "9.9.10").
        let (installer2, hub2) = hub_with("9.9.10", test_clock(), LocalClock::utc(), store).await;
        set_settings(&hub2, true, allowed_hours(3 * 60, 5 * 60)).await;

        // The *same* scheduler instance (its in-memory marker still says
        // "9.9.9") attempts the newer version.
        scheduler.tick(&hub2, now).await;
        wait_for_failure(&hub2).await;
        assert_eq!(installer2.count(), 1, "a newer version is retried");
    }

    #[tokio::test]
    async fn a_restart_does_not_retry_a_failed_version() {
        let store: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        let (installer, hub) =
            hub_with("9.9.9", test_clock(), LocalClock::utc(), store.clone()).await;
        set_settings(&hub, true, allowed_hours(3 * 60, 5 * 60)).await;
        let scheduler = AutoUpdateScheduler::new();
        let now = unix_ms("1970-01-01T04:00:00Z");

        scheduler.tick(&hub, now).await;
        wait_for_failure(&hub).await;
        assert_eq!(installer.count(), 1);

        // "Restart": a brand new hub and a brand new scheduler, but the same
        // settings store, still reporting the same version as the latest.
        // The hub's install state itself does not survive a restart.
        let (installer_after_restart, hub_after_restart) =
            hub_with("9.9.9", test_clock(), LocalClock::utc(), store).await;
        assert_eq!(hub_after_restart.status().install, InstallState::Idle);

        let scheduler_after_restart = AutoUpdateScheduler::new();
        scheduler_after_restart.tick(&hub_after_restart, now).await;
        assert_eq!(
            hub_after_restart.status().install,
            InstallState::Idle,
            "the persisted marker blocks a retry after a restart"
        );
        assert_eq!(
            installer_after_restart.count(),
            0,
            "the persisted marker blocks a retry after a restart"
        );
    }

    #[tokio::test]
    async fn a_dst_shift_moves_the_local_window() {
        let store: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        let zone = TimeZone::posix("EST5EDT,M3.2.0,M11.1.0").unwrap();
        let (installer, hub) =
            hub_with("9.9.9", test_clock(), LocalClock::fixed(zone), store).await;
        // 00:00-02:00 local.
        set_settings(&hub, true, allowed_hours(0, 2 * 60)).await;
        let scheduler = AutoUpdateScheduler::new();

        // Just before the spring-forward jump: 01:59 EST, inside the window.
        scheduler.tick(&hub, unix_ms("2026-03-08T06:59:00Z")).await;
        wait_for_failure(&hub).await;
        assert_eq!(installer.count(), 1, "01:59 local is inside 00:00-02:00");
    }
}
