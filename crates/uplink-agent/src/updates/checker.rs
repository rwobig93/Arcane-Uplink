//! [`ReleaseChecker`]: fetches the fixed `latest.json` manifest
//! (`packaging/updater/`) and compares it with the running agent. Sources are
//! tried in order (GitHub, then GitLab); the first that fetches, parses and
//! verifies wins and its URLs are the ones the download uses.
//!
//! Every failure - unreachable, timeout, non-2xx (404 before the first
//! release), oversize, malformed, an asset URL off the release path - is a
//! [`CheckError`], which the hub reports as unknown, never as up to date.
//! The URLs are constants, so no caller-supplied destination exists (no SSRF).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use uplink_core::net_guard::GuardPolicy;
use uplink_proto::query::UnixMs;
use uplink_proto::updates::{ReleaseAsset, ReleaseInfo};

use super::verify::ExpectedPackage;
use crate::http_clients::{FetchError, HttpClients, RedirectingClient, TLS_FIX};

pub const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
/// Redirect hops a manifest or package request may take.
const MAX_REDIRECTS: u8 = 5;

/// Where a release request may go: HTTPS and public addresses only. Tests
/// without a certificate pass `require_https` as `false`.
pub(super) fn release_policy(require_https: bool, lookup: Duration) -> GuardPolicy {
    let policy = GuardPolicy::strict()
        .with_max_redirects(MAX_REDIRECTS)
        .with_timeout(lookup);
    match require_https {
        true => policy,
        false => policy.with_plaintext_http(),
    }
}

/// Manifest platform keys and the release asset each one names.
pub const PLATFORM_ASSETS: &[(&str, &str, &str)] = &[
    (
        "windows-x86_64-nsis",
        "arcane-uplink_",
        "_windows_x86_64-setup.exe",
    ),
    ("linux-x86_64-deb", "arcane-uplink_", "_linux_amd64.deb"),
    ("linux-x86_64-rpm", "arcane-uplink_", "_linux_x86_64.rpm"),
    (
        "linux-x86_64-appimage",
        "arcane-uplink_",
        "_linux_x86_64.AppImage",
    ),
];

/// Asset file name for `platform_key` at `version`, per the contract.
pub fn asset_file_name(platform_key: &str, version: &semver::Version) -> Option<String> {
    PLATFORM_ASSETS
        .iter()
        .find(|(key, _, _)| *key == platform_key)
        .map(|(_, prefix, suffix)| format!("{prefix}{version}{suffix}"))
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CheckError {
    #[error("release server unreachable: {0}")]
    Unreachable(String),
    #[error("Update checks need the system certificate store. {TLS_FIX}")]
    TlsUnavailable,
    #[error("release manifest request timed out")]
    TimedOut,
    #[error("release manifest unavailable (HTTP {0})")]
    HttpStatus(u16),
    #[error("release manifest exceeds {MAX_MANIFEST_BYTES} bytes")]
    TooLarge,
    #[error("The update information could not be read. Try again later, or download the installer from the release page.")]
    Malformed(String),
    #[error("The update information could not be read. Try again later, or download the installer from the release page.")]
    UntrustedAssetUrl(String),
    #[error("{primary} (fallback source: {fallback})")]
    AllSourcesFailed {
        primary: Box<CheckError>,
        fallback: Box<CheckError>,
    },
}

/// How a source lays out release pages and assets under its base URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlLayout {
    /// `<base>tag/v<V>` and `<base>download/v<V>/<file>`.
    GitHub,
    /// `<base>v<V>` and `<base>v<V>/downloads/<file>`.
    GitLab,
}

/// Where one source's manifest and release assets live. The agent only uses
/// the values inside [`UpdateSource::production`]; [`Self::custom`] exists for
/// tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseEndpoints {
    pub manifest_url: String,
    pub release_base_url: String,
    pub require_https: bool,
    pub layout: UrlLayout,
}

impl ReleaseEndpoints {
    /// Plain-HTTP endpoints under `base` (a local test server), GitLab layout.
    pub fn custom(base: &str) -> Self {
        let base = base.trim_end_matches('/');
        Self {
            manifest_url: format!("{base}/latest.json"),
            release_base_url: format!("{base}/releases/"),
            require_https: false,
            layout: UrlLayout::GitLab,
        }
    }

