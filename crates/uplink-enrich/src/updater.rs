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
//! Both paths follow the same safety rule: download to a temp file in the
//! destination directory, verify it (size, gzip/tar decode, and an actual
//! `maxminddb::Reader` open), then [`std::fs::rename`] over the live path.
//! `rename` is atomic (and overwrites, via `MOVEFILE_REPLACE_EXISTING` on
//! Windows / `rename(2)` on Linux) as long as source and destination are on
//! the same volume, so a crash or failed download can never leave a
//! truncated/corrupt file at the live path.

use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use thiserror::Error;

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
    #[error("filesystem error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Minimum plausible size (bytes) for a decompressed `.mmdb` file. Guards
/// against installing a truncated/empty file that would otherwise pass a
/// naive "did the HTTP request succeed" check.
const MIN_MMDB_SIZE_BYTES: u64 = 1024;

/// DB-IP Lite editions this updater knows how to fetch. Each maps to a
/// `dbip-<edition>-lite-<year>-<month>.mmdb.gz` file at
/// `https://download.db-ip.com/free/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DbIpEdition {
    City,
    Asn,
}

impl DbIpEdition {
    fn slug(self) -> &'static str {
        match self {
            DbIpEdition::City => "city",
            DbIpEdition::Asn => "asn",
        }
    }
}

/// Downloads and atomically installs GeoIP `.mmdb` databases. Stateless
/// aside from the injected [`reqwest::Client`], so callers can share one
/// instance across the monthly DB-IP job and an on-demand GeoLite2 fetch.
pub struct Updater {
    client: reqwest::Client,
}

impl Default for Updater {
    fn default() -> Self {
        Self::new()
    }
}

impl Updater {
    pub fn new() -> Self {
        Self {
            client: reqwest::Client::new(),
        }
    }

    /// Downloads the current month's DB-IP Lite `edition` database and
    /// atomically installs it at `dest_path`. `year_month` is e.g.
    /// `"2026-09"`; callers typically pass the current UTC year-month, but it
    /// is a parameter (rather than computed here) so retries against last
    /// month's still-valid file are possible if the current month's file
    /// isn't published yet.
    pub async fn update_dbip(
        &self,
        edition: DbIpEdition,
        year_month: &str,
        dest_path: &Path,
    ) -> Result<(), UpdaterError> {
        let url = format!(
            "https://download.db-ip.com/free/dbip-{}-lite-{year_month}.mmdb.gz",
            edition.slug()
        );
        let gz_bytes = self.download(&url).await?;
        let mmdb_bytes = gunzip(&gz_bytes)?;
        self.install(&mmdb_bytes, dest_path)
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

        let tar_gz_bytes = self
            .download_authenticated(&tar_gz_url, account_id, license_key)
            .await?;
        let sha256_response = self
            .download_authenticated(&sha256_url, account_id, license_key)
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
        self.install(&mmdb_bytes, dest_path)
    }

