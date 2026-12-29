//! [`UpdatesHub`]: owns update settings, the last check result and the
//! install state machine; publishes [`UpdateStatus`] on a watch channel.

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::{Mutex, RwLock};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use uplink_collectors::service::SettingsStore;
use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::query::UnixMs;
use uplink_proto::updates::{InstallFailure, InstallState, UpdateSettings, UpdateStatus};

use super::checker::{
    CheckSchedule, CheckedRelease, HttpManifestFetcher, ManifestSource, PackageSource,
    ReleaseChecker, UpdateSource,
};
use super::download::{DownloadError, PackageDownloader, VerifiedPackage};
use super::installer::{InstallError, PlatformInstaller};
use super::launch::LaunchLog;
use super::settings::UpdateSettingsRepo;
use super::verify::UpdateVerifier;
use super::{SystemWallClock, WallClock};
use crate::http_clients::HttpClients;
use crate::local_clock::LocalClock;

/// How often [`UpdatesHub::run`] ticks (checks follow `check_interval_hours`).
pub const TICK_INTERVAL: Duration = Duration::from_secs(60);

/// Periodic hook run on every [`UpdatesHub::run`] tick after the check
/// schedule (the auto-update scheduler implements this).
#[async_trait]
pub trait UpdateTick: Send + Sync + 'static {
    async fn tick(&self, hub: &Arc<UpdatesHub>, now: UnixMs);
}

pub struct UpdatesDeps {
    pub settings: Arc<dyn SettingsStore>,
    /// Tried in order; the first that serves a valid manifest wins.
    pub sources: Vec<ManifestSource>,
    pub downloader: Arc<PackageDownloader>,
    pub installer: Arc<dyn PlatformInstaller>,
    pub clock: Arc<dyn WallClock>,
    pub local_clock: Arc<LocalClock>,
    pub current: semver::Version,
}

impl UpdatesDeps {
    /// Production wiring: fixed HTTPS endpoints, embedded release key, this
    /// build's platform installer and the running agent version.
    pub fn production(
        settings: Arc<dyn SettingsStore>,
        local_clock: Arc<LocalClock>,
        clients: &HttpClients,
    ) -> anyhow::Result<Self> {
        let verifier = UpdateVerifier::embedded()?;
        let sources = UpdateSource::production()
            .into_iter()
            .map(|source| {
                let fetcher = HttpManifestFetcher::with_clients(&source.endpoints, clients);
                ManifestSource::new(source, Arc::new(fetcher))
            })
            .collect();
        Ok(Self {
            settings,
            sources,
            downloader: Arc::new(PackageDownloader::with_clients(
                Arc::new(verifier),
                true,
                clients,
            )),
            installer: super::installer::platform_installer(),
            clock: Arc::new(SystemWallClock),
            local_clock,
            current: ReleaseChecker::agent_version(),
        })
    }
}

pub struct UpdatesHub {
    settings_repo: UpdateSettingsRepo,
    /// The same store `settings_repo` wraps; a seam for state beyond
    /// `updates.settings` (the auto-update attempt marker).
    settings_store: Arc<dyn SettingsStore>,
    settings: RwLock<UpdateSettings>,
    checker: ReleaseChecker,
    downloader: Arc<PackageDownloader>,
    installer: Arc<dyn PlatformInstaller>,
    clock: Arc<dyn WallClock>,
    local_clock: Arc<LocalClock>,
    status: watch::Sender<UpdateStatus>,
    release: RwLock<Option<CheckedRelease>>,
    last_attempt: Mutex<Option<UnixMs>>,
    check_lock: tokio::sync::Mutex<()>,
    launches: LaunchLog,
}

/// A failed install as the status reports it.
struct FailedInstall {
    failure: InstallFailure,
    reason: String,
}

impl FailedInstall {
    fn new(failure: InstallFailure, reason: impl std::fmt::Display) -> Self {
        Self {
            failure,
            reason: reason.to_string(),
        }
    }

    /// `stage` is the kind of a plain failure at this point.
    fn at(stage: InstallFailure) -> impl Fn(InstallError) -> Self {
        move |err| Self::new(err.failure(stage), err)
    }
}

impl From<DownloadError> for FailedInstall {
    fn from(err: DownloadError) -> Self {
        Self::new(err.failure(), err)
    }
}

fn bad_request(message: impl Into<String>) -> RemoteError {
    RemoteError::new(ErrorCode::BadRequest, message)
}

impl UpdatesHub {
    pub async fn load(deps: UpdatesDeps) -> Arc<Self> {
        let settings_store = deps.settings.clone();
        let settings_repo = UpdateSettingsRepo::new(deps.settings);
        let settings = settings_repo.load().await;
        let platform_key = deps.installer.manifest_key();
        let now = deps.clock.now_unix_ms();
        let ended = deps.installer.ended().await;
        let launches = LaunchLog::load(settings_store.clone(), &deps.current, now, ended).await;
        let (install, install_failure) = launches.initial_state();
        let initial = UpdateStatus {
            current: deps.current.to_string(),
            install,
            install_failure,
            last_install: launches.outcome(),
            install_supported: platform_key.is_some(),
            ..UpdateStatus::default()
        };
        let hub = Arc::new(Self {
            settings_repo,
            settings_store,
            settings: RwLock::new(settings),
            checker: ReleaseChecker::new(deps.sources, deps.current, platform_key),
            downloader: deps.downloader,
            installer: deps.installer,
            clock: deps.clock,
            local_clock: deps.local_clock,
            status: watch::channel(initial).0,
            release: RwLock::new(None),
            last_attempt: Mutex::new(None),
            check_lock: tokio::sync::Mutex::new(()),
            launches,
        });
        if let Some((version, started)) = hub.launches.unfinished() {
            tokio::spawn(Arc::clone(&hub).resume_install(version, started));
        }
        hub
    }