    /// Requests to these endpoints. `total` limits all redirects together.
    pub(crate) fn client(&self, clients: &HttpClients, total: Duration) -> RedirectingClient {
        let require_https = self.require_https;
        clients
            .redirecting(
                release_policy(require_https, FETCH_TIMEOUT),
                move |builder| {
                    builder
                        .https_only(require_https)
                        .user_agent(concat!("arcane-uplink-agent/", env!("CARGO_PKG_VERSION")))
                },
            )
            .with_total_timeout(total)
    }

    pub fn release_page_url(&self, version: &semver::Version) -> String {
        match self.layout {
            UrlLayout::GitHub => format!("{}tag/v{version}", self.release_base_url),
            UrlLayout::GitLab => format!("{}v{version}", self.release_base_url),
        }
    }

    pub fn asset_url(&self, version: &semver::Version, file_name: &str) -> String {
        match self.layout {
            UrlLayout::GitHub => {
                format!("{}download/v{version}/{file_name}", self.release_base_url)
            }
            UrlLayout::GitLab => {
                format!("{}v{version}/downloads/{file_name}", self.release_base_url)
            }
        }
    }
}

/// A named place releases are published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateSource {
    pub name: &'static str,
    pub endpoints: ReleaseEndpoints,
}

impl UpdateSource {
    pub fn github() -> Self {
        Self {
            name: "github",
            endpoints: ReleaseEndpoints {
                manifest_url:
                    "https://github.com/rwobig93/Arcane-Uplink/releases/latest/download/latest.json"
                        .into(),
                release_base_url: "https://github.com/rwobig93/Arcane-Uplink/releases/".into(),
                require_https: true,
                layout: UrlLayout::GitHub,
            },
        }
    }

    pub fn gitlab() -> Self {
        Self {
            name: "gitlab",
            endpoints: ReleaseEndpoints {
                manifest_url: "https://gitlab.wobig.tech/applications/arcane-uplink/-/releases/permalink/latest/downloads/latest.json".into(),
                release_base_url:
                    "https://gitlab.wobig.tech/applications/arcane-uplink/-/releases/".into(),
                require_https: true,
                layout: UrlLayout::GitLab,
            },
        }
    }

    /// Every source the agent uses, in the order they are tried.
    pub fn production() -> Vec<Self> {
        vec![Self::github(), Self::gitlab()]
    }
}

/// A source paired with the fetcher that reads its manifest.
#[derive(Clone)]
pub struct ManifestSource {
    pub source: UpdateSource,
    pub fetcher: Arc<dyn ManifestFetcher>,
}

impl ManifestSource {
    pub fn new(source: UpdateSource, fetcher: Arc<dyn ManifestFetcher>) -> Self {
        Self { source, fetcher }
    }
}

/// Fetches the raw manifest bytes (injectable for tests).
#[async_trait]
pub trait ManifestFetcher: Send + Sync + 'static {
    async fn fetch(&self) -> Result<Vec<u8>, CheckError>;
}

/// rustls `reqwest` fetch with a total timeout and a body cap.
pub struct HttpManifestFetcher {
    client: RedirectingClient,
    url: String,
    max_bytes: usize,
}

impl HttpManifestFetcher {
    pub fn new(endpoints: &ReleaseEndpoints) -> Self {
        Self::with_clients(endpoints, &HttpClients::system())
    }

    pub fn with_clients(endpoints: &ReleaseEndpoints, clients: &HttpClients) -> Self {
        Self::with_limits(endpoints, clients, FETCH_TIMEOUT, MAX_MANIFEST_BYTES)
    }

    /// The client is built per fetch, so a missing certificate store
    /// surfaces as [`CheckError::TlsUnavailable`] instead of failing startup.
    pub fn with_limits(
        endpoints: &ReleaseEndpoints,
        clients: &HttpClients,
        timeout: Duration,
        max_bytes: usize,
    ) -> Self {
        Self {
            client: endpoints.client(clients, timeout),
            url: endpoints.manifest_url.clone(),
            max_bytes,
        }
    }

