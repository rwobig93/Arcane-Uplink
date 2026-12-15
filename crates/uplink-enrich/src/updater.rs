//! Downloads and atomically installs GeoIP `.mmdb` databases:
//!
//! - [`Updater::update_dbip`] fetches the monthly DB-IP Lite release (CC BY
//!   4.0, bundled/auto-updated - see `assets/geoip/README.md`) from
//!   `download.db-ip.com`.
//! - [`Updater::update_geolite2`] optionally fetches a MaxMind GeoLite2
//!   database using a **user-supplied** license key. The result is written
//!   wherever the caller points it (never into this repository or a release
//!   artifact) - MaxMind's EULA forbids redistribution, so GeoLite2 data must
//!   only ever exist on the end user's own machine, fetched with their own
//!   key.
//!
//! Every request goes through a [`Download`] (HTTPS only, size capped), so
//! callers can supply their own HTTP client and tests a fake transport.
//! Both paths follow the same safety rule: download to a temp file in the
//! destination directory, verify it (size, gzip/tar decode, and an actual
//! `maxminddb::Reader` open), then [`std::fs::rename`] it into place. A
//! same-volume rename is atomic, so a crash or failed download can never
//! leave a truncated/corrupt file under a database name.
//!
//! DB-IP releases are renamed to a new `<name>-<version>.mmdb`
//! ([`crate::versioned`]) rather than over the file in use: that file is
//! memory-mapped, must never change while mapped, and on Windows cannot be
//! replaced by a rename at all. Whoever loads the new version removes the
//! older ones. GeoLite2 still renames over the caller's path, which fails on
//! Windows while that path is mapped and never alters the mapped file.

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use maxminddb::geoip2;
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::io::AsyncWriteExt;

use crate::geoip::{GeoIpDatabase, GeoIpError};
use crate::versioned::VersionedDatabase;

#[derive(Debug, Error)]
pub enum UpdaterError {
    #[error("HTTP request to {url} failed: {source}")]
    Http {
        url: String,
        #[source]
        source: reqwest::Error,
    },
    #[error("unexpected HTTP status {status} downloading {url}")]
    HttpStatus { url: String, status: u16 },
    #[error("refusing to download {url}: only HTTPS is allowed")]
    InsecureUrl { url: String },
    #[error("no HTTP client is available: {0}")]
    Unavailable(String),
    #[error("download exceeds the {limit}-byte limit")]
    TooLarge { limit: u64 },
    #[error(
        "downloaded file is smaller than the minimum expected size ({actual} < {minimum} bytes)"
    )]
    TooSmall { actual: u64, minimum: u64 },
    #[error("checksum mismatch: expected {expected}, got {actual}")]
    ChecksumMismatch { expected: String, actual: String },
    #[error("gzip decompression failed: {0}")]
    Gzip(#[source] std::io::Error),
    #[error("tar extraction failed: {0}")]
    Tar(#[source] std::io::Error),
    #[error("no .mmdb entry found inside downloaded tar archive")]
    NoMmdbInArchive,
    #[error("downloaded file failed mmdb validation: {0}")]
    InvalidMmdb(#[source] maxminddb::MaxMindDbError),
    #[error("downloaded database failed a test lookup: {0}")]
    SanityLookup(#[source] maxminddb::MaxMindDbError),
    #[error("filesystem error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

impl UpdaterError {
    fn io(path: &Path) -> impl FnOnce(std::io::Error) -> Self + '_ {
        move |source| Self::Io {
            path: path.to_path_buf(),
            source,
        }
    }

    /// True for an HTTP 404, which DB-IP answers until a month's release is
    /// published.
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::HttpStatus { status: 404, .. })
    }
}

/// Minimum plausible size (bytes) for a decompressed `.mmdb` file. Guards
/// against installing a truncated/empty file that would otherwise pass a
/// naive "did the HTTP request succeed" check.
const MIN_MMDB_SIZE_BYTES: u64 = 1024;

const MIB: u64 = 1024 * 1024;

/// Largest compressed archive accepted from a download.
pub const MAX_DOWNLOAD_BYTES: u64 = 256 * MIB;

/// Largest decompressed `.mmdb` accepted; bounds a hostile gzip stream.
pub const MAX_MMDB_BYTES: u64 = 512 * MIB;

/// Largest checksum file accepted from MaxMind.
const MAX_CHECKSUM_BYTES: u64 = 4096;

/// Address looked up in a freshly downloaded database before it is installed.
/// A miss is fine; a decode error means the file is not the database it
/// claims to be.
const SANITY_PROBE: IpAddr = IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1));

