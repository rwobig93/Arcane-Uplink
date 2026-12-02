//! [`ReleaseChecker`]: fetches the fixed `latest.json` manifest
//! (`temp/todo/11-9-contracts.md`) and compares it with the running agent.
//!
//! Every failure - unreachable, timeout, non-2xx (404 before the first
//! release), oversize, malformed, an asset URL off the release path - is a
//! [`CheckError`], which the hub reports as unknown, never as up to date.
//! The URL is a constant, so no caller-supplied destination exists (no SSRF).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use uplink_proto::query::UnixMs;
use uplink_proto::updates::{ReleaseAsset, ReleaseInfo};

use super::verify::ExpectedPackage;
use crate::http_clients::{HttpClients, LazyClient, TLS_FIX};

/// `latest.json` of the newest GitLab release.
pub const MANIFEST_URL: &str = "https://gitlab.wobig.tech/applications/arcane-uplink/-/releases/permalink/latest/downloads/latest.json";
/// Release pages and installer downloads live under `<base>v<V>`.
pub const RELEASE_BASE_URL: &str =
    "https://gitlab.wobig.tech/applications/arcane-uplink/-/releases/";
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;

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
}

/// Where the manifest and release assets live. [`Self::production`] is the
/// only value the agent uses; [`Self::custom`] exists for tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseEndpoints {
    pub manifest_url: String,
    pub release_base_url: String,
    pub require_https: bool,
}

impl ReleaseEndpoints {
    pub fn production() -> Self {
        Self {
            manifest_url: MANIFEST_URL.into(),
            release_base_url: RELEASE_BASE_URL.into(),
            require_https: true,
        }
    }

    /// Plain-HTTP endpoints under `base` (a local test server).
    pub fn custom(base: &str) -> Self {
        let base = base.trim_end_matches('/');
        Self {
            manifest_url: format!("{base}/latest.json"),
            release_base_url: format!("{base}/releases/"),
            require_https: false,
        }
    }

    pub fn release_page_url(&self, version: &semver::Version) -> String {
        format!("{}v{version}", self.release_base_url)
    }

    pub fn asset_url(&self, version: &semver::Version, file_name: &str) -> String {
        format!("{}v{version}/downloads/{file_name}", self.release_base_url)
    }
}

/// Fetches the raw manifest bytes (injectable for tests).
#[async_trait]
pub trait ManifestFetcher: Send + Sync + 'static {
    async fn fetch(&self) -> Result<Vec<u8>, CheckError>;
}

/// rustls `reqwest` fetch with a total timeout and a body cap.
pub struct HttpManifestFetcher {
    client: LazyClient,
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

    /// The client is built on the first fetch, so a missing certificate store
    /// surfaces as [`CheckError::TlsUnavailable`] instead of failing startup.
    pub fn with_limits(
        endpoints: &ReleaseEndpoints,
        clients: &HttpClients,
        timeout: Duration,
        max_bytes: usize,
    ) -> Self {
        let require_https = endpoints.require_https;
        let client = clients.lazy(move |builder| {
            builder
                .timeout(timeout)
                .https_only(require_https)
                .redirect(reqwest::redirect::Policy::limited(5))
                .user_agent(concat!("arcane-uplink-agent/", env!("CARGO_PKG_VERSION")))
        });
        Self {
            client,
            url: endpoints.manifest_url.clone(),
            max_bytes,
        }
    }

    fn transport(err: reqwest::Error) -> CheckError {
        if err.is_timeout() {
            CheckError::TimedOut
        } else {
            CheckError::Unreachable(err.without_url().to_string())
        }
    }
}

#[async_trait]
impl ManifestFetcher for HttpManifestFetcher {
    async fn fetch(&self) -> Result<Vec<u8>, CheckError> {
        let mut response = self
            .client
            .get()
            .map_err(|_| CheckError::TlsUnavailable)?
            .get(&self.url)
            .send()
            .await
            .map_err(Self::transport)?;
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
        while let Some(chunk) = response.chunk().await.map_err(Self::transport)? {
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
}

pub struct ReleaseChecker {
    fetcher: Arc<dyn ManifestFetcher>,
    endpoints: ReleaseEndpoints,
    current: semver::Version,
    platform_key: Option<&'static str>,
}

impl ReleaseChecker {
    pub fn new(
        fetcher: Arc<dyn ManifestFetcher>,
        endpoints: ReleaseEndpoints,
        current: semver::Version,
        platform_key: Option<&'static str>,
    ) -> Self {
        Self {
            fetcher,
            endpoints,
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

    pub async fn check(&self) -> Result<CheckedRelease, CheckError> {
        let bytes = self.fetcher.fetch().await?;
        self.parse(&bytes)
    }

    /// The detail goes to the log; the error shown to users stays plain.
    fn malformed(detail: String) -> CheckError {
        tracing::debug!(%detail, "release manifest could not be read");
        CheckError::Malformed(detail)
    }

    pub fn parse(&self, bytes: &[u8]) -> Result<CheckedRelease, CheckError> {
        let manifest: Manifest =
            serde_json::from_slice(bytes).map_err(|err| Self::malformed(err.to_string()))?;
        let version = semver::Version::parse(manifest.version.trim())
            .map_err(|err| Self::malformed(format!("version: {err}")))?;
        let package = self.package(&manifest, &version)?;
        let info = ReleaseInfo {
            version: version.to_string(),
            pub_date_unix_ms: manifest.pub_date.as_deref().and_then(parse_rfc3339),
            notes: manifest.notes.unwrap_or_default(),
            update_available: version > self.current,
            release_page_url: self.endpoints.release_page_url(&version),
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
        })
    }

    fn package(
        &self,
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
        let url = self.endpoints.asset_url(version, &file_name);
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
    pub struct StaticFetcher(parking_lot::Mutex<Result<Vec<u8>, CheckError>>);

    impl StaticFetcher {
        pub fn new(result: Result<Vec<u8>, CheckError>) -> Self {
            Self(parking_lot::Mutex::new(result))
        }

        pub fn set(&self, result: Result<Vec<u8>, CheckError>) {
            *self.0.lock() = result;
        }
    }

    #[async_trait]
    impl ManifestFetcher for StaticFetcher {
        async fn fetch(&self) -> Result<Vec<u8>, CheckError> {
            self.0.lock().clone()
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

    fn checker(bytes: Result<Vec<u8>, CheckError>, key: Option<&'static str>) -> ReleaseChecker {
        ReleaseChecker::new(
            Arc::new(StaticFetcher::new(bytes)),
            ReleaseEndpoints::production(),
            v("0.2.0"),
            key,
        )
    }

    fn entry(version: &str) -> serde_json::Value {
        let name = format!("arcane-uplink_{version}_windows_x86_64-setup.exe");
        json!({
            "url": format!("{RELEASE_BASE_URL}v{version}/downloads/{name}"),
            "signature": "c2ln",
            "sha256": "ab".repeat(32),
        })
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
                format!("{RELEASE_BASE_URL}v{latest}")
            );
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
    fn production_endpoints_are_the_contract_constants() {
        let endpoints = ReleaseEndpoints::production();
        assert_eq!(
            endpoints.manifest_url,
            "https://gitlab.wobig.tech/applications/arcane-uplink/-/releases/permalink/latest/downloads/latest.json"
        );
        assert!(endpoints.require_https);
        assert_eq!(
            endpoints.asset_url(&v("1.0.0"), "f"),
            "https://gitlab.wobig.tech/applications/arcane-uplink/-/releases/v1.0.0/downloads/f"
        );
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
