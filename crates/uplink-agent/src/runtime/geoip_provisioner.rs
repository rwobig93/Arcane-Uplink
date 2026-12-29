//! [`GeoIpProvisioner`]: keeps the DB-IP Lite City and ASN databases in the
//! agent's geoip directory current and swaps them into enrichment without a
//! restart.
//!
//! At startup and on every [`CHECK_INTERVAL`] tick, a database that is
//! missing, unreadable or older than [`STALE_AFTER`] is downloaded, verified
//! and installed by `uplink_enrich::Updater`. Unattended checks follow the
//! `enabled` flag; [`GeoIpProvisioner::refresh_now`] downloads whatever the
//! flag says. The state is published on a watch channel that the network
//! pillar stamps onto its capabilities.
//!
//! [`GeoIpControlService`] is the `agent` pillar's handle on it: it persists
//! the flag under `settings_key("agent", "geoip")` so it survives a restart.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::sync::{watch, Notify};
use tokio_util::sync::CancellationToken;
use uplink_collectors::service::{settings_key, SettingsStore};
use uplink_core::collector::CollectorHealth;
use uplink_core::net_guard::GuardPolicy;
use uplink_enrich::updater::{
    dbip_release_months, needs_refresh, DbIpEdition, Download, DownloadRequest, UpdaterError,
};
use uplink_enrich::Updater;
use uplink_proto::agent::{GeoIpView, PILLAR};
use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::network::GeoIpStatus;

use super::enrich::{EnrichmentAdapter, GeoIpState};
use crate::agent_pillar::GeoIpControl;
use crate::events::service_health::HealthSource;
use crate::http_clients::{
    save_body, FetchError, HttpClients, RedirectingClient, SaveError, TLS_FIX,
};

/// Age after which a database is downloaded again. DB-IP publishes monthly.
pub const STALE_AFTER: Duration = Duration::from_secs(35 * 24 * 60 * 60);

/// A manual refresh keeps a database younger than this. Any interactive user
/// may ask for a refresh, so this bounds how often they can make the agent
/// download the databases to once per window, however often they ask.
pub const MANUAL_REFRESH_MIN_AGE: Duration = Duration::from_secs(10 * 60);

/// How often the database ages are checked. Only a stale database causes a
/// download, so this also paces retries after a failure.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

/// Component name of the database updates in health events.
pub const HEALTH_COMPONENT: &str = "agent.geoip";

/// Consecutive failed scheduled checks after which updates count as failing.
const FAILING_ATTEMPTS: u32 = 2;

/// Failing for this long counts as failing whatever the attempt count.
const FAILING_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const READ_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_REDIRECTS: u8 = 5;

/// [`Download`] over the agent's shared HTTPS clients, built per download, so a missing
/// certificate store fails the download instead of agent startup.
struct AgentDownload {
    client: RedirectingClient,
}

impl AgentDownload {
    fn new(clients: &HttpClients) -> Self {
        let policy = GuardPolicy::strict()
            .with_max_redirects(MAX_REDIRECTS)
            .with_timeout(CONNECT_TIMEOUT);
        let client = clients.redirecting(policy, |builder| {
            builder
                .connect_timeout(CONNECT_TIMEOUT)
                .read_timeout(READ_TIMEOUT)
                .https_only(true)
                .user_agent(concat!("arcane-uplink-agent/", env!("CARGO_PKG_VERSION")))
        });
        Self { client }
    }
}

#[async_trait]
impl Download for AgentDownload {
    async fn download_to(
        &self,
        request: DownloadRequest<'_>,
        dest: &Path,
        max_bytes: u64,
    ) -> Result<(), UpdaterError> {
        if request.basic_auth.is_some() {
            return Err(UpdaterError::Unavailable(
                "downloads with a sign-in are not supported".into(),
            ));
        }
        let http = |source| UpdaterError::Http {
            url: request.url.to_string(),
            source,
        };
        let response = self
            .client
            .get(request.url)
            .await
            .map_err(|err| match err {
                FetchError::Tls(err) => UpdaterError::Unavailable(format!("{err}. {TLS_FIX}")),
                FetchError::Transport(source) => http(source),
                other => UpdaterError::Unavailable(other.to_string()),
            })?;
        let status = response.status();
        if !status.is_success() {
            return Err(UpdaterError::HttpStatus {
                url: request.url.to_string(),
                status: status.as_u16(),
            });
        }
        save_body(response, dest, max_bytes)
            .await
            .map_err(|err| match err {
                SaveError::Transport(source) => http(source),
                SaveError::TooLarge => UpdaterError::TooLarge { limit: max_bytes },
                SaveError::Io(source) => UpdaterError::Io {
                    path: dest.to_path_buf(),
                    source,
                },
            })
    }
}