/// DB-IP Lite editions this updater knows how to fetch. Each maps to a
/// `dbip-<edition>-lite-<year>-<month>.mmdb.gz` file at
/// `https://download.db-ip.com/free/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DbIpEdition {
    City,
    Asn,
}

impl DbIpEdition {
    pub const ALL: [Self; 2] = [Self::City, Self::Asn];

    fn slug(self) -> &'static str {
        match self {
            DbIpEdition::City => "city",
            DbIpEdition::Asn => "asn",
        }
    }

    /// Base name of the installed database files: `<stem>-<version>.mmdb`,
    /// or `<stem>.mmdb` from releases before databases were versioned.
    pub const fn stem(self) -> &'static str {
        match self {
            DbIpEdition::City => "dbip-city-lite",
            DbIpEdition::Asn => "dbip-asn-lite",
        }
    }

    /// The unversioned file name earlier releases installed; still loaded
    /// until a versioned install supersedes it.
    pub const fn legacy_file_name(self) -> &'static str {
        match self {
            DbIpEdition::City => "dbip-city-lite.mmdb",
            DbIpEdition::Asn => "dbip-asn-lite.mmdb",
        }
    }

    /// This edition's database files in the geoip directory `dir`.
    pub fn database(self, dir: &Path) -> VersionedDatabase {
        VersionedDatabase::new(dir, self.stem())
    }

    /// Download URL of the release for `year_month` (e.g. `"2026-09"`).
    pub fn url(self, year_month: &str) -> String {
        format!(
            "https://download.db-ip.com/free/dbip-{}-lite-{year_month}.mmdb.gz",
            self.slug()
        )
    }

    fn sanity_lookup<S: AsRef<[u8]>>(
        self,
        reader: &maxminddb::Reader<S>,
    ) -> Result<(), UpdaterError> {
        let result = reader
            .lookup(SANITY_PROBE)
            .map_err(UpdaterError::SanityLookup)?;
        match self {
            DbIpEdition::City => result.decode::<geoip2::City>().map(drop),
            DbIpEdition::Asn => result.decode::<geoip2::Asn>().map(drop),
        }
        .map_err(UpdaterError::SanityLookup)
    }
}

/// `"YYYY-MM"` of `date`'s DB-IP release, then the month before, for when
/// the current month is not published yet.
pub fn dbip_release_months(date: time::Date) -> [String; 2] {
    let format = time::macros::format_description!("[year]-[month]");
    let previous = date
        .replace_day(1)
        .ok()
        .and_then(time::Date::previous_day)
        .unwrap_or(date);
    [date, previous].map(|d| d.format(&format).unwrap_or_default())
}

/// How long ago the file at `path` was last written. `None` when it is
/// absent or the modification time is unavailable.
pub fn database_age(path: &Path) -> Option<Duration> {
    let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok()?;
    Some(
        SystemTime::now()
            .duration_since(modified)
            .unwrap_or_default(),
    )
}

/// True when `path` is absent or older than `max_age`. A present file whose
/// age is unknown counts as current, so it is not re-downloaded on every
/// check.
pub fn needs_refresh(path: &Path, max_age: Duration) -> bool {
    !path.is_file() || database_age(path).is_some_and(|age| age > max_age)
}

/// One GET request.
#[derive(Debug, Clone, Copy)]
pub struct DownloadRequest<'a> {
    pub url: &'a str,
    /// `(user, password)` for HTTP basic authentication.
    pub basic_auth: Option<(&'a str, &'a str)>,
}