    async fn download(&self, url: &str) -> Result<Vec<u8>, UpdaterError> {
        let response = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|source| UpdaterError::Http {
                url: url.to_string(),
                source,
            })?;
        Self::check_status(url, &response)?;
        response
            .bytes()
            .await
            .map(|b| b.to_vec())
            .map_err(|source| UpdaterError::Http {
                url: url.to_string(),
                source,
            })
    }

    async fn download_authenticated(
        &self,
        url: &str,
        account_id: &str,
        license_key: &str,
    ) -> Result<Vec<u8>, UpdaterError> {
        let response = self
            .client
            .get(url)
            .basic_auth(account_id, Some(license_key))
            .send()
            .await
            .map_err(|source| UpdaterError::Http {
                url: url.to_string(),
                source,
            })?;
        Self::check_status(url, &response)?;
        response
            .bytes()
            .await
            .map(|b| b.to_vec())
            .map_err(|source| UpdaterError::Http {
                url: url.to_string(),
                source,
            })
    }

    fn check_status(url: &str, response: &reqwest::Response) -> Result<(), UpdaterError> {
        if response.status().is_success() {
            Ok(())
        } else {
            Err(UpdaterError::HttpStatus {
                url: url.to_string(),
                status: response.status().as_u16(),
            })
        }
    }

    /// Verifies `mmdb_bytes` (size + an actual mmdb open) and atomically
    /// installs it at `dest_path` via a same-directory temp file + rename.
    fn install(&self, mmdb_bytes: &[u8], dest_path: &Path) -> Result<(), UpdaterError> {
        verify_mmdb_bytes(mmdb_bytes)?;

        let dir = dest_path.parent().unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(dir).map_err(|source| UpdaterError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let tmp_path = dir.join(format!(
            ".{}.tmp-{}",
            file_name_or(dest_path),
            uuid::Uuid::new_v4()
        ));

        std::fs::write(&tmp_path, mmdb_bytes).map_err(|source| UpdaterError::Io {
            path: tmp_path.clone(),
            source,
        })?;

        let result = std::fs::rename(&tmp_path, dest_path).map_err(|source| UpdaterError::Io {
            path: dest_path.to_path_buf(),
            source,
        });
        if result.is_err() {
            // Best-effort cleanup; the rename error is the one we surface.
            let _ = std::fs::remove_file(&tmp_path);
        }
        result
    }
}

fn file_name_or(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "download".to_string())
}

/// Decompresses a single-member gzip stream.
fn gunzip(bytes: &[u8]) -> Result<Vec<u8>, UpdaterError> {
    let mut decoder = flate2::read::GzDecoder::new(bytes);
    let mut out = Vec::new();
    decoder.read_to_end(&mut out).map_err(UpdaterError::Gzip)?;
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

/// Size and mmdb-open validation shared by both DB-IP and GeoLite2 installs.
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
    use std::io::Write;

    fn fixture_bytes() -> Vec<u8> {
        std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/GeoLite2-ASN-Test.mmdb"),
        )
        .expect("test fixture should be readable")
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
        let dir = std::env::temp_dir().join(format!("uplink-enrich-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("dbip-city-lite.mmdb");

        // Pre-existing (stale) file at the destination.
        std::fs::write(&dest, b"stale-placeholder").unwrap();

        let updater = Updater::new();
        let bytes = fixture_bytes();
        updater
            .install(&bytes, &dest)
            .expect("install should succeed");

        let installed = std::fs::read(&dest).unwrap();
        assert_eq!(installed, bytes);

        // No leftover temp files after a successful install.
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn install_rejects_invalid_data_without_touching_existing_file() {
        let dir = std::env::temp_dir().join(format!("uplink-enrich-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("dbip-city-lite.mmdb");
        std::fs::write(&dest, b"still-here").unwrap();

        let updater = Updater::new();
        let result = updater.install(&[0u8; 4], &dest);
        assert!(result.is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"still-here");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn gunzip_round_trips_a_gzip_stream() {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(b"hello mmdb").unwrap();
        let gz = encoder.finish().unwrap();
        assert_eq!(gunzip(&gz).unwrap(), b"hello mmdb");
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
        let dir = std::env::temp_dir().join(format!("uplink-enrich-live-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("dbip-city-lite.mmdb");
        let year_month = time::OffsetDateTime::now_utc()
            .format(time::macros::format_description!("[year]-[month]"))
            .unwrap();

        Updater::new()
            .update_dbip(DbIpEdition::City, &year_month, &dest)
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
        let dir = std::env::temp_dir().join(format!("uplink-enrich-live-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("geolite2-asn.mmdb");

        Updater::new()
            .update_geolite2("GeoLite2-ASN", &account_id, &license_key, &dest)
            .await
            .expect("live GeoLite2 download should succeed");

        maxminddb::Reader::open_readfile(&dest).expect("installed file should be a valid mmdb");
        std::fs::remove_dir_all(&dir).ok();
    }
}