/// The current run of failed update checks; a successful check ends it.
#[derive(Debug, Default)]
struct FailureRun {
    since: Option<Instant>,
    scheduled_attempts: u32,
}

impl FailureRun {
    /// A manual refresh that fails starts the run but does not count as an
    /// attempt: only the schedule decides whether updates keep failing.
    fn failed(&mut self, now: Instant, scheduled: bool) {
        self.since.get_or_insert(now);
        if scheduled {
            self.scheduled_attempts += 1;
        }
    }

    fn cleared(&mut self) {
        *self = Self::default();
    }

    fn persistent(&self, now: Instant) -> bool {
        self.scheduled_attempts >= FAILING_ATTEMPTS
            || self
                .since
                .is_some_and(|since| now.saturating_duration_since(since) >= FAILING_AFTER)
    }
}

pub struct GeoIpProvisioner {
    dir: PathBuf,
    updater: Updater,
    adapter: Arc<EnrichmentAdapter>,
    status: watch::Sender<GeoIpStatus>,
    enabled: AtomicBool,
    /// Set by [`Self::refresh_now`] for the run loop's next pass.
    forced: AtomicBool,
    wake: Notify,
    /// Serializes checks so a manual refresh never races a scheduled one.
    running: tokio::sync::Mutex<()>,
    failures: Mutex<FailureRun>,
}

impl GeoIpProvisioner {
    /// Installs into `dir` and reloads `adapter` after each install. With
    /// `enabled` false nothing is downloaded unless asked for.
    pub fn new(
        dir: PathBuf,
        adapter: Arc<EnrichmentAdapter>,
        downloader: Arc<dyn Download>,
        enabled: bool,
    ) -> Arc<Self> {
        let (status, _) = watch::channel(adapter.status().into());
        Arc::new(Self {
            dir,
            updater: Updater::with_downloader(downloader),
            adapter,
            status,
            enabled: AtomicBool::new(enabled),
            forced: AtomicBool::new(false),
            wake: Notify::new(),
            running: tokio::sync::Mutex::new(()),
            failures: Mutex::new(FailureRun::default()),
        })
    }

    /// Downloads over HTTPS from DB-IP with the agent's shared client
    /// conventions.
    pub fn production(
        dir: PathBuf,
        adapter: Arc<EnrichmentAdapter>,
        clients: &HttpClients,
        enabled: bool,
    ) -> Arc<Self> {
        Self::new(dir, adapter, Arc::new(AgentDownload::new(clients)), enabled)
    }

    /// The database state, updated as downloads start and finish.
    pub fn status(&self) -> watch::Receiver<GeoIpStatus> {
        self.status.subscribe()
    }