impl<'a> DownloadRequest<'a> {
    pub fn new(url: &'a str) -> Self {
        Self {
            url,
            basic_auth: None,
        }
    }
}

/// The transport behind [`Updater`].
#[async_trait]
pub trait Download: Send + Sync {
    /// Streams the response body into a new file at `dest`, failing once more
    /// than `max_bytes` arrive. Leaves cleanup of `dest` to the caller.
    async fn download_to(
        &self,
        request: DownloadRequest<'_>,
        dest: &Path,
        max_bytes: u64,
    ) -> Result<(), UpdaterError>;
}

/// [`Download`] over a `reqwest` client. Only `https://` URLs are fetched;
/// build the client with `https_only(true)` so redirects stay on HTTPS too.
pub struct HttpsDownload {
    client: reqwest::Client,
}

impl HttpsDownload {
    pub fn new(client: reqwest::Client) -> Self {
        Self { client }
    }

    /// The streaming GET shared with callers that hold their own client.
    pub async fn fetch(
        client: &reqwest::Client,
        request: DownloadRequest<'_>,
        dest: &Path,
        max_bytes: u64,
    ) -> Result<(), UpdaterError> {
        let url = request.url;
        if !url.starts_with("https://") {
            return Err(UpdaterError::InsecureUrl { url: url.into() });
        }
        let http = |source: reqwest::Error| UpdaterError::Http {
            url: url.to_string(),
            source: source.without_url(),
        };
        let mut builder = client.get(url);
        if let Some((user, password)) = request.basic_auth {
            builder = builder.basic_auth(user, Some(password));
        }
        let mut response = builder.send().await.map_err(http)?;
        if !response.status().is_success() {
            return Err(UpdaterError::HttpStatus {
                url: url.to_string(),
                status: response.status().as_u16(),
            });
        }
        if response.content_length().is_some_and(|len| len > max_bytes) {
            return Err(UpdaterError::TooLarge { limit: max_bytes });
        }
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dest)
            .await
            .map_err(UpdaterError::io(dest))?;
        let mut written: u64 = 0;
        while let Some(chunk) = response.chunk().await.map_err(http)? {
            written += chunk.len() as u64;
            if written > max_bytes {
                return Err(UpdaterError::TooLarge { limit: max_bytes });
            }
            file.write_all(&chunk)
                .await
                .map_err(UpdaterError::io(dest))?;
        }
        file.flush().await.map_err(UpdaterError::io(dest))?;
        file.sync_all().await.map_err(UpdaterError::io(dest))
    }
}

#[async_trait]
impl Download for HttpsDownload {
    async fn download_to(
        &self,
        request: DownloadRequest<'_>,
        dest: &Path,
        max_bytes: u64,
    ) -> Result<(), UpdaterError> {
        Self::fetch(&self.client, request, dest, max_bytes).await
    }
}

/// A file beside the destination that is removed on drop unless kept.
struct TempPath(Option<PathBuf>);

impl TempPath {
    fn beside(dest: &Path, tag: &str) -> Self {
        let dir = dest.parent().unwrap_or_else(|| Path::new("."));
        Self(Some(dir.join(format!(
            ".{}.{tag}-{}",
            file_name_or(dest),
            uuid::Uuid::new_v4()
        ))))
    }

    fn path(&self) -> &Path {
        self.0.as_deref().unwrap_or_else(|| Path::new(""))
    }

    fn keep(mut self) {
        self.0 = None;
    }
}

impl Drop for TempPath {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Downloads and atomically installs GeoIP `.mmdb` databases. Stateless
/// aside from the injected [`Download`], so callers can share one instance
/// across the monthly DB-IP job and an on-demand GeoLite2 fetch.
pub struct Updater {
    downloader: Arc<dyn Download>,
}

impl Default for Updater {
    fn default() -> Self {
        Self::new()
    }
}

impl Updater {
    /// Uses a default HTTPS-only `reqwest` client. Panics when no TLS client
    /// can be built; callers that must not panic use [`Self::with_downloader`].
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .https_only(true)
            .build()
            .expect("an HTTPS client can be built");
        Self::with_downloader(Arc::new(HttpsDownload::new(client)))
    }