    fn fetch_error(err: FetchError) -> CheckError {
        match err {
            FetchError::Tls(_) => CheckError::TlsUnavailable,
            FetchError::TimedOut => CheckError::TimedOut,
            FetchError::Transport(err) if err.is_timeout() => CheckError::TimedOut,
            other => CheckError::Unreachable(other.to_string()),
        }
    }
}

#[async_trait]
impl ManifestFetcher for HttpManifestFetcher {
    async fn fetch(&self) -> Result<Vec<u8>, CheckError> {
        let mut response = self
            .client
            .get(&self.url)
            .await
            .map_err(Self::fetch_error)?;
        let status = response.status();
        if !status.is_success() {
            return Err(CheckError::HttpStatus(status.as_u16()));
        }
        if response
            .content_length()
            .is_some_and(|len| len > self.max_bytes as u64)
        {
            return Err(CheckError::TooLarge);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|err| Self::fetch_error(err.into()))?
        {
            if body.len() + chunk.len() > self.max_bytes {
                return Err(CheckError::TooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }
}

#[derive(Deserialize)]
struct Manifest {
    version: String,
    #[serde(default)]
    pub_date: Option<String>,
    #[serde(default)]
    notes: Option<String>,
    // Values stay raw so a malformed entry for another platform is ignored.
    platforms: BTreeMap<String, serde_json::Value>,
}

#[derive(Deserialize)]
struct PlatformEntry {
    url: String,
    signature: String,
    sha256: String,
}

/// Where to download this platform's package and what it must verify as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageSource {
    pub platform_key: &'static str,
    pub url: String,
    pub expected: ExpectedPackage,
}

/// A successfully parsed manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedRelease {
    pub version: semver::Version,
    pub info: ReleaseInfo,
    /// `None` when notify-only or the manifest has no entry for us.
    pub package: Option<PackageSource>,
    /// Name of the [`UpdateSource`] whose manifest produced this release.
    pub source: &'static str,
}

pub struct ReleaseChecker {
    sources: Vec<ManifestSource>,
    current: semver::Version,
    platform_key: Option<&'static str>,
}

impl ReleaseChecker {
    /// `sources` are tried in order.
    pub fn new(
        sources: Vec<ManifestSource>,
        current: semver::Version,
        platform_key: Option<&'static str>,
    ) -> Self {
        Self {
            sources,
            current,
            platform_key,
        }
    }

    /// The running agent's version.
    pub fn agent_version() -> semver::Version {
        semver::Version::parse(env!("CARGO_PKG_VERSION")).expect("crate version is semver")
    }

    pub fn current(&self) -> &semver::Version {
        &self.current
    }

    /// The first source that fetches, parses and verifies wins. When every
    /// source fails the error carries the first and the last failure.
    pub async fn check(&self) -> Result<CheckedRelease, CheckError> {
        let mut first: Option<CheckError> = None;
        let mut last: Option<CheckError> = None;
        for entry in &self.sources {
            match self.check_source(entry).await {
                Ok(release) => {
                    if first.is_some() {
                        tracing::info!(
                            source = entry.source.name,
                            "update manifest served by fallback source"
                        );
                    } else {
                        tracing::debug!(source = entry.source.name, "update manifest served");
                    }
                    return Ok(release);
                }
                Err(err) => {
                    tracing::warn!(source = entry.source.name, %err, "update source failed");
                    first.get_or_insert_with(|| err.clone());
                    last = Some(err);
                }
            }
        }
        match (first, last) {
            (Some(CheckError::TlsUnavailable), Some(CheckError::TlsUnavailable)) => {
                Err(CheckError::TlsUnavailable)
            }
            (Some(primary), Some(fallback)) if self.sources.len() > 1 => {
                Err(CheckError::AllSourcesFailed {
                    primary: Box::new(primary),
                    fallback: Box::new(fallback),
                })
            }
            (Some(err), _) => Err(err),
            (None, _) => Err(CheckError::Unreachable(
                "no update source configured".into(),
            )),
        }
    }

    async fn check_source(&self, entry: &ManifestSource) -> Result<CheckedRelease, CheckError> {
        let bytes = entry.fetcher.fetch().await?;
        self.parse(&entry.source, &bytes)
    }