    pub fn status(&self) -> UpdateStatus {
        self.status.borrow().clone()
    }

    /// Current value first, then every change.
    pub fn subscribe(&self) -> watch::Receiver<UpdateStatus> {
        self.status.subscribe()
    }

    pub fn settings(&self) -> UpdateSettings {
        *self.settings.read()
    }

    /// The last successful check, including the package source; `None` =
    /// unknown.
    pub fn latest_release(&self) -> Option<CheckedRelease> {
        self.release.read().clone()
    }

    pub fn local_clock(&self) -> &Arc<LocalClock> {
        &self.local_clock
    }

    /// The agent settings store, for state seams beyond `updates.settings`
    /// (the auto-update attempt marker survives a restart through it).
    pub fn settings_store(&self) -> Arc<dyn SettingsStore> {
        self.settings_store.clone()
    }

    /// Whether the installer for `version` may be started without a person
    /// asking for it; see [`LaunchLog::blocks_unattended`].
    pub fn allows_unattended(&self, version: &str) -> bool {
        !self.launches.blocks_unattended(version)
    }

    pub fn now_unix_ms(&self) -> UnixMs {
        self.clock.now_unix_ms()
    }

    pub async fn set_settings(
        &self,
        settings: UpdateSettings,
    ) -> Result<UpdateSettings, RemoteError> {
        UpdateSettingsRepo::validate(&settings).map_err(bad_request)?;
        self.settings_repo
            .save(&settings)
            .await
            .map_err(|err| RemoteError::new(ErrorCode::Internal, err.to_string()))?;
        *self.settings.write() = settings;
        Ok(settings)
    }

    /// Checks now regardless of `check_enabled`; concurrent calls serialise.
    pub async fn check_now(&self) -> UpdateStatus {
        let _one_at_a_time = self.check_lock.lock().await;
        let result = self.checker.check().await;
        let now = self.clock.now_unix_ms();
        *self.last_attempt.lock() = Some(now);
        match result {
            Ok(release) => {
                let info = release.info.clone();
                *self.release.write() = Some(release);
                self.status.send_modify(|status| {
                    if matches!(&status.install, InstallState::Failed { version, .. } if *version != info.version)
                    {
                        status.install = InstallState::Idle;
                        status.install_failure = InstallFailure::Unknown;
                    }
                    status.latest = Some(info);
                    status.error = None;
                    status.checked_at_unix_ms = Some(now);
                });
            }
            Err(err) => {
                tracing::warn!(%err, "update check failed; status unknown");
                *self.release.write() = None;
                self.status.send_modify(|status| {
                    status.latest = None;
                    status.error = Some(err.to_string());
                    status.checked_at_unix_ms = Some(now);
                });
            }
        }
        self.status()
    }

    /// Runs a scheduled check when enabled and due; `true` if one ran.
    pub async fn tick_checks(&self) -> bool {
        let settings = self.settings();
        if !settings.check_enabled {
            return false;
        }
        let last = *self.last_attempt.lock();
        let schedule = CheckSchedule::every_hours(settings.check_interval_hours);
        if !schedule.is_due(last, self.clock.now_unix_ms()) {
            return false;
        }
        self.check_now().await;
        true
    }