    pub fn with_downloader(downloader: Arc<dyn Download>) -> Self {
        Self { downloader }
    }

    /// Downloads the DB-IP Lite `edition` release for `year_month` (e.g.
    /// `"2026-09"`) and installs it in the geoip directory `dir` as a new
    /// version ([`DbIpEdition::database`]), returning its path. The gzip is
    /// streamed to a temp file, decompressed to a second temp file, opened as
    /// an mmdb and given a test lookup before the rename; any failure leaves
    /// the installed versions untouched. Older versions stay until the caller
    /// has loaded the new one and removes them
    /// ([`VersionedDatabase::remove_older_than`]). `year_month` is a
    /// parameter (rather than computed here) so a caller can fall back to
    /// last month's release when the current one isn't published yet.
    pub async fn update_dbip(
        &self,
        edition: DbIpEdition,
        year_month: &str,
        dir: &Path,
    ) -> Result<PathBuf, UpdaterError> {
        let url = edition.url(year_month);
        std::fs::create_dir_all(dir).map_err(UpdaterError::io(dir))?;
        let database = edition.database(dir);
        let archive = TempPath::beside(&database.legacy_path(), "download");
        self.downloader
            .download_to(
                DownloadRequest::new(&url),
                archive.path(),
                MAX_DOWNLOAD_BYTES,
            )
            .await?;
        let archive_path = archive.path().to_path_buf();
        tokio::task::spawn_blocking(move || install_gzip_file(&archive_path, edition, &database))
            .await
            .map_err(|err| UpdaterError::Io {
                path: dir.to_path_buf(),
                source: std::io::Error::other(err.to_string()),
            })?
    }

    /// Downloads a MaxMind GeoLite2 `edition_id` (e.g. `"GeoLite2-City"`,
    /// `"GeoLite2-ASN"`) database using the caller-supplied `account_id`/
    /// `license_key`, verifying it against MaxMind's published SHA-256
    /// before atomically installing it at `dest_path`.
    ///
    /// Callers must never bundle the resulting file with the app or check it
    /// into this repository - GeoLite2's EULA forbids redistribution. This
    /// method exists purely to let a user fetch their own copy at runtime.
    pub async fn update_geolite2(
        &self,
        edition_id: &str,
        account_id: &str,
        license_key: &str,
        dest_path: &Path,
    ) -> Result<(), UpdaterError> {
        let base = format!("https://download.maxmind.com/geoip/databases/{edition_id}/download");
        let tar_gz_url = format!("{base}?suffix=tar.gz");
        let sha256_url = format!("{base}?suffix=tar.gz.sha256");
        let auth = Some((account_id, license_key));

        ensure_parent_dir(dest_path)?;
        let tar_gz_bytes = self
            .download_bytes(&tar_gz_url, auth, dest_path, MAX_DOWNLOAD_BYTES)
            .await?;
        let sha256_response = self
            .download_bytes(&sha256_url, auth, dest_path, MAX_CHECKSUM_BYTES)
            .await?;
        let expected_sha256 = parse_sha256sum_line(&sha256_response);

        let actual_sha256 = hex_sha256(&tar_gz_bytes);
        if actual_sha256 != expected_sha256 {
            return Err(UpdaterError::ChecksumMismatch {
                expected: expected_sha256,
                actual: actual_sha256,
            });
        }

        let tar_bytes = gunzip(&tar_gz_bytes)?;
        let mmdb_bytes = extract_mmdb_from_tar(&tar_bytes)?;
        install_bytes(&mmdb_bytes, dest_path)
    }