    /// Another source's listing of the same package: same version and sha256
    /// for this platform. Used only after the served source's download failed
    /// in transit; signature verification still runs on the result.
    pub async fn alternate_package(
        &self,
        served_by: &str,
        version: &semver::Version,
        sha256_hex: &str,
    ) -> Option<(&'static str, PackageSource)> {
        for entry in self.sources.iter().filter(|e| e.source.name != served_by) {
            let release = match self.check_source(entry).await {
                Ok(release) => release,
                Err(err) => {
                    tracing::warn!(source = entry.source.name, %err, "alternate update source unavailable");
                    continue;
                }
            };
            match release.package {
                Some(package)
                    if release.version == *version
                        && package.expected.sha256_hex.eq_ignore_ascii_case(sha256_hex) =>
                {
                    return Some((entry.source.name, package));
                }
                _ => tracing::warn!(
                    source = entry.source.name,
                    "alternate update source lists a different package"
                ),
            }
        }
        None
    }

    /// The detail goes to the log; the error shown to users stays plain.
    fn malformed(detail: String) -> CheckError {
        tracing::debug!(%detail, "release manifest could not be read");
        CheckError::Malformed(detail)
    }

    fn parse(&self, source: &UpdateSource, bytes: &[u8]) -> Result<CheckedRelease, CheckError> {
        let manifest: Manifest =
            serde_json::from_slice(bytes).map_err(|err| Self::malformed(err.to_string()))?;
        let version = semver::Version::parse(manifest.version.trim())
            .map_err(|err| Self::malformed(format!("version: {err}")))?;
        let package = self.package(&source.endpoints, &manifest, &version)?;
        let info = ReleaseInfo {
            version: version.to_string(),
            pub_date_unix_ms: manifest.pub_date.as_deref().and_then(parse_rfc3339),
            notes: manifest.notes.unwrap_or_default(),
            update_available: version > self.current,
            release_page_url: source.endpoints.release_page_url(&version),
            asset: package.as_ref().map(|p| ReleaseAsset {
                platform_key: p.platform_key.to_string(),
                file_name: p.expected.file_name.clone(),
                url: p.url.clone(),
            }),
        };
        Ok(CheckedRelease {
            version,
            info,
            package,
            source: source.name,
        })
    }

    fn package(
        &self,
        endpoints: &ReleaseEndpoints,
        manifest: &Manifest,
        version: &semver::Version,
    ) -> Result<Option<PackageSource>, CheckError> {
        let Some(key) = self.platform_key else {
            return Ok(None);
        };
        let (Some(raw), Some(file_name)) =
            (manifest.platforms.get(key), asset_file_name(key, version))
        else {
            return Ok(None);
        };
        let entry: PlatformEntry = serde_json::from_value(raw.clone())
            .map_err(|err| Self::malformed(format!("platforms.{key}: {err}")))?;
        // The URL must be exactly the contract path for this version's asset,
        // so a manifest cannot point the agent anywhere else.
        let url = endpoints.asset_url(version, &file_name);
        if entry.url != url {
            tracing::debug!(platform = key, "release manifest asset url rejected");
            return Err(CheckError::UntrustedAssetUrl(key.to_string()));
        }
        Ok(Some(PackageSource {
            platform_key: key,
            url,
            expected: ExpectedPackage {
                file_name,
                sha256_hex: entry.sha256,
                signature: entry.signature,
            },
        }))
    }
}

fn parse_rfc3339(value: &str) -> Option<UnixMs> {
    value
        .parse::<jiff::Timestamp>()
        .ok()
        .map(|ts| ts.as_millisecond())
}

/// When a scheduled check is due. Pure, so the scheduler is deterministic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckSchedule {
    pub interval: Duration,
}

impl CheckSchedule {
    /// Schedule for `hours` between checks (`check_interval_hours`).
    pub fn every_hours(hours: u32) -> Self {
        Self {
            interval: Duration::from_secs(u64::from(hours) * 60 * 60),
        }
    }

