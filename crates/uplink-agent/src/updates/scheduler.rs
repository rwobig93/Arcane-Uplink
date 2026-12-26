//! [`AutoUpdateScheduler`]: the [`UpdateTick`] hook for unattended updates.
//!
//! Installs a newer version only while `auto_update` is on and the local clock
//! ([`crate::local_clock::LocalClock`]) is inside "Auto Update Allowed
//! Hours" ([`QuietHours::contains`]). An attempt that failed before the
//! installer started, for example on a dropped download, is repeated after
//! [`RETRY_DELAYS`], [`MAX_ATTEMPTS`] times per version. Once the installer
//! was started for a version it never is again without a person asking
//! ([`UpdatesHub::allows_unattended`]). Every attempt is saved through
//! [`UpdatesHub::settings_store`] before it begins, and none is made when that
//! fails, so restarts cannot add attempts.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use uplink_collectors::service::{settings_key, SettingsStore};
use uplink_proto::query::UnixMs;
use uplink_proto::updates::PILLAR;

use super::hub::{UpdateTick, UpdatesHub};

const STATE_NAME: &str = "auto_update_attempt";

/// Unattended attempts per version.
pub const MAX_ATTEMPTS: u32 = 5;
/// Shortest time from one attempt to the next; the later ones reach into the
/// next nights' allowed hours.
pub const RETRY_DELAYS: [Duration; MAX_ATTEMPTS as usize - 1] = [
    Duration::from_secs(10 * 60),
    Duration::from_secs(30 * 60),
    Duration::from_secs(2 * 3600),
    Duration::from_secs(12 * 3600),
];

/// Persisted: the last version tried and how often.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct AttemptState {
    /// Empty = none yet.
    version: String,
    /// Agents up to 1.4.0 saved only the version, before their single attempt,
    /// so whether the installer started is unknown and none is left.
    #[serde(default = "AttemptState::none_left")]
    attempts: u32,
    #[serde(default)]
    last_attempt_unix_ms: UnixMs,
}

impl AttemptState {
    fn none_left() -> u32 {
        MAX_ATTEMPTS
    }

    /// The state once `version` is tried at `now`, `None` when it may not be.
    fn next(&self, version: &str, now: UnixMs) -> Option<Self> {
        let made = if self.version == version {
            self.attempts
        } else {
            0
        };
        if made > 0 {
            let delay = RETRY_DELAYS.get(made as usize - 1)?;
            let delay = i64::try_from(delay.as_millis()).unwrap_or(i64::MAX);
            // A last attempt in the future means the clock was set back.
            if (0..delay).contains(&now.saturating_sub(self.last_attempt_unix_ms)) {
                return None;
            }
        }
        Some(Self {
            version: version.to_owned(),
            attempts: made + 1,
            last_attempt_unix_ms: now,
        })
    }
}

/// Starts unattended installs inside the allowed hours.
#[derive(Default)]
pub struct AutoUpdateScheduler {
    /// `None` until loaded.
    state: Mutex<Option<AttemptState>>,
}

impl AutoUpdateScheduler {
    pub fn new() -> Self {
        Self::default()
    }

    fn key() -> String {
        settings_key(PILLAR, STATE_NAME)
    }