    /// Downloads `url` through a temp file beside `dest_path` and reads it
    /// back.
    async fn download_bytes(
        &self,
        url: &str,
        basic_auth: Option<(&str, &str)>,
        dest_path: &Path,
        max_bytes: u64,
    ) -> Result<Vec<u8>, UpdaterError> {
        let temp = TempPath::beside(dest_path, "download");
        self.downloader
            .download_to(DownloadRequest { url, basic_auth }, temp.path(), max_bytes)
            .await?;
        tokio::fs::read(temp.path())
            .await
            .map_err(UpdaterError::io(temp.path()))
    }
}

fn ensure_parent_dir(dest_path: &Path) -> Result<(), UpdaterError> {
    let dir = dest_path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir).map_err(UpdaterError::io(dir))
}

/// Decompresses `archive` into `database`'s directory, verifies it as an
/// `edition` database and renames it to the next version. The staged file is
/// complete, synced and no longer mapped by the time it gets a version name,
/// and nothing writes to it afterwards.
fn install_gzip_file(
    archive: &Path,
    edition: DbIpEdition,
    database: &VersionedDatabase,
) -> Result<PathBuf, UpdaterError> {
    let staged = TempPath::beside(&database.legacy_path(), "tmp");
    gunzip_file(archive, staged.path(), MAX_MMDB_BYTES)?;
    verify_mmdb_file(staged.path(), edition)?;
    let dest = database.version_path(database.next_version());
    std::fs::rename(staged.path(), &dest).map_err(UpdaterError::io(&dest))?;
    staged.keep();
    Ok(dest)
}

/// Streams the gzip at `src` into a new file at `dest`, failing past
/// `max_bytes` of output.
fn gunzip_file(src: &Path, dest: &Path, max_bytes: u64) -> Result<(), UpdaterError> {
    let input = std::fs::File::open(src).map_err(UpdaterError::io(src))?;
    let mut decoder = flate2::read::GzDecoder::new(std::io::BufReader::new(input));
    let mut output = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)
        .map_err(UpdaterError::io(dest))?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut written: u64 = 0;
    loop {
        let read = decoder.read(&mut buf).map_err(UpdaterError::Gzip)?;
        if read == 0 {
            break;
        }
        written += read as u64;
        if written > max_bytes {
            return Err(UpdaterError::TooLarge { limit: max_bytes });
        }
        output
            .write_all(&buf[..read])
            .map_err(UpdaterError::io(dest))?;
    }
    output.sync_all().map_err(UpdaterError::io(dest))
}

/// Size check, an mmdb open and a test lookup decoded as `edition`'s record.
/// The file is mapped rather than read so verifying a large database does
/// not briefly double the heap; the mapping is gone when this returns.
fn verify_mmdb_file(path: &Path, edition: DbIpEdition) -> Result<(), UpdaterError> {
    let actual = std::fs::metadata(path)
        .map_err(UpdaterError::io(path))?
        .len();
    if actual < MIN_MMDB_SIZE_BYTES {
        return Err(UpdaterError::TooSmall {
            actual,
            minimum: MIN_MMDB_SIZE_BYTES,
        });
    }
    let database = GeoIpDatabase::open(path).map_err(|err| match err {
        GeoIpError::Open { source, .. } => UpdaterError::InvalidMmdb(source),
    })?;
    edition.sanity_lookup(database.reader())
}

/// Verifies `mmdb_bytes` (size + an actual mmdb open) and atomically
/// installs it at `dest_path` via a same-directory temp file + rename.
fn install_bytes(mmdb_bytes: &[u8], dest_path: &Path) -> Result<(), UpdaterError> {
    verify_mmdb_bytes(mmdb_bytes)?;
    ensure_parent_dir(dest_path)?;
    let staged = TempPath::beside(dest_path, "tmp");
    std::fs::write(staged.path(), mmdb_bytes).map_err(UpdaterError::io(staged.path()))?;
    std::fs::rename(staged.path(), dest_path).map_err(UpdaterError::io(dest_path))?;
    staged.keep();
    Ok(())
}

fn file_name_or(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "download".to_string())
}