    /// Whether unattended downloads run.
    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    /// Turns unattended downloads on or off. Turning them on checks the
    /// databases right away.
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::SeqCst);
        if enabled {
            self.wake.notify_one();
        }
    }

    /// Asks the run loop to download the databases now, whether or not
    /// unattended downloads are enabled, and reports `Updating` at once. A
    /// database installed less than [`MANUAL_REFRESH_MIN_AGE`] ago is kept.
    pub fn refresh_now(&self) {
        self.forced.store(true, Ordering::SeqCst);
        self.publish(GeoIpStatus::Updating);
        self.wake.notify_one();
    }

    /// Downloads the databases now, as [`Self::refresh_now`] does, and waits
    /// for the result.
    pub async fn refresh(&self) -> GeoIpStatus {
        self.check(true).await
    }

    /// Downloads missing or stale databases when unattended downloads are
    /// enabled; `None` when they are not.
    pub async fn check_if_enabled(&self) -> Option<GeoIpStatus> {
        if self.enabled() {
            Some(self.check(false).await)
        } else {
            None
        }
    }

    /// Checks at startup, then on every [`CHECK_INTERVAL`] tick and whenever
    /// woken by [`Self::refresh_now`] or [`Self::set_enabled`], until
    /// `shutdown`. A download in flight is abandoned on shutdown; its temp
    /// files are removed and the installed databases stay as they were.
    pub async fn run(self: Arc<Self>, shutdown: CancellationToken) {
        tokio::select! {
            _ = shutdown.cancelled() => return,
            _ = self.check_if_enabled() => {}
        }
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => return,
                _ = self.wake.notified() => {}
                _ = tokio::time::sleep(CHECK_INTERVAL) => {}
            }
            let forced = self.forced.swap(false, Ordering::SeqCst);
            if !forced && !self.enabled() {
                continue;
            }
            tokio::select! {
                _ = shutdown.cancelled() => return,
                _ = self.check(forced) => {}
            }
        }
    }

    /// Downloads every database that is due, reloads enrichment after any
    /// install and publishes the outcome. A failure keeps the installed
    /// database and reports `UpdateFailed`. `force` makes every database
    /// older than [`MANUAL_REFRESH_MIN_AGE`] due; an unreadable one is
    /// always due.
    async fn check(&self, force: bool) -> GeoIpStatus {
        let _running = self.running.lock().await;
        self.remove_superseded().await;
        let unreadable = self.adapter.status() == GeoIpState::Unreadable;
        let max_age = if force {
            MANUAL_REFRESH_MIN_AGE
        } else {
            STALE_AFTER
        };
        let due: Vec<DbIpEdition> = DbIpEdition::ALL
            .into_iter()
            .filter(|edition| {
                unreadable
                    || self
                        .adapter
                        .database_in_use(*edition)
                        .is_none_or(|path| needs_refresh(&path, max_age))
            })
            .collect();
        if due.is_empty() {
            self.failures.lock().cleared();
            let status = GeoIpStatus::from(self.adapter.status());
            self.publish(status.clone());
            return status;
        }

        self.publish(GeoIpStatus::Updating);
        let months = dbip_release_months(time::OffsetDateTime::now_utc().date());
        let mut failure = None;
        let mut installed = false;
        for edition in due {
            match self.fetch(edition, &months).await {
                Ok(()) => {
                    tracing::info!(?edition, dir = %self.dir.display(), "geoip database installed");
                    installed = true;
                }
                Err(err) => {
                    tracing::warn!(?edition, %err, "geoip database download failed; keeping the installed one");
                    failure.get_or_insert_with(|| format!("{edition:?} database: {err}"));
                }
            }
        }
        let state = if installed {
            self.reload().await
        } else {
            self.adapter.status()
        };
        let status = match failure {
            Some(reason) => {
                self.failures.lock().failed(Instant::now(), !force);
                GeoIpStatus::UpdateFailed(reason)
            }
            None => {
                self.failures.lock().cleared();
                state.into()
            }
        };
        self.publish(status.clone());
        status
    }

    /// Installs the current month's release, or the previous month's while
    /// the current one is not published, as a new version beside the one in
    /// use; the reload that follows swaps it in and removes the old one.
    async fn fetch(&self, edition: DbIpEdition, months: &[String]) -> Result<(), UpdaterError> {
        let mut result = Ok(());
        for month in months {
            result = self
                .updater
                .update_dbip(edition, month, &self.dir)
                .await
                .map(drop);
            if !result.as_ref().is_err_and(UpdaterError::is_not_found) {
                break;
            }
        }
        result
    }

    async fn reload(&self) -> GeoIpState {
        let adapter = Arc::clone(&self.adapter);
        tokio::task::spawn_blocking(move || adapter.reload())
            .await
            .unwrap_or(GeoIpState::Unreadable)
    }

    /// Retries removing versions a reload could not delete because a lookup
    /// still had them mapped.
    async fn remove_superseded(&self) {
        let adapter = Arc::clone(&self.adapter);
        if let Err(err) = tokio::task::spawn_blocking(move || adapter.remove_superseded()).await {
            tracing::warn!(%err, "removing old geoip database files failed");
        }
    }

    fn publish(&self, status: GeoIpStatus) {
        self.status.send_if_modified(|current| {
            let changed = *current != status;
            *current = status;
            changed
        });
    }

    fn view(&self, status: GeoIpStatus) -> GeoIpView {
        GeoIpView {
            download_enabled: self.enabled(),
            status,
        }
    }

    fn health_at(&self, now: Instant) -> CollectorHealth {
        if self.failures.lock().persistent(now) {
            CollectorHealth::Degraded {
                reason: "update failed".to_owned(),
            }
        } else {
            CollectorHealth::Healthy
        }
    }
}