    /// Due when never attempted, after `interval`, or if the clock went back.
    pub fn is_due(&self, last_attempt: Option<UnixMs>, now: UnixMs) -> bool {
        let interval = i64::try_from(self.interval.as_millis()).unwrap_or(i64::MAX);
        match last_attempt {
            None => true,
            Some(last) if now < last => true,
            Some(last) => now.saturating_sub(last) >= interval,
        }
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    /// Returns a settable result.
    pub struct StaticFetcher {
        result: parking_lot::Mutex<Result<Vec<u8>, CheckError>>,
        calls: std::sync::atomic::AtomicUsize,
    }

    impl StaticFetcher {
        pub fn new(result: Result<Vec<u8>, CheckError>) -> Self {
            Self {
                result: parking_lot::Mutex::new(result),
                calls: std::sync::atomic::AtomicUsize::new(0),
            }
        }

        pub fn set(&self, result: Result<Vec<u8>, CheckError>) {
            *self.result.lock() = result;
        }

        pub fn calls(&self) -> usize {
            self.calls.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl ManifestFetcher for StaticFetcher {
        async fn fetch(&self) -> Result<Vec<u8>, CheckError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.result.lock().clone()
        }
    }

    pub fn manifest(version: &str, platforms: serde_json::Value) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "version": version,
            "pub_date": "2026-09-21T12:00:00Z",
            "notes": "notes",
            "platforms": platforms,
            "unknown_extra": { "ignored": true },
        }))
        .unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const KEY: &str = "windows-x86_64-nsis";

    fn v(s: &str) -> semver::Version {
        semver::Version::parse(s).unwrap()
    }

    /// A checker over the GitHub source alone.
    fn checker(bytes: Result<Vec<u8>, CheckError>, key: Option<&'static str>) -> ReleaseChecker {
        ReleaseChecker::new(
            vec![ManifestSource::new(
                UpdateSource::github(),
                Arc::new(StaticFetcher::new(bytes)),
            )],
            v("0.2.0"),
            key,
        )
    }

    /// A checker over both production sources with one fetcher each.
    fn both(
        github: Result<Vec<u8>, CheckError>,
        gitlab: Result<Vec<u8>, CheckError>,
    ) -> (ReleaseChecker, Arc<StaticFetcher>, Arc<StaticFetcher>) {
        let github = Arc::new(StaticFetcher::new(github));
        let gitlab = Arc::new(StaticFetcher::new(gitlab));
        let checker = ReleaseChecker::new(
            vec![
                ManifestSource::new(UpdateSource::github(), github.clone()),
                ManifestSource::new(UpdateSource::gitlab(), gitlab.clone()),
            ],
            v("0.2.0"),
            Some(KEY),
        );
        (checker, github, gitlab)
    }

    fn entry_for(source: &UpdateSource, version: &str) -> serde_json::Value {
        let name = format!("arcane-uplink_{version}_windows_x86_64-setup.exe");
        json!({
            "url": source.endpoints.asset_url(&v(version), &name),
            "signature": "c2ln",
            "sha256": "ab".repeat(32),
        })
    }

    fn entry(version: &str) -> serde_json::Value {
        entry_for(&UpdateSource::github(), version)
    }

    fn manifest_for(source: &UpdateSource, version: &str) -> Vec<u8> {
        manifest(version, json!({ KEY: entry_for(source, version) }))
    }

    #[tokio::test]
    async fn newer_equal_and_older_releases_compare_by_semver() {
        for (latest, available) in [
            ("0.3.0", true),
            ("0.10.0", true),
            ("0.2.0", false),
            ("0.1.9", false),
        ] {
            let release = checker(Ok(manifest(latest, json!({}))), None)
                .check()
                .await
                .unwrap();
            assert_eq!(release.info.update_available, available, "{latest}");
            assert_eq!(release.info.version, latest);
            assert_eq!(
                release.info.release_page_url,
                format!("https://github.com/rwobig93/Arcane-Uplink/releases/tag/v{latest}")
            );
            assert_eq!(release.source, "github");
            assert_eq!(release.info.pub_date_unix_ms, Some(1_789_992_000_000));
            assert_eq!(release.info.notes, "notes");
        }
    }

    #[tokio::test]
    async fn this_platforms_entry_becomes_the_package() {
        let bytes = manifest(
            "0.3.0",
            json!({ KEY: entry("0.3.0"), "linux-x86_64-deb": "garbage" }),
        );
        let release = checker(Ok(bytes), Some(KEY)).check().await.unwrap();
        let package = release.package.unwrap();
        assert_eq!(
            package.expected.file_name,
            "arcane-uplink_0.3.0_windows_x86_64-setup.exe"
        );
        assert_eq!(package.expected.signature, "c2ln");
        assert_eq!(release.info.asset.unwrap().url, package.url);
    }

    #[tokio::test]
    async fn a_missing_platform_key_is_no_update_for_this_platform() {
        let bytes = manifest("0.3.0", json!({ "linux-x86_64-deb": entry("0.3.0") }));
        let release = checker(Ok(bytes), Some(KEY)).check().await.unwrap();
        assert!(release.info.update_available);
        assert_eq!(release.package, None);
        assert_eq!(release.info.asset, None);
    }

    #[tokio::test]
    async fn an_asset_url_off_the_release_path_is_refused() {
        let mut bad = entry("0.3.0");
        bad["url"] = json!("http://169.254.169.254/latest");
        let bytes = manifest("0.3.0", json!({ KEY: bad }));
        assert_eq!(
            checker(Ok(bytes), Some(KEY)).check().await,
            Err(CheckError::UntrustedAssetUrl(KEY.into()))
        );
        // A URL for another version's asset is refused too.
        let bytes = manifest("0.3.0", json!({ KEY: entry("0.2.9") }));
        assert!(checker(Ok(bytes), Some(KEY)).check().await.is_err());
    }

    #[tokio::test]
    async fn garbage_and_bad_versions_are_malformed() {
        for body in [
            b"not json".to_vec(),
            b"{}".to_vec(),
            manifest("v1", json!({})),
            manifest("1.0", json!({})),
            serde_json::to_vec(&json!({ "version": "1.0.0" })).unwrap(),
        ] {
            assert!(matches!(
                checker(Ok(body), None).check().await,
                Err(CheckError::Malformed(_))
            ));
        }
        let bytes = manifest("0.3.0", json!({ KEY: { "url": "x" } }));
        assert!(matches!(
            checker(Ok(bytes), Some(KEY)).check().await,
            Err(CheckError::Malformed(_))
        ));
    }

    #[test]
    fn asset_names_follow_the_contract() {
        let version = v("1.2.3");
        assert_eq!(
            asset_file_name("linux-x86_64-deb", &version).as_deref(),
            Some("arcane-uplink_1.2.3_linux_amd64.deb")
        );
        assert_eq!(
            asset_file_name("linux-x86_64-rpm", &version).as_deref(),
            Some("arcane-uplink_1.2.3_linux_x86_64.rpm")
        );
        assert_eq!(
            asset_file_name("linux-x86_64-appimage", &version).as_deref(),
            Some("arcane-uplink_1.2.3_linux_x86_64.AppImage")
        );
        assert_eq!(asset_file_name("macos", &version), None);
    }

    #[test]
    fn schedule_is_due_at_start_after_the_interval_and_after_a_clock_jump_back() {
        let schedule = CheckSchedule::every_hours(6);
        let six_hours = 6 * 60 * 60 * 1000;
        assert!(schedule.is_due(None, 0));
        assert!(!schedule.is_due(Some(1_000), 1_000 + six_hours - 1));
        assert!(schedule.is_due(Some(1_000), 1_000 + six_hours));
        assert!(schedule.is_due(Some(10_000), 5_000));
    }

    #[test]
    fn production_sources_are_github_then_gitlab_with_exact_urls() {
        let sources = UpdateSource::production();
        assert_eq!(
            sources.iter().map(|s| s.name).collect::<Vec<_>>(),
            ["github", "gitlab"]
        );
        let version = v("1.2.3");

        let github = &sources[0].endpoints;
        assert!(github.require_https);
        assert_eq!(
            github.manifest_url,
            "https://github.com/rwobig93/Arcane-Uplink/releases/latest/download/latest.json"
        );
        assert_eq!(
            github.release_page_url(&version),
            "https://github.com/rwobig93/Arcane-Uplink/releases/tag/v1.2.3"
        );
        assert_eq!(
            github.asset_url(&version, "f"),
            "https://github.com/rwobig93/Arcane-Uplink/releases/download/v1.2.3/f"
        );

        let gitlab = &sources[1].endpoints;
        assert!(gitlab.require_https);
        assert_eq!(
            gitlab.manifest_url,
            "https://gitlab.wobig.tech/applications/arcane-uplink/-/releases/permalink/latest/downloads/latest.json"
        );
        assert_eq!(
            gitlab.release_page_url(&version),
            "https://gitlab.wobig.tech/applications/arcane-uplink/-/releases/v1.2.3"
        );
        assert_eq!(
            gitlab.asset_url(&version, "f"),
            "https://gitlab.wobig.tech/applications/arcane-uplink/-/releases/v1.2.3/downloads/f"
        );
    }

    #[tokio::test]
    async fn a_github_success_never_asks_gitlab() {
        let github = UpdateSource::github();
        let (checker, github_fetcher, gitlab_fetcher) = both(
            Ok(manifest_for(&github, "0.3.0")),
            Ok(manifest_for(&UpdateSource::gitlab(), "0.3.0")),
        );
        let release = checker.check().await.unwrap();
        assert_eq!(release.source, "github");
        assert_eq!(
            release.package.unwrap().url,
            "https://github.com/rwobig93/Arcane-Uplink/releases/download/v0.3.0/arcane-uplink_0.3.0_windows_x86_64-setup.exe"
        );
        assert_eq!(github_fetcher.calls(), 1);
        assert_eq!(gitlab_fetcher.calls(), 0);
    }

    #[tokio::test]
    async fn every_github_failure_falls_back_to_gitlab_urls() {
        let gitlab = UpdateSource::gitlab();
        let wrong_host_url = {
            let mut bad = entry_for(&UpdateSource::github(), "0.3.0");
            bad["url"] = json!("https://example.test/a.exe");
            manifest("0.3.0", json!({ KEY: bad }))
        };
        let failures = [
            Err(CheckError::Unreachable("connection refused".into())),
            Err(CheckError::TimedOut),
            Err(CheckError::HttpStatus(500)),
            Err(CheckError::HttpStatus(404)),
            Err(CheckError::TooLarge),
            Err(CheckError::TlsUnavailable),
            Ok(b"not json".to_vec()),
            Ok(wrong_host_url),
            // A GitLab-shaped asset URL in the GitHub manifest is off-path.
            Ok(manifest_for(&gitlab, "0.3.0")),
        ];
        for failure in failures {
            let (checker, github_fetcher, gitlab_fetcher) =
                both(failure.clone(), Ok(manifest_for(&gitlab, "0.3.0")));
            let release = checker
                .check()
                .await
                .unwrap_or_else(|e| panic!("{failure:?}: {e}"));
            assert_eq!(release.source, "gitlab", "{failure:?}");
            assert_eq!(
                release.package.unwrap().url,
                "https://gitlab.wobig.tech/applications/arcane-uplink/-/releases/v0.3.0/downloads/arcane-uplink_0.3.0_windows_x86_64-setup.exe"
            );
            assert_eq!(
                release.info.release_page_url,
                "https://gitlab.wobig.tech/applications/arcane-uplink/-/releases/v0.3.0"
            );
            assert_eq!(github_fetcher.calls(), 1);
            assert_eq!(gitlab_fetcher.calls(), 1);
        }
    }

    #[tokio::test]
    async fn both_sources_failing_reports_both_errors() {
        let (checker, _, _) = both(Err(CheckError::HttpStatus(500)), Err(CheckError::TimedOut));
        let err = checker.check().await.unwrap_err();
        assert_eq!(
            err,
            CheckError::AllSourcesFailed {
                primary: Box::new(CheckError::HttpStatus(500)),
                fallback: Box::new(CheckError::TimedOut),
            }
        );
        let text = err.to_string();
        assert!(
            text.contains("HTTP 500") && text.contains("timed out"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn a_missing_certificate_store_is_surfaced_as_such() {
        let (checker, _, _) = both(
            Err(CheckError::TlsUnavailable),
            Err(CheckError::TlsUnavailable),
        );
        assert_eq!(checker.check().await, Err(CheckError::TlsUnavailable));
    }

    #[tokio::test]
    async fn the_alternate_package_needs_the_same_version_and_sha256() {
        let github = UpdateSource::github();
        let gitlab = UpdateSource::gitlab();
        let expected_sha = "ab".repeat(32);
        let cases = [
            ("0.3.0", "ab".repeat(32), true),
            ("0.3.0", "AB".repeat(32), true),
            ("0.3.1", "ab".repeat(32), false),
            ("0.3.0", "cd".repeat(32), false),
        ];
        for (version, sha, expect) in cases {
            let mut other = entry_for(&gitlab, version);
            other["sha256"] = json!(sha);
            let (checker, _, _) = both(
                Ok(manifest_for(&github, "0.3.0")),
                Ok(manifest(version, json!({ KEY: other }))),
            );
            let found = checker
                .alternate_package("github", &v("0.3.0"), &expected_sha)
                .await;
            assert_eq!(found.is_some(), expect, "{version} {sha}");
            if let Some((name, package)) = found {
                assert_eq!(name, "gitlab");
                assert!(package.url.starts_with("https://gitlab.wobig.tech/"));
            }
        }
    }

    async fn served(template: ResponseTemplate) -> (MockServer, HttpManifestFetcher) {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/latest.json"))
            .respond_with(template)
            .mount(&server)
            .await;
        let endpoints = ReleaseEndpoints::custom(&server.uri());
        let fetcher = HttpManifestFetcher::with_limits(
            &endpoints,
            &HttpClients::system(),
            Duration::from_millis(300),
            1024,
        );
        (server, fetcher)
    }

    #[tokio::test]
    async fn http_fetch_returns_the_body() {
        let body = manifest("0.3.0", json!({}));
        let (_server, fetcher) =
            served(ResponseTemplate::new(200).set_body_bytes(body.clone())).await;
        assert_eq!(fetcher.fetch().await, Ok(body));
    }

    #[tokio::test]
    async fn http_404_is_an_error_not_up_to_date() {
        let (_server, fetcher) = served(ResponseTemplate::new(404)).await;
        assert_eq!(fetcher.fetch().await, Err(CheckError::HttpStatus(404)));
    }

    #[tokio::test]
    async fn http_timeout_is_an_error() {
        let (_server, fetcher) = served(
            ResponseTemplate::new(200)
                .set_body_bytes(b"{}".to_vec())
                .set_delay(Duration::from_secs(3)),
        )
        .await;
        assert_eq!(fetcher.fetch().await, Err(CheckError::TimedOut));
    }

    #[tokio::test]
    async fn http_oversize_body_is_an_error() {
        let (_server, fetcher) =
            served(ResponseTemplate::new(200).set_body_bytes(vec![b' '; 1025])).await;
        assert_eq!(fetcher.fetch().await, Err(CheckError::TooLarge));
    }

    /// No `Content-Length` (chunked): the streaming cap must still hold.
    #[tokio::test]
    async fn http_oversize_chunked_body_is_an_error() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            // Drain the request headers so closing never resets the socket.
            let mut request = Vec::new();
            let mut buf = [0u8; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let read = socket.read(&mut buf).await.unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buf[..read]);
            }
            let chunk = "x".repeat(600);
            let response = format!(
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n\
                 258\r\n{chunk}\r\n258\r\n{chunk}\r\n0\r\n\r\n"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        });
        let endpoints = ReleaseEndpoints::custom(&format!("http://{addr}"));
        let fetcher = HttpManifestFetcher::with_limits(
            &endpoints,
            &HttpClients::system(),
            Duration::from_secs(5),
            1024,
        );
        assert_eq!(fetcher.fetch().await, Err(CheckError::TooLarge));
    }

    #[tokio::test]
    async fn http_unreachable_is_an_error() {
        let endpoints = ReleaseEndpoints::custom("http://127.0.0.1:9");
        let fetcher = HttpManifestFetcher::with_limits(
            &endpoints,
            &HttpClients::system(),
            Duration::from_millis(500),
            1024,
        );
        assert!(matches!(
            fetcher.fetch().await,
            Err(CheckError::Unreachable(_) | CheckError::TimedOut)
        ));
    }

    #[tokio::test]
    async fn production_fetcher_refuses_plain_http() {
        let server = MockServer::start().await;
        let endpoints = ReleaseEndpoints {
            require_https: true,
            ..ReleaseEndpoints::custom(&server.uri())
        };
        let fetcher = HttpManifestFetcher::new(&endpoints);
        assert!(matches!(
            fetcher.fetch().await,
            Err(CheckError::Unreachable(_))
        ));
    }
}