/// Decompresses a single-member gzip stream.
fn gunzip(bytes: &[u8]) -> Result<Vec<u8>, UpdaterError> {
    let mut decoder = flate2::read::GzDecoder::new(bytes).take(MAX_MMDB_BYTES * 2 + 1);
    let mut out = Vec::new();
    decoder.read_to_end(&mut out).map_err(UpdaterError::Gzip)?;
    if out.len() as u64 > MAX_MMDB_BYTES * 2 {
        return Err(UpdaterError::TooLarge {
            limit: MAX_MMDB_BYTES * 2,
        });
    }
    Ok(out)
}

/// Finds the first `.mmdb` entry inside a tar archive (MaxMind's GeoLite2
/// tarballs contain one directory with the `.mmdb` file plus licence/readme
/// text files).
fn extract_mmdb_from_tar(tar_bytes: &[u8]) -> Result<Vec<u8>, UpdaterError> {
    let mut archive = tar::Archive::new(tar_bytes);
    for entry in archive.entries().map_err(UpdaterError::Tar)? {
        let mut entry = entry.map_err(UpdaterError::Tar)?;
        let path = entry.path().map_err(UpdaterError::Tar)?.into_owned();
        if path.extension().and_then(|e| e.to_str()) == Some("mmdb") {
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf).map_err(UpdaterError::Tar)?;
            return Ok(buf);
        }
    }
    Err(UpdaterError::NoMmdbInArchive)
}