/// Degraded once updates keep failing; a single failed check is retried on
/// the next tick and is not reported.
impl HealthSource for GeoIpProvisioner {
    fn readings(&self) -> Vec<(String, CollectorHealth)> {
        vec![(HEALTH_COMPONENT.to_owned(), self.health_at(Instant::now()))]
    }
}

/// The persisted download setting. Absent, downloads are on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct GeoIpSettings {
    download_enabled: bool,
}

impl Default for GeoIpSettings {
    fn default() -> Self {
        Self {
            download_enabled: true,
        }
    }
}

/// [`GeoIpControl`] over a [`GeoIpProvisioner`], persisting the download
/// setting in the agent's settings store.
pub struct GeoIpControlService {
    provisioner: Arc<GeoIpProvisioner>,
    store: Arc<dyn SettingsStore>,
    /// Keeps the stored and the applied setting in step when two changes
    /// arrive together.
    writing: tokio::sync::Mutex<()>,
}

impl GeoIpControlService {
    pub const NAME: &'static str = "geoip";

    fn key() -> String {
        settings_key(PILLAR, Self::NAME)
    }

    pub fn new(provisioner: Arc<GeoIpProvisioner>, store: Arc<dyn SettingsStore>) -> Arc<Self> {
        Arc::new(Self {
            provisioner,
            store,
            writing: tokio::sync::Mutex::new(()),
        })
    }

    /// The download setting to start the provisioner with: the stored one,
    /// unless the host turned unattended downloads off (`host_allows`
    /// false), which a stored value never overrides. An unreadable stored
    /// value reads as on.
    pub async fn startup_download(store: &Arc<dyn SettingsStore>, host_allows: bool) -> bool {
        let stored: GeoIpSettings =
            store
                .load_or_default(&Self::key())
                .await
                .unwrap_or_else(|err| {
                    tracing::warn!(%err, "geoip settings unreadable; downloads stay on");
                    GeoIpSettings::default()
                });
        host_allows && stored.download_enabled
    }
}

#[async_trait]
impl GeoIpControl for GeoIpControlService {
    fn view(&self) -> Result<GeoIpView, RemoteError> {
        let status = self.provisioner.status.borrow().clone();
        Ok(self.provisioner.view(status))
    }

    async fn set_download(&self, enabled: bool) -> Result<GeoIpView, RemoteError> {
        let _writing = self.writing.lock().await;
        let settings = GeoIpSettings {
            download_enabled: enabled,
        };
        self.store
            .save_typed(&Self::key(), &settings)
            .await
            .map_err(|err| RemoteError::new(ErrorCode::Internal, err.to_string()))?;
        self.provisioner.set_enabled(enabled);
        self.view()
    }

    fn refresh(&self) -> Result<GeoIpView, RemoteError> {
        self.provisioner.refresh_now();
        // The run loop may already have moved past `Updating`; the reply
        // states what was started, and the capabilities carry what follows.
        Ok(self.provisioner.view(GeoIpStatus::Updating))
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::IpAddr;
    use std::time::SystemTime;

    use parking_lot::Mutex;
    use uplink_collectors::service::Enricher;

    use super::*;
    use crate::runtime::enrich::{ASN_DB, CITY_DB};
    use crate::test_proxy::{Names, RecordingProxy};
    use uplink_core::net_guard::ProxyRouter;

    #[derive(Clone, Copy)]
    enum Serve {
        Databases,
        Status(u16),
        Garbage,
        /// The current month answers 404; earlier months are served.
        CurrentMonthMissing,
    }

    struct FakeDownload {
        serve: Serve,
        urls: Mutex<Vec<String>>,
    }

    impl FakeDownload {
        fn new(serve: Serve) -> Arc<Self> {
            Arc::new(Self {
                serve,
                urls: Mutex::new(Vec::new()),
            })
        }

        fn urls(&self) -> Vec<String> {
            self.urls.lock().clone()
        }
    }

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(fixtures_dir().join(name)).unwrap()
    }

