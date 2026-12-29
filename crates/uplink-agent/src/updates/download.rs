//! [`PackageDownloader`]: streams a release package into a caller-provided
//! staging directory under a temporary name, verifies it
//! ([`UpdateVerifier::verify_file`]) and only then renames it into place.
//! Any failure deletes what was written; a [`VerifiedPackage`] exists only
//! after sha256 and signature both passed.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use uplink_proto::updates::InstallFailure;

use super::checker::{release_policy, PackageSource};
use super::verify::{UpdateVerifier, VerifyError};
use crate::http_clients::{
    save_body, FetchError, HttpClients, RedirectingClient, SaveError, TLS_FIX,
};

/// Largest package accepted (installers are well below this).
pub const MAX_PACKAGE_BYTES: u64 = 512 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest silence between body chunks before the download is abandoned.
const READ_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum DownloadError {
    #[error("package file name '{0}' is not a plain file name")]
    UnsafeFileName(String),
    #[error("package download failed: {0}")]
    Transport(String),
    #[error("Installing updates needs the system certificate store. {TLS_FIX}")]
    TlsUnavailable,
    #[error("package download failed (HTTP {0})")]
    HttpStatus(u16),
    #[error("package exceeds {0} bytes")]
    TooLarge(u64),
    #[error("writing the package failed: {0}")]
    Io(String),
    #[error(transparent)]
    Verify(#[from] VerifyError),
}

impl DownloadError {
    /// The package could not be fetched from this host (network, timeout or
    /// HTTP error), as opposed to arriving and failing verification.
    pub fn is_fetch_failure(&self) -> bool {
        matches!(self, Self::Transport(_) | Self::HttpStatus(_))
    }

    /// The kind reported for this error.
    pub fn failure(&self) -> InstallFailure {
        match self {
            Self::Transport(_) | Self::HttpStatus(_) => InstallFailure::Download,
            Self::TlsUnavailable => InstallFailure::Certificates,
            Self::Io(_) => InstallFailure::Storage,
            Self::UnsafeFileName(_) | Self::TooLarge(_) | Self::Verify(_) => {
                InstallFailure::Verification
            }
        }
    }
}

/// A package on disk that passed sha256 + signature verification. Only
/// [`PackageDownloader`] creates one; installers must still treat the path
/// as theirs to protect (it lives in their secured staging directory).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedPackage {
    path: PathBuf,
    file_name: String,
    version: semver::Version,
    platform_key: &'static str,
    sha256_hex: String,
    /// The manifest `.sig` content the package verified against (the Linux
    /// root helper re-verifies with it independently).
    signature: String,
}

impl VerifiedPackage {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn file_name(&self) -> &str {
        &self.file_name
    }

    pub fn version(&self) -> &semver::Version {
        &self.version
    }

    pub fn platform_key(&self) -> &'static str {
        self.platform_key
    }

    pub fn sha256_hex(&self) -> &str {
        &self.sha256_hex
    }

    pub fn signature(&self) -> &str {
        &self.signature
    }
}

/// Deletes the file on drop unless [`Self::keep`] was called.
struct Cleanup(Option<PathBuf>);