fn hex_sha256(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Parses MaxMind's `sha256sum`-style checksum file (`<hex>  <filename>`),
/// returning just the hex digest.
fn parse_sha256sum_line(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// Size and mmdb-open validation for an in-memory database.
fn verify_mmdb_bytes(bytes: &[u8]) -> Result<(), UpdaterError> {
    let actual = bytes.len() as u64;
    if actual < MIN_MMDB_SIZE_BYTES {
        return Err(UpdaterError::TooSmall {
            actual,
            minimum: MIN_MMDB_SIZE_BYTES,
        });
    }
    maxminddb::Reader::from_source(bytes.to_vec()).map_err(UpdaterError::InvalidMmdb)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures")
                .join(name),
        )
        .expect("test fixture should be readable")
    }

    fn fixture_bytes() -> Vec<u8> {
        fixture("GeoLite2-ASN-Test.mmdb")
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    /// Serves fixed bytes for every URL and records what was asked for.
    struct Served {
        body: Vec<u8>,
        urls: parking_lot::Mutex<Vec<String>>,
    }

    #[async_trait]
    impl Download for Served {
        async fn download_to(
            &self,
            request: DownloadRequest<'_>,
            dest: &Path,
            max_bytes: u64,
        ) -> Result<(), UpdaterError> {
            self.urls.lock().push(request.url.to_string());
            if self.body.len() as u64 > max_bytes {
                return Err(UpdaterError::TooLarge { limit: max_bytes });
            }
            std::fs::write(dest, &self.body).map_err(UpdaterError::io(dest))
        }
    }

    fn serving(body: Vec<u8>) -> (Arc<Served>, Updater) {
        let served = Arc::new(Served {
            body,
            urls: parking_lot::Mutex::new(Vec::new()),
        });
        (served.clone(), Updater::with_downloader(served))
    }

    fn leftovers(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with('.'))
            .collect()
    }

    fn test_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("uplink-enrich-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn verify_mmdb_bytes_accepts_a_real_test_fixture() {
        verify_mmdb_bytes(&fixture_bytes()).expect("fixture should pass validation");
    }

    #[test]
    fn verify_mmdb_bytes_rejects_too_small_files() {
        let err = verify_mmdb_bytes(&[0u8; 10]).unwrap_err();
        assert!(matches!(err, UpdaterError::TooSmall { .. }));
    }

    #[test]
    fn verify_mmdb_bytes_rejects_garbage_that_is_large_enough() {
        let garbage = vec![0x42u8; MIN_MMDB_SIZE_BYTES as usize + 1];
        let err = verify_mmdb_bytes(&garbage).unwrap_err();
        assert!(matches!(err, UpdaterError::InvalidMmdb(_)));
    }

    #[test]
    fn install_is_atomic_and_overwrites_an_existing_file() {
        let dir = test_dir();
        let dest = dir.join("dbip-city-lite.mmdb");

        // Pre-existing (stale) file at the destination.
        std::fs::write(&dest, b"stale-placeholder").unwrap();

        let bytes = fixture_bytes();
        install_bytes(&bytes, &dest).expect("install should succeed");

        let installed = std::fs::read(&dest).unwrap();
        assert_eq!(installed, bytes);
        assert!(leftovers(&dir).is_empty());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn install_rejects_invalid_data_without_touching_existing_file() {
        let dir = test_dir();
        let dest = dir.join("dbip-city-lite.mmdb");
        std::fs::write(&dest, b"still-here").unwrap();

        let result = install_bytes(&[0u8; 4], &dest);
        assert!(result.is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"still-here");

        std::fs::remove_dir_all(&dir).ok();
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[tokio::test]
    async fn update_dbip_installs_a_verified_download_as_a_new_version_and_cleans_up() {
        let dir = test_dir();
        let city = fixture("GeoIP2-City-Test.mmdb");
        let (served, updater) = serving(gzip(&city));

        let installed = updater
            .update_dbip(DbIpEdition::City, "2026-09", &dir)
            .await
            .expect("a valid database installs");

        assert_eq!(std::fs::read(&installed).unwrap(), city);
        let database = DbIpEdition::City.database(&dir);
        let version = database.version_of(&installed).expect("a versioned name");
        assert!(version > crate::versioned::LEGACY_VERSION);
        assert_eq!(installed, database.version_path(version));
        assert_eq!(
            *served.urls.lock(),
            ["https://download.db-ip.com/free/dbip-city-lite-2026-09.mmdb.gz"]
        );
        assert!(leftovers(&dir).is_empty(), "{:?}", leftovers(&dir));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The database in use is mapped. An update must neither write to it nor
    /// need to replace it, which on Windows would fail while it is mapped.
    #[tokio::test]
    async fn update_dbip_succeeds_while_the_current_version_is_mapped() {
        let dir = test_dir();
        let (_, updater) = serving(gzip(&fixture("GeoIP2-City-Test.mmdb")));
        let first = updater
            .update_dbip(DbIpEdition::City, "2026-09", &dir)
            .await
            .unwrap();
        let before = std::fs::read(&first).unwrap();
        let mapped = crate::GeoIpResolver::open_partial(Some(&first), None).unwrap();

        let second = updater
            .update_dbip(DbIpEdition::City, "2026-10", &dir)
            .await
            .expect("an update installs beside the mapped version");

        let database = DbIpEdition::City.database(&dir);
        assert!(database.version_of(&second) > database.version_of(&first));
        assert_eq!(std::fs::read(&first).unwrap(), before);
        assert!(mapped
            .lookup("89.160.20.112".parse().unwrap())
            .city
            .is_some());
        assert_eq!(
            database.open_newest().unwrap().unwrap().installed.path,
            second
        );
        drop(mapped);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn update_dbip_keeps_the_installed_version_when_the_download_is_not_a_database() {
        let dir = test_dir();
        let current = DbIpEdition::Asn.database(&dir).version_path(5);
        std::fs::write(&current, b"old").unwrap();
        let (_, updater) = serving(gzip(&[0x42u8; 4096]));

        let err = updater
            .update_dbip(DbIpEdition::Asn, "2026-09", &dir)
            .await
            .unwrap_err();

        assert!(matches!(err, UpdaterError::InvalidMmdb(_)), "{err}");
        assert_eq!(std::fs::read(&current).unwrap(), b"old");
        assert_eq!(names(&dir), ["dbip-asn-lite-5.mmdb"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn update_dbip_rejects_a_body_that_is_not_gzip() {
        let dir = test_dir();
        let (_, updater) = serving(fixture_bytes());

        let err = updater
            .update_dbip(DbIpEdition::Asn, "2026-09", &dir)
            .await
            .unwrap_err();

        assert!(matches!(err, UpdaterError::Gzip(_)), "{err}");
        assert!(names(&dir).is_empty(), "{:?}", names(&dir));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn gunzip_file_stops_at_the_output_cap() {
        let dir = test_dir();
        let src = dir.join("in.gz");
        std::fs::write(&src, gzip(&vec![0u8; 10_000])).unwrap();
        let err = gunzip_file(&src, &dir.join("out"), 4096).unwrap_err();
        assert!(matches!(err, UpdaterError::TooLarge { limit: 4096 }));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn https_download_refuses_plain_http_without_a_request() {
        let dir = test_dir();
        let err = HttpsDownload::fetch(
            &reqwest::Client::new(),
            DownloadRequest::new("http://download.db-ip.com/free/x.mmdb.gz"),
            &dir.join("x"),
            1024,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, UpdaterError::InsecureUrl { .. }));
        assert!(!dir.join("x").exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn release_months_fall_back_across_a_year_boundary() {
        let date = time::macros::date!(2027 - 01 - 01);
        assert_eq!(dbip_release_months(date), ["2027-01", "2026-12"]);
        let date = time::macros::date!(2026 - 03 - 31);
        assert_eq!(dbip_release_months(date), ["2026-03", "2026-02"]);
    }

    #[test]
    fn refresh_is_needed_for_missing_or_old_files_only() {
        let dir = test_dir();
        let path = dir.join("db.mmdb");
        assert!(needs_refresh(&path, Duration::from_secs(60)));
        assert_eq!(database_age(&path), None);

        std::fs::write(&path, b"x").unwrap();
        assert!(!needs_refresh(&path, Duration::from_secs(60)));

        let old = SystemTime::now() - Duration::from_secs(3_600);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert!(database_age(&path).unwrap() >= Duration::from_secs(3_600));
        assert!(needs_refresh(&path, Duration::from_secs(60)));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn gunzip_round_trips_a_gzip_stream() {
        assert_eq!(gunzip(&gzip(b"hello mmdb")).unwrap(), b"hello mmdb");
    }

    #[test]
    fn parse_sha256sum_line_extracts_hex_digest() {
        assert_eq!(
            parse_sha256sum_line(b"deadbeef  GeoLite2-City_20260901.tar.gz\n"),
            "deadbeef"
        );
    }

    // Network-dependent: hits the real DB-IP CDN. Run explicitly with
    // `cargo test -p uplink-enrich -- --ignored update_dbip_city_downloads_a_real_database`.
    #[tokio::test]
    #[ignore = "performs a real network request against download.db-ip.com"]
    async fn update_dbip_city_downloads_a_real_database() {
        let dir = test_dir();
        let [year_month, _] = dbip_release_months(time::OffsetDateTime::now_utc().date());

        let dest = Updater::new()
            .update_dbip(DbIpEdition::City, &year_month, &dir)
            .await
            .expect("live DB-IP download should succeed");

        maxminddb::Reader::open_readfile(&dest).expect("installed file should be a valid mmdb");
        std::fs::remove_dir_all(&dir).ok();
    }

    // Network-dependent and requires a real MaxMind account/license key via
    // env vars; skipped unless explicitly run.
    #[tokio::test]
    #[ignore = "performs a real network request against download.maxmind.com and requires a licence key"]
    async fn update_geolite2_downloads_with_a_real_license_key() {
        let account_id = std::env::var("MAXMIND_ACCOUNT_ID").expect("MAXMIND_ACCOUNT_ID not set");
        let license_key =
            std::env::var("MAXMIND_LICENSE_KEY").expect("MAXMIND_LICENSE_KEY not set");
        let dir = test_dir();
        let dest = dir.join("geolite2-asn.mmdb");

        Updater::new()
            .update_geolite2("GeoLite2-ASN", &account_id, &license_key, &dest)
            .await
            .expect("live GeoLite2 download should succeed");

        maxminddb::Reader::open_readfile(&dest).expect("installed file should be a valid mmdb");
        std::fs::remove_dir_all(&dir).ok();
    }
}