    fn fixtures_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../uplink-enrich/tests/fixtures")
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    fn current_month() -> String {
        let [current, _] = dbip_release_months(time::OffsetDateTime::now_utc().date());
        current
    }

    #[async_trait]
    impl Download for FakeDownload {
        async fn download_to(
            &self,
            request: DownloadRequest<'_>,
            dest: &Path,
            _max_bytes: u64,
        ) -> Result<(), UpdaterError> {
            let url = request.url.to_string();
            self.urls.lock().push(url.clone());
            let not_found = || UpdaterError::HttpStatus {
                url: url.clone(),
                status: 404,
            };
            let body = match self.serve {
                Serve::Status(status) => {
                    return Err(UpdaterError::HttpStatus { url, status });
                }
                Serve::Garbage => gzip(&[0x42; 4096]),
                Serve::CurrentMonthMissing if url.contains(&current_month()) => {
                    return Err(not_found());
                }
                Serve::Databases | Serve::CurrentMonthMissing if url.contains("-city-") => {
                    gzip(&fixture("GeoIP2-City-Test.mmdb"))
                }
                Serve::Databases | Serve::CurrentMonthMissing => {
                    gzip(&fixture("GeoLite2-ASN-Test.mmdb"))
                }
            };
            std::fs::write(dest, body).map_err(|source| UpdaterError::Io {
                path: dest.to_path_buf(),
                source,
            })
        }
    }

    struct Setup {
        dir: tempfile::TempDir,
        adapter: Arc<EnrichmentAdapter>,
        fake: Arc<FakeDownload>,
        provisioner: Arc<GeoIpProvisioner>,
    }

    /// `installed` databases are copied in before enrichment opens; `age`
    /// backdates them.
    fn setup(serve: Serve, enabled: bool, installed: &[(&str, Duration)]) -> Setup {
        let dir = tempfile::tempdir().unwrap();
        for (name, age) in installed {
            let fixture_name = if *name == CITY_DB {
                "GeoIP2-City-Test.mmdb"
            } else {
                "GeoLite2-ASN-Test.mmdb"
            };
            let path = dir.path().join(name);
            std::fs::copy(fixtures_dir().join(fixture_name), &path).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(SystemTime::now() - *age)
                .unwrap();
        }
        let adapter = Arc::new(EnrichmentAdapter::open_with_rdns(dir.path(), None));
        let fake = FakeDownload::new(serve);
        let provisioner = GeoIpProvisioner::new(
            dir.path().to_path_buf(),
            Arc::clone(&adapter),
            fake.clone(),
            enabled,
        );
        Setup {
            dir,
            adapter,
            fake,
            provisioner,
        }
    }

    const FRESH: Duration = Duration::from_secs(60);
    const HOUR_OLD: Duration = Duration::from_secs(60 * 60);
    const STALE: Duration = Duration::from_secs(40 * 24 * 60 * 60);
    const SWEDEN: [u8; 4] = [89, 160, 20, 112];

    fn both_present(status: &GeoIpStatus) -> bool {
        matches!(
            status,
            GeoIpStatus::Present {
                city_present: true,
                asn_present: true,
                ..
            }
        )
    }