    /// Ticks immediately (the startup check), then every `every`, running
    /// the check schedule and each hook until `shutdown`.
    pub async fn run(
        self: Arc<Self>,
        hooks: Vec<Arc<dyn UpdateTick>>,
        every: Duration,
        shutdown: CancellationToken,
    ) {
        let mut ticker = tokio::time::interval(every.max(Duration::from_millis(10)));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                _ = ticker.tick() => {}
            }
            let tick = async {
                self.tick_checks().await;
                let now = self.clock.now_unix_ms();
                for hook in &hooks {
                    hook.tick(&self, now).await;
                }
            };
            tokio::select! {
                () = shutdown.cancelled() => break,
                () = tick => {}
            }
        }
    }

    /// Starts installing `version` in the background and returns the status
    /// (`Downloading`). Callers are already authorised; this re-checks only
    /// what the request must match.
    pub async fn install(self: &Arc<Self>, version: &str) -> Result<UpdateStatus, RemoteError> {
        if self.installer.manifest_key().is_none() {
            return Err(RemoteError::new(
                ErrorCode::Unimplemented,
                InstallError::Unsupported.to_string(),
            ));
        }
        let release = self
            .latest_release()
            .ok_or_else(|| bad_request("No release is known yet. Check for updates first."))?;
        let requested = semver::Version::parse(version.trim()).map_err(|_| {
            bad_request("That is not a valid version. Check for updates and try again.")
        })?;
        if requested != release.version {
            return Err(bad_request(format!(
                "Version {requested} is not the latest release ({}). Check for updates and try again.",
                release.version
            )));
        }
        if !release.info.update_available {
            return Err(bad_request(format!(
                "Version {requested} is not newer than the version you are running ({}).",
                self.checker.current()
            )));
        }
        let package = release
            .package
            .clone()
            .ok_or_else(|| bad_request("This release has no installer for this computer. Download it from the release page."))?;
        // Also covers an installer this process did not start: its package and
        // request must not be replaced.
        if self.installer.ended().await.is_none() {
            return Err(bad_request("An update is already being installed."));
        }
        let claimed = self.status.send_if_modified(|status| {
            if status.install.in_progress() {
                false
            } else {
                status.install = InstallState::Downloading {
                    version: requested.to_string(),
                };
                status.install_failure = InstallFailure::Unknown;
                true
            }
        });
        if !claimed {
            return Err(bad_request("An update is already being installed."));
        }
        tracing::info!(version = %requested, "update install started");
        tokio::spawn(Arc::clone(self).perform_install(requested, package, release.source));
        Ok(self.status())
    }

    /// Downloads from the served source; when that host cannot be reached,
    /// retries once from another source that lists the identical package.
    async fn download_package(
        &self,
        package: &PackageSource,
        version: &semver::Version,
        served_by: &str,
        dir: &std::path::Path,
    ) -> Result<VerifiedPackage, DownloadError> {
        let err = match self.downloader.download(package, version, dir).await {
            Ok(verified) => return Ok(verified),
            Err(err) if err.is_fetch_failure() => err,
            Err(err) => return Err(err),
        };
        let Some((name, alternate)) = self
            .checker
            .alternate_package(served_by, version, &package.expected.sha256_hex)
            .await
        else {
            return Err(err);
        };
        tracing::warn!(%version, from = served_by, to = name, %err, "package download failed; retrying from another source");
        self.downloader.download(&alternate, version, dir).await
    }

    async fn perform_install(
        self: Arc<Self>,
        version: semver::Version,
        package: PackageSource,
        served_by: &'static str,
    ) {
        let failed = match self.stage(&version, &package, served_by).await {
            Ok(staged) => match self.launch(&version, staged).await {
                Ok(()) => return,
                Err(failed) => failed,
            },
            Err(failed) => failed,
        };
        self.report_failure(version.to_string(), failed);
    }

    /// Follows an installer that an earlier agent process started.
    async fn resume_install(self: Arc<Self>, version: String, started: UnixMs) {
        tracing::info!(%version, "the update installer is still running");
        if let Err(failed) = self.follow(started, self.installer.wait_end()).await {
            self.report_failure(version, failed);
        }
    }

    fn report_failure(&self, version: String, failed: FailedInstall) {
        tracing::warn!(%version, reason = %failed.reason, "update install failed");
        self.status.send_modify(|status| {
            status.install = InstallState::Failed {
                version,
                reason: failed.reason,
            };
            status.install_failure = failed.failure;
            status.last_install = self.launches.outcome();
        });
    }

    /// Everything before the installer runs; ends with the launch recorded.
    async fn stage(
        &self,
        version: &semver::Version,
        package: &PackageSource,
        served_by: &str,
    ) -> Result<VerifiedPackage, FailedInstall> {
        let not_ready = FailedInstall::at(InstallFailure::NotReady);
        let dir = self.installer.staging_dir().map_err(&not_ready)?;
        let verified = self
            .download_package(package, version, served_by, &dir)
            .await?;
        // Before `Installing`: UIs exit on it (relaunch marker).
        self.installer
            .prepare(&verified)
            .await
            .map_err(&not_ready)?;
        let now = self.clock.now_unix_ms();
        if let Err(err) = self
            .launches
            .start(version, self.checker.current(), now)
            .await
        {
            let _ = std::fs::remove_file(verified.path());
            return Err(FailedInstall::new(
                InstallFailure::Storage,
                format!("saving the update install failed: {err}"),
            ));
        }
        Ok(verified)
    }

    /// Runs the installer. May not return on success (the agent restarts).
    async fn launch(
        &self,
        version: &semver::Version,
        package: VerifiedPackage,
    ) -> Result<(), FailedInstall> {
        self.status.send_modify(|status| {
            status.install = InstallState::Installing {
                version: version.to_string(),
            }
        });
        let started = self.clock.now_unix_ms();
        self.follow(started, self.installer.install(package)).await
    }

    /// Waits for the installer started at `started` to end. Once it is overdue
    /// the status says so, and the wait goes on: only the end settles it.
    async fn follow(
        &self,
        started: UnixMs,
        end: impl Future<Output = Result<(), InstallError>> + Send,
    ) -> Result<(), FailedInstall> {
        let mut end = pin!(end);
        let mut result = None;
        if let Some(limit) = self.installer.overdue_after() {
            let ran = self.clock.now_unix_ms().saturating_sub(started);
            let ran = Duration::from_millis(u64::try_from(ran).unwrap_or(0));
            let left = limit.saturating_sub(ran);
            result = tokio::time::timeout(left, &mut end).await.ok();
            if result.is_none() {
                tracing::warn!("the update installer takes longer than usual; still waiting");
                self.status
                    .send_modify(|status| status.install_overdue = true);
            }
        }
        let result = match result {
            Some(result) => result,
            None => end.await,
        };
        self.status
            .send_if_modified(|status| std::mem::take(&mut status.install_overdue));
        let failed = match result.map_err(FailedInstall::at(InstallFailure::Installer)) {
            Ok(()) => return Ok(()),
            Err(failed) => failed,
        };
        self.launches
            .fail(failed.failure, &failed.reason, self.clock.now_unix_ms())
            .await;
        Err(failed)
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use crate::updates::checker::test_support::StaticFetcher;
    use crate::updates::checker::CheckError;
    use crate::updates::installer::NotifyOnlyInstaller;
    use crate::updates::verify::fixtures;
    use std::sync::atomic::{AtomicI64, Ordering};
    use uplink_collectors::service::MemorySettingsStore;

    pub struct TestClock(pub AtomicI64);

    impl WallClock for TestClock {
        fn now_unix_ms(&self) -> UnixMs {
            self.0.load(Ordering::SeqCst)
        }
    }

    impl TestClock {
        pub fn advance(&self, by: Duration) {
            self.0
                .fetch_add(i64::try_from(by.as_millis()).unwrap(), Ordering::SeqCst);
        }
    }

    pub fn deps(
        fetch: Result<Vec<u8>, CheckError>,
        installer: Arc<dyn PlatformInstaller>,
        source: UpdateSource,
        clock: Arc<TestClock>,
    ) -> UpdatesDeps {
        deps_with_sources(
            vec![ManifestSource::new(
                source,
                Arc::new(StaticFetcher::new(fetch)),
            )],
            installer,
            clock,
        )
    }

    pub fn deps_with_sources(
        sources: Vec<ManifestSource>,
        installer: Arc<dyn PlatformInstaller>,
        clock: Arc<TestClock>,
    ) -> UpdatesDeps {
        let verifier = UpdateVerifier::from_public_key_file(fixtures::PUBLIC_KEY).unwrap();
        UpdatesDeps {
            settings: Arc::new(MemorySettingsStore::default()),
            sources,
            downloader: Arc::new(PackageDownloader::new(Arc::new(verifier), false)),
            installer,
            clock,
            local_clock: Arc::new(LocalClock::utc()),
            current: semver::Version::parse("9.9.8").unwrap(),
        }
    }

    pub fn notify_only() -> Arc<dyn PlatformInstaller> {
        Arc::new(NotifyOnlyInstaller)
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;
    use crate::updates::checker::test_support::{manifest, StaticFetcher};
    use crate::updates::checker::{CheckError, ReleaseEndpoints};
    use crate::updates::verify::fixtures;
    use serde_json::json;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
    use uplink_collectors::service::MemorySettingsStore;
    use uplink_core::collector::{CollectorHealth, PrivilegeMode};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const KEY: &str = "windows-x86_64-nsis";

    fn clock() -> Arc<TestClock> {
        Arc::new(TestClock(AtomicI64::new(1_000_000)))
    }

    #[tokio::test]
    async fn a_failed_check_is_unknown_never_up_to_date() {
        for err in [
            CheckError::HttpStatus(404),
            CheckError::TimedOut,
            CheckError::TooLarge,
            CheckError::Malformed("x".into()),
            CheckError::Unreachable("x".into()),
            CheckError::TlsUnavailable,
        ] {
            let hub = UpdatesHub::load(deps(
                Err(err.clone()),
                notify_only(),
                UpdateSource::github(),
                clock(),
            ))
            .await;
            let status = hub.check_now().await;
            assert_eq!(status.latest, None, "{err}");
            assert_eq!(status.error, Some(err.to_string()));
            assert_eq!(status.checked_at_unix_ms, Some(1_000_000));
            assert_eq!(hub.latest_release(), None);
        }
    }

    #[tokio::test]
    async fn a_check_without_a_certificate_store_reports_the_fix_and_degrades_health() {
        let clients = HttpClients::with_builder(|_| Err("no roots".to_string()));
        let health = clients.health_collector(PrivilegeMode::Degraded);
        let mut deps = deps(
            Ok(Vec::new()),
            notify_only(),
            UpdateSource::github(),
            clock(),
        );
        let real = HttpManifestFetcher::with_clients(&deps.sources[0].source.endpoints, &clients);
        deps.sources[0].fetcher = Arc::new(real);
        let hub = UpdatesHub::load(deps).await;

        let status = hub.check_now().await;

        assert_eq!(status.latest, None);
        let error = status.error.expect("a check error");
        assert!(error.contains("system certificate store"), "{error}");
        assert!(error.contains("ca-certificates"), "{error}");
        assert!(matches!(
            health.health(),
            CollectorHealth::Unsupported { .. }
        ));
    }

    #[tokio::test]
    async fn a_failure_after_success_forgets_the_old_answer() {
        let fetcher = Arc::new(StaticFetcher::new(Ok(manifest("9.9.8", json!({})))));
        let mut deps = deps(
            Ok(Vec::new()),
            notify_only(),
            UpdateSource::github(),
            clock(),
        );
        deps.sources[0].fetcher = fetcher.clone();
        let hub = UpdatesHub::load(deps).await;
        let events = hub.subscribe();
        let status = hub.check_now().await;
        assert!(
            !status.latest.unwrap().update_available,
            "equal = up to date"
        );
        assert!(!status.install_supported);
        assert_eq!(status.current, "9.9.8");
        assert!(events.has_changed().unwrap(), "a check publishes a change");

        fetcher.set(Err(CheckError::HttpStatus(503)));
        let status = hub.check_now().await;
        assert_eq!(status.latest, None, "a stale up-to-date must not survive");
        assert!(status.error.unwrap().contains("503"));
    }

    #[tokio::test]
    async fn checks_run_at_startup_then_every_interval_only_when_enabled() {
        let clock = clock();
        let hub = UpdatesHub::load(deps(
            Ok(manifest("9.9.9", json!({}))),
            notify_only(),
            UpdateSource::github(),
            clock.clone(),
        ))
        .await;
        assert!(hub.tick_checks().await, "startup check");
        assert!(!hub.tick_checks().await);
        clock.advance(Duration::from_secs(12 * 3600 - 1));
        assert!(!hub.tick_checks().await);
        clock.advance(Duration::from_secs(1));
        assert!(hub.tick_checks().await);

        clock.advance(Duration::from_secs(13 * 3600));
        hub.set_settings(UpdateSettings {
            check_enabled: false,
            ..UpdateSettings::default()
        })
        .await
        .unwrap();
        assert!(!hub.tick_checks().await, "disabled checks never run");
        // A manual check still runs.
        assert_eq!(
            hub.check_now().await.checked_at_unix_ms,
            Some(hub.now_unix_ms())
        );
    }

    #[tokio::test]
    async fn the_interval_applies_to_the_next_tick_without_a_restart() {
        let clock = clock();
        let hub = UpdatesHub::load(deps(
            Ok(manifest("9.9.9", json!({}))),
            notify_only(),
            UpdateSource::github(),
            clock.clone(),
        ))
        .await;
        let every = |hours| UpdateSettings {
            check_interval_hours: hours,
            ..UpdateSettings::default()
        };
        hub.set_settings(every(24)).await.unwrap();
        assert!(hub.tick_checks().await, "startup check");
        clock.advance(Duration::from_secs(23 * 3600));
        assert!(!hub.tick_checks().await, "24 h defers a check at 23 h");

        hub.set_settings(every(1)).await.unwrap();
        assert!(hub.tick_checks().await, "shortening makes the check due");
        clock.advance(Duration::from_secs(3600 - 1));
        assert!(!hub.tick_checks().await);
        clock.advance(Duration::from_secs(1));
        assert!(hub.tick_checks().await, "1 h interval");

        hub.set_settings(every(24)).await.unwrap();
        clock.advance(Duration::from_secs(3600));
        assert!(!hub.tick_checks().await, "lengthening defers the check");
    }

    #[tokio::test]
    async fn run_performs_the_startup_check_and_stops_on_shutdown() {
        let hub = UpdatesHub::load(deps(
            Ok(manifest("9.9.9", json!({}))),
            notify_only(),
            UpdateSource::github(),
            clock(),
        ))
        .await;
        let mut status = hub.subscribe();
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(Arc::clone(&hub).run(Vec::new(), TICK_INTERVAL, shutdown.clone()));
        tokio::time::timeout(
            Duration::from_secs(5),
            status.wait_for(|s| s.latest.is_some()),
        )
        .await
        .unwrap()
        .unwrap();
        shutdown.cancel();
        task.await.unwrap();
        assert!(hub.status().latest.unwrap().update_available);
    }

    #[tokio::test]
    async fn settings_changes_persist_and_invalid_ones_are_refused() {
        let hub = UpdatesHub::load(deps(
            Ok(Vec::new()),
            notify_only(),
            UpdateSource::github(),
            clock(),
        ))
        .await;
        assert_eq!(hub.settings(), UpdateSettings::default());
        let mut bad = UpdateSettings::default();
        bad.allowed_hours.start_minute_of_day = 5000;
        assert_eq!(
            hub.set_settings(bad).await.unwrap_err().code,
            ErrorCode::BadRequest
        );
        let good = UpdateSettings {
            auto_update: true,
            ..UpdateSettings::default()
        };
        assert_eq!(hub.set_settings(good).await.unwrap(), good);
        assert_eq!(hub.settings(), good);
    }

    #[tokio::test]
    async fn notify_only_builds_refuse_to_install_with_a_clear_error() {
        let hub = UpdatesHub::load(deps(
            Ok(manifest("9.9.9", json!({}))),
            notify_only(),
            UpdateSource::github(),
            clock(),
        ))
        .await;
        hub.check_now().await;
        let err = hub.install("9.9.9").await.unwrap_err();
        assert_eq!(err.code, ErrorCode::Unimplemented);
        assert!(err.message.contains("not supported"), "{}", err.message);
        assert_eq!(hub.status().install, InstallState::Idle);
    }

    /// Records the package it was handed; stands in for a real platform installer.
    struct RecordingInstaller {
        dir: PathBuf,
        installed: Mutex<Vec<VerifiedPackage>>,
    }

    #[async_trait]
    impl PlatformInstaller for RecordingInstaller {
        fn manifest_key(&self) -> Option<&'static str> {
            Some(KEY)
        }

        fn staging_dir(&self) -> Result<PathBuf, InstallError> {
            Ok(self.dir.clone())
        }

        async fn install(&self, package: VerifiedPackage) -> Result<(), InstallError> {
            self.installed.lock().push(package);
            Ok(())
        }
    }

    async fn installing_hub(
        package_body: Vec<u8>,
    ) -> (
        MockServer,
        tempfile::TempDir,
        Arc<RecordingInstaller>,
        Arc<UpdatesHub>,
    ) {
        let server = MockServer::start().await;
        let source = UpdateSource {
            name: "test",
            endpoints: ReleaseEndpoints::custom(&server.uri()),
        };
        let version = semver::Version::parse("9.9.9").unwrap();
        let url = source.endpoints.asset_url(&version, fixtures::NAME);
        Mock::given(method("GET"))
            .and(path(format!(
                "/releases/v9.9.9/downloads/{}",
                fixtures::NAME
            )))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(package_body))
            .mount(&server)
            .await;
        let bytes = manifest(
            "9.9.9",
            json!({ KEY: {
                "url": url,
                "signature": fixtures::SIGNATURE,
                "sha256": crate::updates::verify::sha256_hex(fixtures::PACKAGE),
            }}),
        );
        let dir = tempfile::tempdir().unwrap();
        let installer = Arc::new(RecordingInstaller {
            dir: dir.path().to_path_buf(),
            installed: Mutex::new(Vec::new()),
        });
        let hub = UpdatesHub::load(deps(Ok(bytes), installer.clone(), source, clock())).await;
        (server, dir, installer, hub)
    }

    /// One hub over two hosts: the first serves the manifest that wins and a
    /// package that answers `first_package`; the second lists
    /// `second_version` with `second_sha` and serves the genuine package.
    struct TwoHosts {
        first: MockServer,
        second: MockServer,
        _dir: tempfile::TempDir,
        installer: Arc<RecordingInstaller>,
        hub: Arc<UpdatesHub>,
    }

    impl TwoHosts {
        async fn new(
            first_package: ResponseTemplate,
            second_version: &str,
            second_sha: &str,
        ) -> Self {
            let first = MockServer::start().await;
            let second = MockServer::start().await;
            let name = |version: &str| format!("arcane-uplink_{version}_windows_x86_64-setup.exe");
            let genuine_sha = crate::updates::verify::sha256_hex(fixtures::PACKAGE);
            let listings = [
                (&first, "first", "9.9.9", genuine_sha.as_str()),
                (&second, "second", second_version, second_sha),
            ];
            let sources: Vec<_> = listings
                .into_iter()
                .map(|(server, label, version, sha)| {
                    let source = UpdateSource {
                        name: label,
                        endpoints: ReleaseEndpoints::custom(&server.uri()),
                    };
                    let v = semver::Version::parse(version).unwrap();
                    let bytes = manifest(
                        version,
                        json!({ KEY: {
                            "url": source.endpoints.asset_url(&v, &name(version)),
                            "signature": fixtures::SIGNATURE,
                            "sha256": sha,
                        }}),
                    );
                    ManifestSource::new(source, Arc::new(StaticFetcher::new(Ok(bytes))))
                })
                .collect();
            Mock::given(method("GET"))
                .and(path(format!(
                    "/releases/v9.9.9/downloads/{}",
                    name("9.9.9")
                )))
                .respond_with(first_package)
                .mount(&first)
                .await;
            Mock::given(method("GET"))
                .and(path(format!(
                    "/releases/v{second_version}/downloads/{}",
                    name(second_version)
                )))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(fixtures::PACKAGE))
                .mount(&second)
                .await;
            let dir = tempfile::tempdir().unwrap();
            let installer = Arc::new(RecordingInstaller {
                dir: dir.path().to_path_buf(),
                installed: Mutex::new(Vec::new()),
            });
            let hub =
                UpdatesHub::load(deps_with_sources(sources, installer.clone(), clock())).await;
            Self {
                first,
                second,
                _dir: dir,
                installer,
                hub,
            }
        }

        async fn install(&self) -> InstallState {
            let status = self.hub.check_now().await;
            assert_eq!(status.latest.unwrap().version, "9.9.9");
            self.hub.install("9.9.9").await.unwrap();
            settled(&self.hub).await
        }

        async fn package_requests(server: &MockServer) -> usize {
            server.received_requests().await.unwrap().len()
        }
    }

    #[tokio::test]
    async fn an_unreachable_host_falls_back_to_the_same_package_elsewhere() {
        let sha = crate::updates::verify::sha256_hex(fixtures::PACKAGE);
        for failing in [ResponseTemplate::new(503), ResponseTemplate::new(404)] {
            let hosts = TwoHosts::new(failing, "9.9.9", &sha).await;
            assert_eq!(
                hosts.install().await,
                InstallState::Installing {
                    version: "9.9.9".into()
                }
            );
            assert_eq!(hosts.installer.installed.lock().len(), 1);
            assert_eq!(TwoHosts::package_requests(&hosts.first).await, 1);
            assert_eq!(TwoHosts::package_requests(&hosts.second).await, 1);
        }
    }

    #[tokio::test]
    async fn a_different_sha256_or_version_never_falls_back() {
        let sha = crate::updates::verify::sha256_hex(fixtures::PACKAGE);
        for (version, other_sha) in [("9.9.9", "00".repeat(32)), ("9.9.10", sha.clone())] {
            let hosts = TwoHosts::new(ResponseTemplate::new(503), version, &other_sha).await;
            let InstallState::Failed { reason, .. } = hosts.install().await else {
                panic!("a mismatching alternate must not install");
            };
            assert!(reason.contains("503"), "{reason}");
            assert_eq!(
                TwoHosts::package_requests(&hosts.second).await,
                0,
                "{version}"
            );
            assert!(hosts.installer.installed.lock().is_empty());
        }
    }

    #[tokio::test]
    async fn a_verification_failure_never_falls_back() {
        let sha = crate::updates::verify::sha256_hex(fixtures::PACKAGE);
        let mut tampered = fixtures::PACKAGE.to_vec();
        tampered[3] ^= 0x20;
        let hosts = TwoHosts::new(
            ResponseTemplate::new(200).set_body_bytes(tampered),
            "9.9.9",
            &sha,
        )
        .await;
        let InstallState::Failed { reason, .. } = hosts.install().await else {
            panic!("a tampered package must fail");
        };
        assert!(reason.contains("sha256"), "{reason}");
        assert_eq!(TwoHosts::package_requests(&hosts.second).await, 0);
        assert!(hosts.installer.installed.lock().is_empty());
    }

    async fn settled(hub: &UpdatesHub) -> InstallState {
        let mut rx = hub.subscribe();
        let state = tokio::time::timeout(
            Duration::from_secs(10),
            rx.wait_for(|s| {
                matches!(
                    s.install,
                    InstallState::Installing { .. } | InstallState::Failed { .. }
                )
            }),
        )
        .await
        .unwrap()
        .unwrap()
        .install
        .clone();
        state
    }

    #[tokio::test]
    async fn a_verified_package_reaches_the_platform_installer() {
        let (_server, _dir, installer, hub) = installing_hub(fixtures::PACKAGE.to_vec()).await;
        assert!(hub.check_now().await.install_supported);
        let started = hub.install("9.9.9").await.unwrap();
        assert_eq!(
            started.install,
            InstallState::Downloading {
                version: "9.9.9".into()
            }
        );
        assert_eq!(
            settled(&hub).await,
            InstallState::Installing {
                version: "9.9.9".into()
            }
        );
        let installed = installer.installed.lock().clone();
        assert_eq!(installed.len(), 1);
        assert_eq!(installed[0].file_name(), fixtures::NAME);
        assert_eq!(
            std::fs::read(installed[0].path()).unwrap(),
            fixtures::PACKAGE
        );
        // A second install while one is running is refused.
        assert_eq!(
            hub.install("9.9.9").await.unwrap_err().code,
            ErrorCode::BadRequest
        );
    }

    #[tokio::test]
    async fn a_tampered_package_never_reaches_the_installer() {
        let mut tampered = fixtures::PACKAGE.to_vec();
        tampered[3] ^= 0x20;
        let (_server, dir, installer, hub) = installing_hub(tampered).await;
        hub.check_now().await;
        hub.install("9.9.9").await.unwrap();
        let InstallState::Failed { version, reason } = settled(&hub).await else {
            panic!("tampered package must fail");
        };
        assert_eq!(version, "9.9.9");
        assert!(reason.contains("sha256"), "{reason}");
        assert!(installer.installed.lock().is_empty());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    /// Ends every install with `result`; `prepare` fails first when told to.
    struct FailingInstaller {
        dir: tempfile::TempDir,
        prepare: Result<(), InstallError>,
        install: InstallError,
    }

    #[async_trait]
    impl PlatformInstaller for FailingInstaller {
        fn manifest_key(&self) -> Option<&'static str> {
            Some(KEY)
        }

        fn staging_dir(&self) -> Result<PathBuf, InstallError> {
            Ok(self.dir.path().to_path_buf())
        }

        async fn prepare(&self, _package: &VerifiedPackage) -> Result<(), InstallError> {
            self.prepare.clone()
        }

        async fn install(&self, _package: VerifiedPackage) -> Result<(), InstallError> {
            Err(self.install.clone())
        }
    }

    /// `installing_hub` with another installer and store.
    async fn hub_running(
        server: &MockServer,
        installer: Arc<dyn PlatformInstaller>,
        store: Arc<dyn SettingsStore>,
        current: &str,
    ) -> Arc<UpdatesHub> {
        let source = UpdateSource {
            name: "test",
            endpoints: ReleaseEndpoints::custom(&server.uri()),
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
        let mut deps = deps(Ok(bytes), installer, source, clock());
        deps.settings = store;
        deps.current = semver::Version::parse(current).unwrap();
        let hub = UpdatesHub::load(deps).await;
        hub.check_now().await;
        hub
    }

    async fn failed(hub: &UpdatesHub) -> UpdateStatus {
        let mut rx = hub.subscribe();
        let failed = rx.wait_for(|s| matches!(s.install, InstallState::Failed { .. }));
        let status = tokio::time::timeout(Duration::from_secs(10), failed)
            .await
            .unwrap()
            .unwrap()
            .clone();
        status
    }

    #[tokio::test]
    async fn each_failure_reports_its_kind_and_only_a_launch_leaves_an_outcome() {
        let (server, ..) = installing_hub(fixtures::PACKAGE.to_vec()).await;
        let error = || InstallError::Failed("x".into());
        for (prepare, install, kind, launched) in [
            (Err(error()), error(), InstallFailure::NotReady, false),
            (Ok(()), error(), InstallFailure::Installer, true),
            (
                Ok(()),
                InstallError::NotAllowed("polkit".into()),
                InstallFailure::NotAllowed,
                true,
            ),
        ] {
            let store: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
            let installer = Arc::new(FailingInstaller {
                dir: tempfile::tempdir().unwrap(),
                prepare,
                install,
            });
            let hub = hub_running(&server, installer, store, "9.9.8").await;
            hub.install("9.9.9").await.unwrap();
            let status = failed(&hub).await;
            assert_eq!(status.install_failure, kind);
            assert_eq!(status.last_install.is_some(), launched, "{kind:?}");
            assert_eq!(hub.allows_unattended("9.9.9"), !launched, "{kind:?}");
        }
    }

    #[tokio::test]
    async fn the_next_start_reports_whether_the_version_changed() {
        let (server, dir, installer, _) = installing_hub(fixtures::PACKAGE.to_vec()).await;
        let store: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        let hub = hub_running(&server, installer.clone(), store.clone(), "9.9.8").await;
        hub.install("9.9.9").await.unwrap();
        assert!(matches!(
            settled(&hub).await,
            InstallState::Installing { .. }
        ));
        assert_eq!(hub.status().last_install, None, "not known yet");

        let same = hub_running(&server, installer.clone(), store.clone(), "9.9.8").await;
        let status = same.status();
        assert!(!status.last_install.unwrap().succeeded);
        assert_eq!(status.install_failure, InstallFailure::NotInstalled);
        assert!(matches!(status.install, InstallState::Failed { .. }));

        let updated = hub_running(&server, installer, store, "9.9.9").await;
        let outcome = updated.status().last_install.unwrap();
        assert!(outcome.succeeded);
        assert_eq!(outcome.from_version, "9.9.8");
        assert_eq!(updated.status().install, InstallState::Idle);
        drop(dir);
    }

    /// An installer that outlives the agent and ends when the test says so.
    struct OutlivingInstaller {
        dir: tempfile::TempDir,
        end: Mutex<Option<Result<(), InstallError>>>,
        overdue_after: Duration,
        launches: AtomicUsize,
    }

    impl OutlivingInstaller {
        fn running(overdue_after: Duration) -> Arc<Self> {
            Arc::new(Self {
                dir: tempfile::tempdir().unwrap(),
                end: Mutex::new(None),
                overdue_after,
                launches: AtomicUsize::new(0),
            })
        }

        fn end(&self, result: Result<(), InstallError>) {
            *self.end.lock() = Some(result);
        }
    }

    #[async_trait]
    impl PlatformInstaller for OutlivingInstaller {
        fn manifest_key(&self) -> Option<&'static str> {
            Some(KEY)
        }

        fn staging_dir(&self) -> Result<PathBuf, InstallError> {
            Ok(self.dir.path().to_path_buf())
        }

        async fn install(&self, _package: VerifiedPackage) -> Result<(), InstallError> {
            self.launches.fetch_add(1, Ordering::SeqCst);
            *self.end.lock() = None;
            self.wait_end().await
        }

        async fn ended(&self) -> Option<Result<(), InstallError>> {
            self.end.lock().clone()
        }

        fn overdue_after(&self) -> Option<Duration> {
            Some(self.overdue_after)
        }
    }

    async fn reached(hub: &UpdatesHub, reached: impl FnMut(&UpdateStatus) -> bool) -> UpdateStatus {
        let mut rx = hub.subscribe();
        let status = tokio::time::timeout(Duration::from_secs(10), rx.wait_for(reached))
            .await
            .unwrap()
            .unwrap()
            .clone();
        status
    }

    fn installing() -> InstallState {
        InstallState::Installing {
            version: "9.9.9".into(),
        }
    }

    async fn assert_refused_while_running(hub: &Arc<UpdatesHub>) {
        let err = hub.install("9.9.9").await.unwrap_err();
        assert!(err.message.contains("already"), "{}", err.message);
    }

    #[tokio::test]
    async fn an_installer_past_the_limit_is_still_running_not_failed() {
        let (server, ..) = installing_hub(fixtures::PACKAGE.to_vec()).await;
        let installer = OutlivingInstaller::running(Duration::from_millis(50));
        installer.end(Ok(()));
        let store: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        let hub = hub_running(&server, installer.clone(), store, "9.9.8").await;
        hub.install("9.9.9").await.unwrap();

        let status = reached(&hub, |s| s.install_overdue).await;
        assert_eq!(status.install, installing());
        assert_eq!(status.last_install, None, "the end is not known");
        assert_refused_while_running(&hub).await;
        hub.check_now().await;
        assert_eq!(hub.status().install, installing());

        installer.end(Err(InstallError::Failed("exit-code".into())));
        let status = failed(&hub).await;
        assert!(!status.install_overdue);
        assert_eq!(status.install_failure, InstallFailure::Installer);
        assert!(!status.last_install.unwrap().succeeded);
        hub.install("9.9.9").await.unwrap();
        reached(&hub, |s| s.install_overdue).await;
        assert_eq!(installer.launches.load(Ordering::SeqCst), 2, "retried");
    }

    #[tokio::test]
    async fn a_restarted_agent_follows_the_running_installer_to_its_real_end() {
        let (server, ..) = installing_hub(fixtures::PACKAGE.to_vec()).await;
        let old = semver::Version::new(9, 9, 8);
        for end in [Ok(()), Err(InstallError::Failed("exit-code".into()))] {
            let store: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
            let log = LaunchLog::load(store.clone(), &old, 1, Some(Ok(()))).await;
            log.start(&semver::Version::new(9, 9, 9), &old, 2)
                .await
                .unwrap();
            // The clock of the hub is far past this limit already.
            let installer = OutlivingInstaller::running(Duration::from_millis(100));
            let hub = hub_running(&server, installer.clone(), store.clone(), "9.9.8").await;
            let status = reached(&hub, |s| s.install_overdue).await;
            assert_eq!(status.install, installing());
            assert_eq!(status.last_install, None);
            assert_refused_while_running(&hub).await;
            assert_eq!(installer.launches.load(Ordering::SeqCst), 0);

            installer.end(end.clone());
            let status = reached(&hub, |s| !s.install_overdue).await;
            if end.is_ok() {
                assert_eq!(status.install, installing(), "until the restart");
                let updated = hub_running(&server, installer, store, "9.9.9").await;
                assert!(updated.status().last_install.unwrap().succeeded);
            } else {
                let status = failed(&hub).await;
                assert_eq!(status.install_failure, InstallFailure::Installer);
                assert!(!status.last_install.unwrap().succeeded);
            }
        }
    }

    /// The new version starts while the installer that brought it still works.
    #[tokio::test]
    async fn nothing_is_installed_while_an_unknown_installer_runs() {
        let (server, ..) = installing_hub(fixtures::PACKAGE.to_vec()).await;
        let installer = OutlivingInstaller::running(Duration::from_secs(60));
        let store: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        let hub = hub_running(&server, installer.clone(), store, "9.9.8").await;
        assert_eq!(hub.status().install, InstallState::Idle);
        assert_refused_while_running(&hub).await;
        assert_eq!(std::fs::read_dir(installer.dir.path()).unwrap().count(), 0);
        installer.end(Ok(()));
        hub.install("9.9.9").await.unwrap();
    }

    #[tokio::test]
    async fn a_newer_release_clears_the_failure_of_the_one_before() {
        let store: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        let old = semver::Version::new(9, 9, 8);
        let log = LaunchLog::load(store.clone(), &old, 1, Some(Ok(()))).await;
        let target = semver::Version::new(9, 9, 9);
        log.start(&target, &old, 2).await.unwrap();
        for (latest, cleared) in [("9.9.9", false), ("9.9.10", true)] {
            let mut deps = deps(
                Ok(manifest(latest, json!({}))),
                notify_only(),
                UpdateSource::github(),
                clock(),
            );
            deps.settings = store.clone();
            let status = UpdatesHub::load(deps).await.check_now().await;
            assert_eq!(status.install == InstallState::Idle, cleared, "{latest}");
        }
    }

    /// Never saves anything.
    struct ReadOnlyStore;

    #[async_trait]
    impl SettingsStore for ReadOnlyStore {
        async fn load(
            &self,
            _key: &str,
        ) -> Result<Option<Vec<u8>>, uplink_collectors::error::PersistError> {
            Ok(None)
        }

        async fn save(
            &self,
            _key: &str,
            _value: Vec<u8>,
        ) -> Result<(), uplink_collectors::error::PersistError> {
            Err(uplink_collectors::error::PersistError("disk full".into()))
        }
    }

    #[tokio::test]
    async fn the_installer_never_starts_when_the_launch_cannot_be_saved() {
        let (server, dir, installer, _) = installing_hub(fixtures::PACKAGE.to_vec()).await;
        let store: Arc<dyn SettingsStore> = Arc::new(ReadOnlyStore);
        let hub = hub_running(&server, installer.clone(), store, "9.9.8").await;
        hub.install("9.9.9").await.unwrap();
        let status = failed(&hub).await;
        assert_eq!(status.install_failure, InstallFailure::Storage);
        assert!(installer.installed.lock().is_empty());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn install_requests_must_name_the_latest_newer_release() {
        let (_server, _dir, _installer, hub) = installing_hub(fixtures::PACKAGE.to_vec()).await;
        assert_eq!(
            hub.install("9.9.9").await.unwrap_err().code,
            ErrorCode::BadRequest,
            "nothing known before a check"
        );
        hub.check_now().await;
        for wrong in ["9.9.7", "10.0.0", "garbage"] {
            assert_eq!(
                hub.install(wrong).await.unwrap_err().code,
                ErrorCode::BadRequest,
                "{wrong}"
            );
        }
        assert_eq!(hub.status().install, InstallState::Idle);
    }
}