    /// Claims the next attempt for `version`, in memory and in `store`;
    /// `false` when none is due.
    async fn claim_attempt(
        &self,
        store: &Arc<dyn SettingsStore>,
        version: &str,
        now: UnixMs,
    ) -> bool {
        let mut cached = self.state.lock().await;
        let state = match cached.take() {
            Some(state) => state,
            None => store
                .load_or_default(&Self::key())
                .await
                .unwrap_or_else(|err| {
                    tracing::warn!(
                        %err,
                        "auto-update attempts unreadable; treating as none"
                    );
                    AttemptState::default()
                }),
        };
        let Some(next) = state.next(version, now) else {
            *cached = Some(state);
            return false;
        };
        let saved = store.save_typed(&Self::key(), &next).await;
        *cached = Some(next);
        if let Err(err) = saved {
            tracing::warn!(%err, version, "auto-update attempt not saved; not installing");
            return false;
        }
        true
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
        if !release.info.update_available || release.package.is_none() {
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
        if !hub.allows_unattended(&version) {
            return;
        }
        if !self
            .claim_attempt(&hub.settings_store(), &version, now)
            .await
        {
            return;
        }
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
    use crate::updates::checker::{CheckError, ReleaseEndpoints, UpdateSource};
    use crate::updates::download::VerifiedPackage;
    use crate::updates::hub::test_support::{deps, TestClock};
    use crate::updates::hub::UpdatesDeps;
    use crate::updates::installer::{InstallError, PlatformInstaller};
    use crate::updates::verify::fixtures;
    use jiff::tz::TimeZone;
    use serde_json::json;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
    use uplink_collectors::error::PersistError;
    use uplink_collectors::service::MemorySettingsStore;
    use uplink_proto::codec::FrameCodec;
    use uplink_proto::schedule::QuietHours;
    use uplink_proto::updates::{InstallFailure, InstallState, UpdateSettings, UpdateStatus};
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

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
    /// fixture exists for a version other than 9.9.9 (the original signing keys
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
    fn unverifiable_manifest(source: &UpdateSource, version: &str) -> Vec<u8> {
        let v = semver::Version::parse(version).unwrap();
        let file_name = crate::updates::checker::asset_file_name(KEY, &v).unwrap();
        let url = source.endpoints.asset_url(&v, &file_name);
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
        let endpoints = UpdateSource::github();
        let bytes = unverifiable_manifest(&endpoints, version);
        let mut d: UpdatesDeps = deps(Ok(bytes), installer.clone(), endpoints, clock);
        d.local_clock = Arc::new(local_clock);
        d.settings = store;
        let hub = UpdatesHub::load(d).await;
        hub.check_now().await;
        (installer, hub)
    }

    async fn wait_for(hub: &UpdatesHub, reached: impl FnMut(&UpdateStatus) -> bool) {
        let mut rx = hub.subscribe();
        // Some attempts download and verify a real package.
        tokio::time::timeout(Duration::from_secs(60), rx.wait_for(reached))
            .await
            .unwrap()
            .unwrap();
    }

    /// Waits until an install attempt settles as `Failed` (verification
    /// always fails fast for these fixtures; see [`unverifiable_manifest`]).
    async fn wait_for_failure(hub: &UpdatesHub) {
        wait_for(hub, |s| matches!(s.install, InstallState::Failed { .. })).await;
    }

    /// Counts how often it was started and always ends the same way.
    struct ScriptedInstaller {
        dir: tempfile::TempDir,
        result: Result<(), InstallError>,
        launches: AtomicUsize,
    }

    impl ScriptedInstaller {
        fn new(result: Result<(), InstallError>) -> Arc<Self> {
            Arc::new(Self {
                dir: tempfile::tempdir().unwrap(),
                result,
                launches: AtomicUsize::new(0),
            })
        }

        fn launches(&self) -> usize {
            self.launches.load(Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl PlatformInstaller for ScriptedInstaller {
        fn manifest_key(&self) -> Option<&'static str> {
            Some(KEY)
        }

        fn staging_dir(&self) -> Result<PathBuf, InstallError> {
            Ok(self.dir.path().to_path_buf())
        }

        async fn install(&self, _package: VerifiedPackage) -> Result<(), InstallError> {
            self.launches.fetch_add(1, Ordering::SeqCst);
            self.result.clone()
        }
    }

    /// Serves the signed 9.9.9 fixture, or whatever it is told to answer.
    struct PackageHost(MockServer);

    impl PackageHost {
        async fn new(answer: ResponseTemplate) -> Self {
            let host = Self(MockServer::start().await);
            host.serve(answer).await;
            host
        }

        async fn serve(&self, answer: ResponseTemplate) {
            self.0.reset().await;
            Mock::given(method("GET"))
                .respond_with(answer)
                .mount(&self.0)
                .await;
        }

        async fn requests(&self) -> usize {
            self.0.received_requests().await.unwrap().len()
        }

        /// A hub that installs unattended at any hour.
        async fn hub(
            &self,
            installer: Arc<ScriptedInstaller>,
            store: Arc<dyn SettingsStore>,
        ) -> Arc<UpdatesHub> {
            let source = UpdateSource {
                name: "test",
                endpoints: ReleaseEndpoints::custom(&self.0.uri()),
            };
            let version = semver::Version::new(9, 9, 9);
            let bytes = manifest(
                "9.9.9",
                json!({ KEY: {
                    "url": source.endpoints.asset_url(&version, fixtures::NAME),
                    "signature": fixtures::SIGNATURE,
                    "sha256": crate::updates::verify::sha256_hex(fixtures::PACKAGE),
                }}),
            );
            let mut d = deps(Ok(bytes), installer, source, test_clock());
            d.settings = store;
            let hub = UpdatesHub::load(d).await;
            hub.check_now().await;
            set_settings(&hub, true, allowed_hours(0, 24 * 60 - 1)).await;
            hub
        }
    }

    #[tokio::test]
    async fn inside_the_window_a_newer_release_is_attempted_once_per_delay() {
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

        // A second tick for the same version does not retry yet. The claim in
        // `UpdatesHub::install` (status -> `Downloading`) is synchronous, so
        // if the in-memory attempt guard were bypassed the status would
        // already show a fresh attempt right here, before any spawned work
        // runs.
        scheduler.tick(&hub, now).await;
        assert_eq!(hub.status().install, settled, "not retried at once");
        assert_eq!(installer.count(), 1, "not retried at once");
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
        let endpoints = UpdateSource::github();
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
    async fn a_restart_does_not_shorten_the_retry_delay() {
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
        // A failure before the installer started does not survive a restart.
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
    async fn only_failures_before_the_installer_starts_are_retried_up_to_the_limit() {
        let store: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        let host = PackageHost::new(ResponseTemplate::new(503)).await;
        let installer = ScriptedInstaller::new(Err(InstallError::Failed("exit code 2".into())));
        let hub = host.hub(installer.clone(), store.clone()).await;
        let scheduler = AutoUpdateScheduler::new();
        let mut now = unix_ms("1970-01-01T04:00:00Z");
        for attempt in 1..=MAX_ATTEMPTS {
            scheduler.tick(&hub, now).await;
            wait_for_failure(&hub).await;
            assert_eq!(hub.status().install_failure, InstallFailure::Download);
            assert_eq!(host.requests().await, attempt as usize);
            if let Some(delay) = RETRY_DELAYS.get(attempt as usize - 1) {
                let delay = i64::try_from(delay.as_millis()).unwrap();
                // A restart in between neither adds nor loses an attempt.
                AutoUpdateScheduler::new().tick(&hub, now + delay - 1).await;
                assert_eq!(hub.status().install_failure, InstallFailure::Download);
                assert_eq!(host.requests().await, attempt as usize, "too early");
                now += delay;
            }
        }
        for scheduler in [scheduler, AutoUpdateScheduler::new()] {
            scheduler.tick(&hub, now + 365 * 24 * 3_600_000).await;
            assert!(!hub.status().install.in_progress(), "no attempt is left");
        }
        assert_eq!(host.requests().await, MAX_ATTEMPTS as usize);
        assert_eq!(installer.launches(), 0);
        assert_eq!(hub.status().last_install, None, "nothing was launched");
    }

    #[tokio::test]
    async fn a_download_that_recovers_is_installed() {
        let store: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        let host = PackageHost::new(ResponseTemplate::new(503)).await;
        let installer = ScriptedInstaller::new(Ok(()));
        let hub = host.hub(installer.clone(), store).await;
        let scheduler = AutoUpdateScheduler::new();
        let now = unix_ms("1970-01-01T04:00:00Z");
        scheduler.tick(&hub, now).await;
        wait_for_failure(&hub).await;

        host.serve(ResponseTemplate::new(200).set_body_bytes(fixtures::PACKAGE))
            .await;
        scheduler.tick(&hub, now + 11 * 60_000).await;
        wait_for(&hub, |s| {
            matches!(s.install, InstallState::Installing { .. })
        })
        .await;
        assert_eq!(hub.status().install_failure, InstallFailure::Unknown);
    }

    #[tokio::test]
    async fn an_installer_that_started_is_never_started_again_unattended() {
        let store: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        let package = || ResponseTemplate::new(200).set_body_bytes(fixtures::PACKAGE);
        let host = PackageHost::new(package()).await;
        let installer = ScriptedInstaller::new(Err(InstallError::Failed("exit code 2".into())));
        let hub = host.hub(installer.clone(), store.clone()).await;
        let scheduler = AutoUpdateScheduler::new();
        let now = unix_ms("1970-01-01T04:00:00Z");
        scheduler.tick(&hub, now).await;
        wait_for_failure(&hub).await;
        assert_eq!(installer.launches(), 1);
        assert_eq!(hub.status().install_failure, InstallFailure::Installer);

        let later = now + 30 * 24 * 3_600_000;
        scheduler.tick(&hub, later).await;
        assert!(!hub.status().install.in_progress());
        let restarted = host.hub(installer.clone(), store).await;
        assert_eq!(
            restarted.status().install_failure,
            InstallFailure::Installer
        );
        AutoUpdateScheduler::new().tick(&restarted, later).await;
        assert!(!restarted.status().install.in_progress());
        assert_eq!(installer.launches(), 1);

        restarted.install("9.9.9").await.unwrap();
        wait_for_failure(&restarted).await;
        assert_eq!(installer.launches(), 2, "a person may still retry");
    }

    /// The marker of agents up to 1.4.0, which made one attempt per version.
    #[derive(Serialize, Deserialize)]
    struct AttemptV140 {
        version: String,
    }

    #[tokio::test]
    async fn the_marker_of_an_older_agent_still_blocks_its_version_only() {
        let saved = |version: &str| AttemptV140 {
            version: version.into(),
        };
        for (marker, attempts) in [("9.9.9", 0), ("9.9.8", 1)] {
            let store: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
            store
                .save_typed(&AutoUpdateScheduler::key(), &saved(marker))
                .await
                .unwrap();
            let (installer, hub) =
                hub_with("9.9.9", test_clock(), LocalClock::utc(), store.clone()).await;
            set_settings(&hub, true, allowed_hours(3 * 60, 5 * 60)).await;
            let now = unix_ms("2026-01-01T04:00:00Z");
            AutoUpdateScheduler::new().tick(&hub, now).await;
            if attempts > 0 {
                wait_for_failure(&hub).await;
                let bytes = store.load(&AutoUpdateScheduler::key()).await.unwrap();
                let old: AttemptV140 = FrameCodec::decode(&bytes.unwrap()).unwrap();
                assert_eq!(old.version, "9.9.9", "readable after a downgrade");
            }
            assert_eq!(installer.count(), attempts, "{marker}");
        }
    }

    /// Reads like the memory store, never saves.
    struct ReadOnlyStore;

    #[async_trait]
    impl SettingsStore for ReadOnlyStore {
        async fn load(&self, _key: &str) -> Result<Option<Vec<u8>>, PersistError> {
            Ok(None)
        }

        async fn save(&self, _key: &str, _value: Vec<u8>) -> Result<(), PersistError> {
            Err(PersistError("disk full".into()))
        }
    }

    #[tokio::test]
    async fn an_attempt_that_cannot_be_saved_is_not_made() {
        let scheduler = AutoUpdateScheduler::new();
        let store: Arc<dyn SettingsStore> = Arc::new(ReadOnlyStore);
        assert!(!scheduler.claim_attempt(&store, "9.9.9", 1).await);
    }

    #[test]
    fn a_clock_set_back_does_not_stall_the_retry() {
        let state = AttemptState::default().next("1.1.0", 1_000_000).unwrap();
        assert_eq!(state.next("1.1.0", 1_000_001), None);
        assert_eq!(state.next("1.1.0", 5).unwrap().attempts, 2);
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
