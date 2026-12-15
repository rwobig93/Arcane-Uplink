//! GeoIP/ASN resolution over local MaxMind-DB-format (`.mmdb`) files.
//!
//! Two data sources are supported for the same [`GeoIpResolver`]:
//!
//! - The bundled DB-IP Lite City and ASN databases (CC BY 4.0 - see
//!   [`DBIP_ATTRIBUTION_TEXT`]/[`DBIP_ATTRIBUTION_HTML`] for the attribution
//!   the About page must surface). These are never checked into
//!   the repository (see `assets/geoip/README.md`); [`crate::updater`] fetches
//!   them at install/update time.
//! - An optional user-supplied MaxMind GeoLite2 database, downloaded via the
//!   user's own MaxMind license key (see [`crate::updater::Updater`]). A
//!   GeoLite2 `.mmdb` file must never be bundled with the app or committed to
//!   this repository - MaxMind's EULA forbids redistribution.
//!
//! Both are read with the same [`maxminddb::Reader`], since DB-IP Lite and
//! GeoLite2/GeoIP2 both use the MaxMind DB binary format with compatible
//! field names (this crate decodes them via `maxminddb::geoip2::{City,Asn}`).
//!
//! Databases are memory-mapped ([`GeoIpDatabase`]), so the ~100+ MB City
//! file is backed by the page cache instead of private heap. That is only
//! sound while a mapped file is never written to or truncated, which is why
//! updates install each release under a new name (see [`crate::versioned`]).

use std::net::IpAddr;
use std::path::Path;

use maxminddb::{geoip2, Mmap, Reader};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Plain-text attribution DB-IP Lite's CC BY 4.0 licence requires. The
/// app shell surfaces this verbatim on the About page; this crate only
/// owns the string, not its placement.
pub const DBIP_ATTRIBUTION_TEXT: &str = "IP Geolocation by DB-IP (https://db-ip.com), CC BY 4.0";

/// HTML variant of [`DBIP_ATTRIBUTION_TEXT`], matching the exact snippet
/// requested at <https://db-ip.com/db/lite.php>, for callers that render the
/// About page as HTML.
pub const DBIP_ATTRIBUTION_HTML: &str =
    r#"<a href="https://db-ip.com">IP Geolocation by DB-IP</a>"#;

/// Error returned by [`GeoIpResolver::open`] and related constructors.
#[derive(Debug, Error)]
pub enum GeoIpError {
    #[error("failed to open mmdb file at {path}: {source}")]
    Open {
        path: String,
        #[source]
        source: maxminddb::MaxMindDbError,
    },
}

/// Country-level geolocation data for a single IP.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CountryInfo {
    /// ISO 3166-1 alpha-2 country code (e.g. `"US"`).
    pub iso_code: Option<String>,
    /// English country name, when present in the database.
    pub name: Option<String>,
}

/// City-level geolocation data for a single IP. `country` is populated
/// alongside `city`/`name` whenever the underlying database has it, so
/// callers needing only country data can ignore the rest.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CityInfo {
    pub country: CountryInfo,
    pub city_name: Option<String>,
    /// Approximate latitude of the city, when the database carries a
    /// location. `None` means unknown - never `0.0`, which is a real
    /// position in the Gulf of Guinea.
    pub latitude: Option<f64>,
    /// Approximate longitude, on the same terms as [`Self::latitude`].
    pub longitude: Option<f64>,
}

/// ASN/organization data for a single IP.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AsnInfo {
    pub asn: Option<u32>,
    pub organization: Option<String>,
}

/// Combined result of a [`GeoIpResolver::lookup`] call. Every field is
/// independently optional: a database may be absent (not yet downloaded), or
/// present but have no record for a given address.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GeoIpRecord {
    pub city: Option<CityInfo>,
    pub asn: Option<AsnInfo>,
}

/// One memory-mapped `.mmdb` file.
pub struct GeoIpDatabase {
    reader: Reader<Mmap>,
}

impl GeoIpDatabase {
    /// Maps the database at `path`.
    ///
    /// # File rule
    ///
    /// The file must not be written to or truncated while the returned value
    /// (or a resolver holding it) is alive. Files installed by
    /// [`crate::updater::Updater::update_dbip`] meet this: each is written
    /// once under a temporary name, synced, validated and then renamed to a
    /// version name no later install reuses, and superseded versions are only
    /// ever unlinked. Anything else that writes into a geoip directory must
    /// follow the same rule: add a new file, never overwrite one in place.
    pub fn open(path: &Path) -> Result<Self, GeoIpError> {
        // SAFETY: `open_mmap` requires that the file is not modified or
        // truncated while it is mapped. Databases are only ever created whole
        // under a fresh name and never written again (the file rule above and
        // `crate::versioned`): an update adds a new version, and old versions
        // are removed by unlinking, which leaves an existing mapping intact on
        // Linux and fails on Windows while the file is still mapped.
        let reader = unsafe { Reader::open_mmap(path) }.map_err(|source| GeoIpError::Open {
            path: path.display().to_string(),
            source,
        })?;
        Ok(Self { reader })
    }

    pub(crate) fn reader(&self) -> &Reader<Mmap> {
        &self.reader
    }
}

/// Resolves an [`IpAddr`] to city/country and ASN/organization data by
/// looking it up in one or two local `.mmdb` files. Either database may be
/// absent (e.g. before the first update runs); lookups against a missing
/// database simply return `None` for that part of [`GeoIpRecord`] rather
/// than erroring.
pub struct GeoIpResolver {
    city_db: Option<GeoIpDatabase>,
    asn_db: Option<GeoIpDatabase>,
}

