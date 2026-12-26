//! [`PackageDownloader`]: streams a release package into a caller-provided
//! staging directory under a temporary name, verifies it
//! ([`UpdateVerifier::verify_file`]) and only then renames it into place.
//! Any failure deletes what was written; a [`VerifiedPackage`] exists only
//! after sha256 and signature both passed.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::AsyncWriteExt;

use uplink_proto::updates::InstallFailure;

use super::checker::PackageSource;
use super::verify::{UpdateVerifier, VerifyError};
use crate::http_clients::{HttpClients, LazyClient, TLS_FIX};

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
    client: LazyClient,
    verifier: Arc<UpdateVerifier>,
    max_bytes: u64,
}

impl PackageDownloader {
    pub fn new(verifier: Arc<UpdateVerifier>, require_https: bool) -> Self {
        Self::with_clients(verifier, require_https, &HttpClients::system())
    }

    /// The client is built on the first download, so a missing certificate
    /// store surfaces as [`DownloadError::TlsUnavailable`] instead of failing
    /// startup.
    pub fn with_clients(
        verifier: Arc<UpdateVerifier>,
        require_https: bool,
        clients: &HttpClients,
    ) -> Self {
        let client = clients.lazy(move |builder| {
            builder
                .connect_timeout(CONNECT_TIMEOUT)
                .read_timeout(READ_TIMEOUT)
                .https_only(require_https)
                .redirect(reqwest::redirect::Policy::limited(5))
                .user_agent(concat!("arcane-uplink-agent/", env!("CARGO_PKG_VERSION")))
        });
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
        let transport =
            |err: reqwest::Error| DownloadError::Transport(err.without_url().to_string());
        let io = |err: std::io::Error| DownloadError::Io(err.to_string());
        let client = self
            .client
            .get()
            .map_err(|_| DownloadError::TlsUnavailable)?;
        let mut response = client.get(url).send().await.map_err(transport)?;
        let status = response.status();
        if !status.is_success() {
            return Err(DownloadError::HttpStatus(status.as_u16()));
        }
        if response
            .content_length()
            .is_some_and(|len| len > self.max_bytes)
        {
            return Err(DownloadError::TooLarge(self.max_bytes));
        }
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .await
            .map_err(io)?;
        let mut written: u64 = 0;
        while let Some(chunk) = response.chunk().await.map_err(transport)? {
            written += chunk.len() as u64;
            if written > self.max_bytes {
                return Err(DownloadError::TooLarge(self.max_bytes));
            }
            file.write_all(&chunk).await.map_err(io)?;
        }
        file.flush().await.map_err(io)?;
        file.sync_all().await.map_err(io)?;
        Ok(())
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
}