    fn stray_files(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with('.'))
            .collect()
    }

    fn database_files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| !name.starts_with('.'))
            .collect();
        names.sort();
        names
    }

    #[tokio::test]
    async fn fresh_databases_are_not_downloaded() {
        let s = setup(Serve::Databases, true, &[(CITY_DB, FRESH), (ASN_DB, FRESH)]);
        let status = s.provisioner.check_if_enabled().await.unwrap();
        assert!(s.fake.urls().is_empty());
        assert!(both_present(&status), "{status:?}");
    }

    #[tokio::test]
    async fn only_the_stale_database_is_downloaded() {
        let s = setup(Serve::Databases, true, &[(CITY_DB, FRESH), (ASN_DB, STALE)]);
        let status = s.provisioner.check_if_enabled().await.unwrap();
        let urls = s.fake.urls();
        assert_eq!(urls.len(), 1, "{urls:?}");
        assert!(urls[0].contains("dbip-asn-lite-"), "{urls:?}");
        let GeoIpStatus::Present { asn_age_secs, .. } = status else {
            panic!("expected present, got {status:?}");
        };
        assert!(asn_age_secs.unwrap() < 3_600);
    }

    #[tokio::test]
    async fn missing_databases_are_downloaded_and_a_previously_empty_ip_resolves() {
        let s = setup(Serve::Databases, true, &[]);
        let ip = [IpAddr::from(SWEDEN)];
        assert_eq!(s.adapter.enrich(&ip).await[0].country, None);
        assert_eq!(*s.provisioner.status().borrow(), GeoIpStatus::Missing);

        let status = s.provisioner.check_if_enabled().await.unwrap();

        assert_eq!(s.fake.urls().len(), 2);
        assert!(both_present(&status), "{status:?}");
        assert_eq!(*s.provisioner.status().borrow(), status);
        assert_eq!(
            s.adapter.enrich(&ip).await[0].country.as_deref(),
            Some("SE")
        );
        assert!(stray_files(s.dir.path()).is_empty());
    }

    #[tokio::test]
    async fn a_failed_download_keeps_the_old_database_and_reports_update_failed() {
        let s = setup(
            Serve::Status(500),
            true,
            &[(CITY_DB, STALE), (ASN_DB, STALE)],
        );
        let before = std::fs::read(s.dir.path().join(CITY_DB)).unwrap();

        let status = s.provisioner.check_if_enabled().await.unwrap();

        assert!(matches!(status, GeoIpStatus::UpdateFailed(ref reason) if reason.contains("500")));
        assert_eq!(std::fs::read(s.dir.path().join(CITY_DB)).unwrap(), before);
        let hop = &s.adapter.enrich(&[IpAddr::from(SWEDEN)]).await[0];
        assert_eq!(hop.country.as_deref(), Some("SE"));
    }

    #[tokio::test]
    async fn a_download_that_fails_the_mmdb_check_keeps_the_old_database() {
        let s = setup(Serve::Garbage, true, &[(CITY_DB, STALE), (ASN_DB, STALE)]);
        let before = std::fs::read(s.dir.path().join(ASN_DB)).unwrap();

        let status = s.provisioner.check_if_enabled().await.unwrap();

        assert!(matches!(status, GeoIpStatus::UpdateFailed(_)), "{status:?}");
        assert_eq!(std::fs::read(s.dir.path().join(ASN_DB)).unwrap(), before);
        assert_eq!(
            s.adapter.database_in_use(DbIpEdition::Asn),
            Some(s.dir.path().join(ASN_DB))
        );
        assert_eq!(database_files(s.dir.path()), [ASN_DB, CITY_DB]);
        assert!(stray_files(s.dir.path()).is_empty());
        let hop = &s.adapter.enrich(&[IpAddr::from(SWEDEN)]).await[0];
        assert_eq!(hop.country.as_deref(), Some("SE"));
    }

    /// The installed databases are mapped while the update runs; it adds new
    /// versions beside them, swaps them in and removes the old files, on
    /// Windows as well as Linux.
    #[tokio::test]
    async fn an_update_while_the_old_databases_are_mapped_replaces_them_with_new_versions() {
        let s = setup(Serve::Databases, true, &[(CITY_DB, STALE), (ASN_DB, STALE)]);
        let ip = [IpAddr::from(SWEDEN)];
        assert_eq!(
            s.adapter.enrich(&ip).await[0].country.as_deref(),
            Some("SE")
        );

        let status = s.provisioner.check_if_enabled().await.unwrap();

        assert!(both_present(&status), "{status:?}");
        for edition in DbIpEdition::ALL {
            let in_use = s.adapter.database_in_use(edition).unwrap();
            let version = edition.database(s.dir.path()).version_of(&in_use);
            assert!(version.is_some_and(|v| v > 0), "{in_use:?}");
        }
        let files = database_files(s.dir.path());
        assert_eq!(files.len(), 2, "{files:?}");
        assert!(!files.iter().any(|name| name == CITY_DB || name == ASN_DB));
        assert!(stray_files(s.dir.path()).is_empty());
        assert_eq!(
            s.adapter.enrich(&ip).await[0].country.as_deref(),
            Some("SE")
        );
    }

    #[tokio::test]
    async fn an_unpublished_month_falls_back_to_the_previous_release() {
        let s = setup(Serve::CurrentMonthMissing, true, &[]);
        let status = s.provisioner.check_if_enabled().await.unwrap();
        assert!(both_present(&status), "{status:?}");
        assert_eq!(s.fake.urls().len(), 4);
    }

    #[tokio::test]
    async fn disabled_downloads_skip_unattended_checks_but_honour_a_refresh() {
        let s = setup(Serve::Databases, false, &[]);
        assert_eq!(s.provisioner.check_if_enabled().await, None);
        assert!(s.fake.urls().is_empty());

        let status = s.provisioner.refresh().await;

        assert_eq!(s.fake.urls().len(), 2);
        assert!(both_present(&status), "{status:?}");
    }

    #[tokio::test]
    async fn refresh_now_reports_updating_and_downloads_through_the_run_loop() {
        let s = setup(
            Serve::Databases,
            false,
            &[(CITY_DB, HOUR_OLD), (ASN_DB, HOUR_OLD)],
        );
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(Arc::clone(&s.provisioner).run(shutdown.clone()));
        let mut status = s.provisioner.status();

        s.provisioner.refresh_now();
        assert_eq!(*status.borrow_and_update(), GeoIpStatus::Updating);
        tokio::time::timeout(Duration::from_secs(30), status.wait_for(both_present))
            .await
            .expect("the refresh finishes")
            .unwrap();

        assert_eq!(s.fake.urls().len(), 2);
        shutdown.cancel();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn a_manual_refresh_keeps_databases_installed_minutes_ago() {
        let s = setup(
            Serve::Databases,
            true,
            &[(CITY_DB, FRESH), (ASN_DB, HOUR_OLD)],
        );

        let status = s.provisioner.refresh().await;

        let urls = s.fake.urls();
        assert_eq!(urls.len(), 1, "{urls:?}");
        assert!(urls[0].contains("dbip-asn-lite-"), "{urls:?}");
        assert!(both_present(&status), "{status:?}");

        let status = s.provisioner.refresh().await;
        assert_eq!(s.fake.urls().len(), 1, "a repeat refresh downloads nothing");
        assert!(both_present(&status), "{status:?}");
    }

    #[tokio::test]
    async fn health_degrades_after_two_failed_scheduled_checks_and_clears_on_success() {
        let s = setup(
            Serve::Status(500),
            true,
            &[(CITY_DB, STALE), (ASN_DB, STALE)],
        );
        let now = Instant::now();
        assert_eq!(s.provisioner.health_at(now), CollectorHealth::Healthy);

        s.provisioner.check_if_enabled().await;
        assert_eq!(s.provisioner.health_at(now), CollectorHealth::Healthy);

        s.provisioner.check_if_enabled().await;
        assert!(matches!(
            s.provisioner.health_at(now),
            CollectorHealth::Degraded { .. }
        ));
    }

    #[tokio::test]
    async fn a_successful_check_ends_the_failure_run() {
        let s = setup(Serve::Databases, true, &[]);
        {
            let mut failures = s.provisioner.failures.lock();
            failures.failed(Instant::now(), true);
            failures.failed(Instant::now(), true);
        }
        s.provisioner.check_if_enabled().await;
        assert_eq!(
            s.provisioner.health_at(Instant::now()),
            CollectorHealth::Healthy
        );
    }

    #[test]
    fn manual_failures_do_not_count_but_a_day_of_failing_does() {
        let start = Instant::now();
        let mut run = FailureRun::default();
        run.failed(start, false);
        run.failed(start, false);
        assert!(!run.persistent(start));
        assert!(!run.persistent(start + FAILING_AFTER - Duration::from_secs(1)));
        assert!(run.persistent(start + FAILING_AFTER));
    }

    #[tokio::test]
    async fn readings_name_one_component() {
        let s = setup(Serve::Databases, true, &[]);
        let readings = s.provisioner.readings();
        assert_eq!(readings.len(), 1);
        assert_eq!(readings[0].0, HEALTH_COMPONENT);
    }

    fn control(s: &Setup) -> (Arc<GeoIpControlService>, Arc<dyn SettingsStore>) {
        let store: Arc<dyn SettingsStore> =
            Arc::new(uplink_collectors::service::MemorySettingsStore::default());
        let control = GeoIpControlService::new(Arc::clone(&s.provisioner), store.clone());
        (control, store)
    }

    #[tokio::test]
    async fn the_download_setting_is_persisted_and_survives_a_restart() {
        let s = setup(Serve::Databases, true, &[]);
        let (control, store) = control(&s);
        assert!(GeoIpControlService::startup_download(&store, true).await);

        let view = control.set_download(false).await.unwrap();

        assert!(!view.download_enabled);
        assert!(!s.provisioner.enabled());
        assert!(!control.view().unwrap().download_enabled);
        assert!(
            !GeoIpControlService::startup_download(&store, true).await,
            "a restarted agent starts with downloads off"
        );

        control.set_download(true).await.unwrap();
        assert!(GeoIpControlService::startup_download(&store, true).await);
        assert!(
            !GeoIpControlService::startup_download(&store, false).await,
            "a host that turned downloads off is not overridden"
        );
    }

    #[tokio::test]
    async fn a_refresh_through_the_control_reports_updating_then_present() {
        let s = setup(Serve::Databases, false, &[]);
        let (control, _) = control(&s);
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(Arc::clone(&s.provisioner).run(shutdown.clone()));
        let mut status = s.provisioner.status();

        let view = control.refresh().unwrap();

        assert_eq!(
            view,
            GeoIpView {
                download_enabled: false,
                status: GeoIpStatus::Updating,
            }
        );
        tokio::time::timeout(Duration::from_secs(30), status.wait_for(both_present))
            .await
            .expect("the refresh finishes")
            .unwrap();
        assert_eq!(s.fake.urls().len(), 2);
        assert!(both_present(&control.view().unwrap().status));
        shutdown.cancel();
        task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn turning_downloads_off_stops_the_scheduled_checks_and_on_resumes_them() {
        let s = setup(Serve::Databases, true, &[]);
        let (control, _) = control(&s);
        control.set_download(false).await.unwrap();
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(Arc::clone(&s.provisioner).run(shutdown.clone()));

        tokio::time::sleep(CHECK_INTERVAL * 3 + Duration::from_secs(1)).await;

        assert!(
            s.fake.urls().is_empty(),
            "missing databases are not downloaded while the setting is off"
        );
        assert_eq!(*s.provisioner.status().borrow(), GeoIpStatus::Missing);

        tokio::time::resume();
        let mut status = s.provisioner.status();
        control.set_download(true).await.unwrap();
        tokio::time::timeout(Duration::from_secs(30), status.wait_for(both_present))
            .await
            .expect("turning downloads on checks at once")
            .unwrap();
        assert_eq!(s.fake.urls().len(), 2);
        shutdown.cancel();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn an_unavailable_client_fails_the_download_not_the_agent() {
        let dir = tempfile::tempdir().unwrap();
        let adapter = Arc::new(EnrichmentAdapter::open_with_rdns(dir.path(), None));
        let clients = HttpClients::with_builder(|_| Err("no CA certificates".to_string()));
        let provisioner =
            GeoIpProvisioner::production(dir.path().to_path_buf(), adapter, &clients, true);

        let status = provisioner.refresh().await;

        let GeoIpStatus::UpdateFailed(reason) = status else {
            panic!("expected a failure, got {status:?}");
        };
        assert!(reason.contains("ca-certificates"), "{reason}");
    }

    #[tokio::test]
    async fn a_download_uses_the_proxy_for_the_database_host() {
        let dir = tempfile::tempdir().unwrap();
        let adapter = Arc::new(EnrichmentAdapter::open_with_rdns(dir.path(), None));
        let proxy = RecordingProxy::refusing();
        let clients = HttpClients::system()
            .with_proxy(ProxyRouter::new(&proxy.setting(&[])))
            .with_resolver(Names::unknown());
        let provisioner =
            GeoIpProvisioner::production(dir.path().to_path_buf(), adapter, &clients, true);

        let GeoIpStatus::UpdateFailed(reason) = provisioner.refresh().await else {
            panic!("this proxy refuses everything");
        };

        assert!(reason.contains("proxy"), "{reason}");
        let requests = proxy.requests();
        assert!(!requests.is_empty());
        for request in requests {
            assert_eq!(request, "CONNECT download.db-ip.com:443");
        }
    }
}