impl Cleanup {
    fn keep(mut self) {
        self.0 = None;
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

pub struct PackageDownloader {
    client: RedirectingClient,
    verifier: Arc<UpdateVerifier>,
    max_bytes: u64,
}

impl PackageDownloader {
    pub fn new(verifier: Arc<UpdateVerifier>, require_https: bool) -> Self {
        Self::with_clients(verifier, require_https, &HttpClients::system())
    }

    /// The client is built per download, so a missing certificate
    /// store surfaces as [`DownloadError::TlsUnavailable`] instead of failing
    /// startup.
    pub fn with_clients(
        verifier: Arc<UpdateVerifier>,
        require_https: bool,
        clients: &HttpClients,
    ) -> Self {
        let client = clients.redirecting(
            release_policy(require_https, CONNECT_TIMEOUT),
            move |builder| {
                builder
                    .connect_timeout(CONNECT_TIMEOUT)
                    .read_timeout(READ_TIMEOUT)
                    .https_only(require_https)
                    .user_agent(concat!("arcane-uplink-agent/", env!("CARGO_PKG_VERSION")))
            },
        );
        Self {
            client,
            verifier,
            max_bytes: MAX_PACKAGE_BYTES,
        }
    }

    pub fn with_max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    /// Downloads `source` for `version` into `staging_dir`.
    pub async fn download(
        &self,
        source: &PackageSource,
        version: &semver::Version,
        staging_dir: &Path,
    ) -> Result<VerifiedPackage, DownloadError> {
        let file_name = source.expected.file_name.clone();
        if !is_plain_file_name(&file_name) {
            return Err(DownloadError::UnsafeFileName(file_name));
        }
        self.verifier.precheck(&source.expected)?;
        let final_path = staging_dir.join(&file_name);
        let partial_path = staging_dir.join(format!(".{file_name}.{}.partial", std::process::id()));
        let _ = tokio::fs::remove_file(&partial_path).await;
        let partial = Cleanup(Some(partial_path.clone()));
        self.fetch_to(&source.url, &partial_path).await?;

        let verifier = Arc::clone(&self.verifier);
        let expected = source.expected.clone();
        let check_path = partial_path.clone();
        tokio::task::spawn_blocking(move || verifier.verify_file(&check_path, &expected))
            .await
            .map_err(|err| DownloadError::Io(err.to_string()))??;

        tokio::fs::rename(&partial_path, &final_path)
            .await
            .map_err(|err| DownloadError::Io(err.to_string()))?;
        partial.keep();
        Ok(VerifiedPackage {
            path: final_path,
            file_name,
            version: version.clone(),
            platform_key: source.platform_key,
            sha256_hex: source.expected.sha256_hex.to_ascii_lowercase(),
            signature: source.expected.signature.clone(),
        })
    }

    async fn fetch_to(&self, url: &str, path: &Path) -> Result<(), DownloadError> {
        let response = self.client.get(url).await.map_err(|err| match err {
            FetchError::Tls(_) => DownloadError::TlsUnavailable,
            other => DownloadError::Transport(other.to_string()),
        })?;
        let status = response.status();
        if !status.is_success() {
            return Err(DownloadError::HttpStatus(status.as_u16()));
        }
        save_body(response, path, self.max_bytes)
            .await
            .map_err(|err| match err {
                SaveError::Transport(err) => DownloadError::Transport(err.to_string()),
                SaveError::TooLarge => DownloadError::TooLarge(self.max_bytes),
                SaveError::Io(err) => DownloadError::Io(err.to_string()),
            })
    }
}

fn is_plain_file_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

#[cfg(test)]
mod tests {
    use super::super::verify::fixtures;
    use super::super::verify::ExpectedPackage;
    use super::*;
    use crate::test_proxy::{Names, RecordingProxy};
    use uplink_core::net_guard::ProxyRouter;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn downloader() -> PackageDownloader {
        let verifier = UpdateVerifier::from_public_key_file(fixtures::PUBLIC_KEY).unwrap();
        PackageDownloader::new(Arc::new(verifier), false)
    }

    fn version() -> semver::Version {
        semver::Version::parse("9.9.9").unwrap()
    }

    async fn serve(body: Vec<u8>) -> (MockServer, PackageSource) {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/{}", fixtures::NAME)))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
            .mount(&server)
            .await;
        let source = PackageSource {
            platform_key: "windows-x86_64-nsis",
            url: format!("{}/{}", server.uri(), fixtures::NAME),
            expected: fixtures::expected(),
        };
        (server, source)
    }

    fn entries(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }

    #[tokio::test]
    async fn a_verified_download_is_renamed_into_place() {
        let dir = tempfile::tempdir().unwrap();
        let (_server, source) = serve(fixtures::PACKAGE.to_vec()).await;
        let package = downloader()
            .download(&source, &version(), dir.path())
            .await
            .unwrap();
        assert_eq!(package.path(), dir.path().join(fixtures::NAME));
        assert_eq!(std::fs::read(package.path()).unwrap(), fixtures::PACKAGE);
        assert_eq!(package.version(), &version());
        assert_eq!(entries(dir.path()), vec![fixtures::NAME.to_string()]);
    }

    #[tokio::test]
    async fn a_tampered_download_is_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let mut tampered = fixtures::PACKAGE.to_vec();
        tampered.push(b'!');
        let (_server, source) = serve(tampered).await;
        let err = downloader()
            .download(&source, &version(), dir.path())
            .await
            .unwrap_err();
        assert_eq!(err, DownloadError::Verify(VerifyError::ChecksumMismatch));
        assert!(entries(dir.path()).is_empty());
    }

    #[tokio::test]
    async fn an_oversize_download_is_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let (_server, source) = serve(fixtures::PACKAGE.to_vec()).await;
        let err = downloader()
            .with_max_bytes(8)
            .download(&source, &version(), dir.path())
            .await
            .unwrap_err();
        assert_eq!(err, DownloadError::TooLarge(8));
        assert!(entries(dir.path()).is_empty());
    }