impl GeoIpResolver {
    /// Opens a resolver with both databases present. The files are mapped
    /// and must follow the rule in [`GeoIpDatabase::open`].
    pub fn open(city_db_path: &Path, asn_db_path: &Path) -> Result<Self, GeoIpError> {
        Ok(Self {
            city_db: Some(GeoIpDatabase::open(city_db_path)?),
            asn_db: Some(GeoIpDatabase::open(asn_db_path)?),
        })
    }

    /// Opens a resolver with independently-optional database paths. Useful
    /// on first run, before the bundled DB-IP Lite files have been fetched by
    /// [`crate::updater::Updater`], or when only one of city/ASN data is
    /// available. The files are mapped as in [`GeoIpDatabase::open`].
    pub fn open_partial(
        city_db_path: Option<&Path>,
        asn_db_path: Option<&Path>,
    ) -> Result<Self, GeoIpError> {
        Ok(Self {
            city_db: city_db_path.map(GeoIpDatabase::open).transpose()?,
            asn_db: asn_db_path.map(GeoIpDatabase::open).transpose()?,
        })
    }

    /// A resolver over databases the caller has already opened.
    pub fn from_databases(city_db: Option<GeoIpDatabase>, asn_db: Option<GeoIpDatabase>) -> Self {
        Self { city_db, asn_db }
    }

    /// A resolver with no databases loaded at all; every [`Self::lookup`]
    /// call returns an empty [`GeoIpRecord`]. Useful as a safe default before
    /// any database has been downloaded.
    pub fn empty() -> Self {
        Self {
            city_db: None,
            asn_db: None,
        }
    }

    /// Looks up `ip` in whichever databases are loaded. Never fails: a
    /// database miss, or an absent database, simply leaves the corresponding
    /// field `None`.
    pub fn lookup(&self, ip: IpAddr) -> GeoIpRecord {
        GeoIpRecord {
            city: self
                .city_db
                .as_ref()
                .and_then(|db| Self::lookup_city(db.reader(), ip)),
            asn: self
                .asn_db
                .as_ref()
                .and_then(|db| Self::lookup_asn(db.reader(), ip)),
        }
    }

    fn lookup_city(db: &Reader<Mmap>, ip: IpAddr) -> Option<CityInfo> {
        let result = db.lookup(ip).ok()?;
        let city: geoip2::City = result.decode().ok()??;
        Some(CityInfo {
            country: CountryInfo {
                iso_code: city.country.iso_code.map(str::to_owned),
                name: city.country.names.english.map(str::to_owned),
            },
            city_name: city.city.names.english.map(str::to_owned),
            latitude: city.location.latitude,
            longitude: city.location.longitude,
        })
    }

    fn lookup_asn(db: &Reader<Mmap>, ip: IpAddr) -> Option<AsnInfo> {
        let result = db.lookup(ip).ok()?;
        let asn: geoip2::Asn = result.decode().ok()??;
        Some(AsnInfo {
            asn: asn.autonomous_system_number,
            organization: asn.autonomous_system_organization.map(str::to_owned),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixtures_dir() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
    }

    /// See `tests/fixtures/SOURCES.md`: these are MaxMind's own tiny
    /// (<25 KB) test-data `.mmdb` fixtures, not the real bundled database.
    #[test]
    fn looks_up_city_and_country_from_test_fixture() {
        let resolver =
            GeoIpResolver::open_partial(Some(&fixtures_dir().join("GeoIP2-City-Test.mmdb")), None)
                .expect("test fixture should open");

        let record = resolver.lookup("89.160.20.112".parse().unwrap());
        let city = record.city.expect("fixture has a record for this IP");
        assert_eq!(city.country.iso_code.as_deref(), Some("SE"));
    }

    /// The network map plots endpoints, so a city lookup has to carry the
    /// database's coordinates through - not just its country.
    #[test]
    fn looks_up_coordinates_from_test_fixture() {
        let resolver =
            GeoIpResolver::open_partial(Some(&fixtures_dir().join("GeoIP2-City-Test.mmdb")), None)
                .expect("test fixture should open");

        let record = resolver.lookup("89.160.20.112".parse().unwrap());
        let city = record.city.expect("fixture has a record for this IP");
        let (lat, lon) = (
            city.latitude.expect("fixture record has a latitude"),
            city.longitude.expect("fixture record has a longitude"),
        );
        assert!((-90.0..=90.0).contains(&lat), "{lat} is not a latitude");
        assert!((-180.0..=180.0).contains(&lon), "{lon} is not a longitude");
        // Sweden, so neither coordinate is the null-island placeholder.
        assert!(lat > 0.0 && lon > 0.0, "unexpected position {lat},{lon}");
    }

    #[test]
    fn looks_up_asn_from_test_fixture() {
        let resolver =
            GeoIpResolver::open_partial(None, Some(&fixtures_dir().join("GeoLite2-ASN-Test.mmdb")))
                .expect("test fixture should open");

        let record = resolver.lookup("1.128.0.123".parse().unwrap());
        let asn = record.asn.expect("fixture has a record for this IP");
        assert_eq!(asn.asn, Some(1221));
        assert_eq!(asn.organization.as_deref(), Some("Telstra Pty Ltd"));
    }

    #[test]
    fn missing_databases_yield_empty_record_without_erroring() {
        let resolver = GeoIpResolver::empty();
        let record = resolver.lookup("8.8.8.8".parse().unwrap());
        assert!(record.city.is_none());
        assert!(record.asn.is_none());
    }

    #[test]
    fn address_with_no_match_yields_none_not_error() {
        let resolver =
            GeoIpResolver::open_partial(Some(&fixtures_dir().join("GeoIP2-City-Test.mmdb")), None)
                .expect("test fixture should open");

        // Private ranges are never present in a real GeoIP database.
        let record = resolver.lookup("10.0.0.1".parse().unwrap());
        assert!(record.city.is_none());
    }
}