    #[tokio::test]
    async fn a_failed_request_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let (server, mut source) = serve(fixtures::PACKAGE.to_vec()).await;
        source.url = format!("{}/missing", server.uri());
        let err = downloader()
            .download(&source, &version(), dir.path())
            .await
            .unwrap_err();
        assert_eq!(err, DownloadError::HttpStatus(404));
        assert!(entries(dir.path()).is_empty());
    }

    #[tokio::test]
    async fn a_wrong_signed_name_is_refused_before_downloading() {
        let dir = tempfile::tempdir().unwrap();
        let (server, mut source) = serve(fixtures::PACKAGE.to_vec()).await;
        source.expected = ExpectedPackage {
            signature: fixtures::OTHER_NAME_SIGNATURE.into(),
            ..fixtures::expected()
        };
        let err = downloader()
            .download(&source, &version(), dir.path())
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            DownloadError::Verify(VerifyError::WrongFileName { .. })
        ));
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[test]
    fn only_fetch_failures_qualify_for_another_source() {
        assert!(DownloadError::Transport("x".into()).is_fetch_failure());
        assert!(DownloadError::HttpStatus(503).is_fetch_failure());
        for other in [
            DownloadError::Verify(VerifyError::ChecksumMismatch),
            DownloadError::TooLarge(1),
            DownloadError::Io("x".into()),
            DownloadError::TlsUnavailable,
            DownloadError::UnsafeFileName("x".into()),
        ] {
            assert!(!other.is_fetch_failure(), "{other:?}");
        }
    }

    #[test]
    fn only_plain_file_names_are_accepted() {
        assert!(is_plain_file_name(fixtures::NAME));
        for bad in ["", ".", "..", "../x.exe", "a/b", "a\\b", ".hidden", "c:x"] {
            assert!(!is_plain_file_name(bad), "{bad}");
        }
    }

    /// A downloader whose names never resolve here, so only the proxy can
    /// serve them.
    fn behind(proxy: &RecordingProxy) -> PackageDownloader {
        let verifier = UpdateVerifier::from_public_key_file(fixtures::PUBLIC_KEY).unwrap();
        let clients = HttpClients::system()
            .with_proxy(ProxyRouter::new(&proxy.setting(&[])))
            .with_resolver(Names::unknown());
        PackageDownloader::with_clients(Arc::new(verifier), false, &clients)
    }

    fn remote_source() -> PackageSource {
        PackageSource {
            platform_key: "windows-x86_64-nsis",
            url: format!("http://releases.example.com/{}", fixtures::NAME),
            expected: fixtures::expected(),
        }
    }

    #[tokio::test]
    async fn a_download_through_a_proxy_is_verified_like_any_other() {
        let dir = tempfile::tempdir().unwrap();
        let proxy = RecordingProxy::start(|request| match request.contains("cdn.example.net") {
            true => RecordingProxy::response("200 OK", "", fixtures::PACKAGE),
            false => RecordingProxy::response(
                "302 Found",
                "Location: http://cdn.example.net/package\r\n",
                b"",
            ),
        });
        let package = behind(&proxy)
            .download(&remote_source(), &version(), dir.path())
            .await
            .unwrap();
        assert_eq!(std::fs::read(package.path()).unwrap(), fixtures::PACKAGE);
        assert_eq!(
            proxy.requests(),
            [
                format!("GET http://releases.example.com/{}", fixtures::NAME),
                "GET http://cdn.example.net/package".to_string(),
            ]
        );

        let dir = tempfile::tempdir().unwrap();
        let tampering =
            RecordingProxy::start(|_| RecordingProxy::response("200 OK", "", b"something else"));
        let err = behind(&tampering)
            .download(&remote_source(), &version(), dir.path())
            .await
            .unwrap_err();
        assert!(matches!(err, DownloadError::Verify(_)), "{err}");
        assert!(entries(dir.path()).is_empty());
    }
}
