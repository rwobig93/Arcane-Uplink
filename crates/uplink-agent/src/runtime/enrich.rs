//! [`EnrichmentAdapter`]: `uplink_collectors::service::Enricher` over
//! `uplink_enrich::EnrichmentService`, reloadable when the geoip databases
//! change on disk.
//!
//! The databases are memory-mapped and installed as versioned files
//! (`uplink_enrich::versioned`): the newest version that opens is used, and
//! versions older than the one in use are removed after a swap, at startup
//! and on later passes when a removal failed because the file was still
//! mapped (Windows refuses to delete a mapped file).

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::{Mutex, RwLock};
use uplink_collectors::service::Enricher;
use uplink_enrich::geoip::GeoIpError;
use uplink_enrich::updater::{database_age, DbIpEdition};
use uplink_enrich::versioned::{OpenedVersion, Removal};
use uplink_enrich::{
    EnrichmentResult, EnrichmentService, GeoIpResolver, ReverseDnsConfig, ReverseDnsResolver,
};
use uplink_proto::network::GeoIpStatus;
use uplink_proto::reachability::HopEnrichment;

/// Unversioned database names from earlier releases; still loaded until a
/// versioned install supersedes them.
pub const CITY_DB: &str = DbIpEdition::City.legacy_file_name();
pub const ASN_DB: &str = DbIpEdition::Asn.legacy_file_name();

/// What `EnrichmentAdapter::open` found in the geoip directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeoIpState {
    /// Neither database file exists.
    Missing,
    /// At least one file exists. Ages are `None` for an absent file or when
    /// the modification time is unavailable.
    Present {
        city_age: Option<Duration>,
        asn_age: Option<Duration>,
        city_present: bool,
        asn_present: bool,
    },
    /// A present file could not be opened as a database.
    Unreadable,
}

impl GeoIpState {
    /// True when the city or ASN database is absent.
    pub fn any_missing(&self) -> bool {
        match self {
            Self::Missing => true,
            Self::Present {
                city_present,
                asn_present,
                ..
            } => !(*city_present && *asn_present),
            Self::Unreadable => false,
        }
    }
}

impl From<GeoIpState> for GeoIpStatus {
    fn from(state: GeoIpState) -> Self {
        match state {
            GeoIpState::Missing => Self::Missing,
            GeoIpState::Present {
                city_age,
                asn_age,
                city_present,
                asn_present,
            } => Self::Present {
                city_age_secs: city_age.map(|age| age.as_secs()),
                asn_age_secs: asn_age.map(|age| age.as_secs()),
                city_present,
                asn_present,
            },
            GeoIpState::Unreadable => Self::Unreadable,
        }
    }
}

/// The database files in use.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct InUse {
    city: Option<PathBuf>,
    asn: Option<PathBuf>,
}

impl InUse {
    fn get(&self, edition: DbIpEdition) -> Option<&Path> {
        match edition {
            DbIpEdition::City => self.city.as_deref(),
            DbIpEdition::Asn => self.asn.as_deref(),
        }
    }
}

/// The geoip databases read from one directory.
struct LoadedGeoIp {
    /// `None` when every version of a present database failed to open.
    resolver: Option<GeoIpResolver>,
    state: GeoIpState,
    in_use: InUse,
}

impl LoadedGeoIp {
    fn read(dir: &Path) -> Self {
        let city = Self::newest(dir, DbIpEdition::City);
        let asn = Self::newest(dir, DbIpEdition::Asn);
        let (city, asn) = match (city, asn) {
            (Ok(city), Ok(asn)) => (city, asn),
            (Err(err), _) | (_, Err(err)) => {
                tracing::warn!(%err, dir = %dir.display(), "geoip databases unreadable");
                return Self {
                    resolver: None,
                    state: GeoIpState::Unreadable,
                    in_use: InUse::default(),
                };
            }
        };
        let in_use = InUse {
            city: city.as_ref().map(|opened| opened.installed.path.clone()),
            asn: asn.as_ref().map(|opened| opened.installed.path.clone()),
        };
        let state = if in_use == InUse::default() {
            GeoIpState::Missing
        } else {
            GeoIpState::Present {
                city_age: in_use.city.as_deref().and_then(database_age),
                asn_age: in_use.asn.as_deref().and_then(database_age),
                city_present: in_use.city.is_some(),
                asn_present: in_use.asn.is_some(),
            }
        };
        let resolver = GeoIpResolver::from_databases(
            city.map(|opened| opened.database),
            asn.map(|opened| opened.database),
        );
        Self {
            resolver: Some(resolver),
            state,
            in_use,
        }
    }

    /// The newest version of `edition` that opens; newer ones that do not
    /// are logged and left for a later install to supersede.
    fn newest(dir: &Path, edition: DbIpEdition) -> Result<Option<OpenedVersion>, GeoIpError> {
        let opened = edition.database(dir).open_newest()?;
        for err in opened.iter().flat_map(|opened| &opened.skipped) {
            tracing::warn!(%err, ?edition, "newer geoip database unreadable; using an older version");
        }
        Ok(opened)
    }
}

/// Enrichment whose geoip databases can be swapped while collectors use it.
pub struct EnrichmentAdapter {
    service: RwLock<Arc<EnrichmentService>>,
    rdns: Option<Arc<ReverseDnsResolver>>,
    geoip_dir: Option<PathBuf>,
    geoip_state: Mutex<GeoIpState>,
    in_use: Mutex<InUse>,
    generation: AtomicU64,
}

impl EnrichmentAdapter {
    pub fn new(service: Arc<EnrichmentService>) -> Self {
        Self {
            service: RwLock::new(service),
            rdns: None,
            geoip_dir: None,
            geoip_state: Mutex::new(GeoIpState::Missing),
            in_use: Mutex::new(InUse::default()),
            generation: AtomicU64::new(0),
        }
    }

    /// State of the geoip databases in use.
    pub fn status(&self) -> GeoIpState {
        *self.geoip_state.lock()
    }

    /// The file `edition` is looked up in; `None` while none is loaded.
    pub fn database_in_use(&self, edition: DbIpEdition) -> Option<PathBuf> {
        self.in_use.lock().get(edition).map(Path::to_path_buf)
    }

    /// GeoIP/ASN from `geoip_dir` (absent files leave those fields empty)
    /// plus system reverse DNS. Call inside the tokio runtime.
    pub fn open(geoip_dir: &Path) -> Self {
        let rdns = ReverseDnsResolver::with_system_resolver(ReverseDnsConfig::default())
            .inspect_err(
                |err| tracing::warn!(%err, "system resolver unavailable; enriching without rdns"),
            )
            .ok()
            .map(Arc::new);
        Self::open_with_rdns(geoip_dir, rdns)
    }

    /// [`Self::open`] with the reverse DNS resolver supplied by the caller.
    /// Also removes superseded versions and the temp files of an install
    /// that was interrupted, so call it before any install starts.
    pub fn open_with_rdns(geoip_dir: &Path, rdns: Option<Arc<ReverseDnsResolver>>) -> Self {
        let loaded = LoadedGeoIp::read(geoip_dir);
        if loaded.state.any_missing() {
            tracing::warn!(
                dir = %geoip_dir.display(),
                city = loaded.in_use.city.is_some(),
                asn = loaded.in_use.asn.is_some(),
                "geoip databases not installed; country and ASN stay unknown until they are downloaded"
            );
        }
        let geoip = loaded.resolver.unwrap_or_else(GeoIpResolver::empty);
        let adapter = Self {
            service: RwLock::new(Arc::new(EnrichmentService::new(geoip, rdns.clone()))),
            rdns,
            geoip_dir: Some(geoip_dir.to_path_buf()),
            geoip_state: Mutex::new(loaded.state),
            in_use: Mutex::new(loaded.in_use),
            generation: AtomicU64::new(0),
        };
        for edition in DbIpEdition::ALL {
            Self::log_removal(edition, edition.database(geoip_dir).remove_staged());
        }
        adapter.remove_superseded();
        adapter
    }

    /// Re-reads the geoip directory, swaps the newest versions in and removes
    /// the versions they supersede. When a database cannot be opened the
    /// databases in use are kept and `Unreadable` is returned. Maps and
    /// deletes files, so call it off the async executor.
    pub fn reload(&self) -> GeoIpState {
        let Some(dir) = &self.geoip_dir else {
            return self.status();
        };
        let loaded = LoadedGeoIp::read(dir);
        if let Some(geoip) = loaded.resolver {
            let service = Arc::new(EnrichmentService::new(geoip, self.rdns.clone()));
            let replaced = std::mem::replace(&mut *self.service.write(), service);
            *self.in_use.lock() = loaded.in_use;
            *self.geoip_state.lock() = loaded.state;
            self.generation.fetch_add(1, Ordering::Release);
            // Unmaps the old databases unless a lookup in flight still holds
            // them; then their files are left for a later pass.
            drop(replaced);
            self.remove_superseded();
        }
        loaded.state
    }

    /// Removes the versions older than the databases in use. A file that is
    /// still mapped cannot be deleted on Windows and is tried again on the
    /// next pass; on Linux unlinking it leaves any mapping intact. Call off
    /// the async executor.
    pub fn remove_superseded(&self) {
        let Some(dir) = &self.geoip_dir else {
            return;
        };
        let in_use = self.in_use.lock().clone();
        for edition in DbIpEdition::ALL {
            if let Some(path) = in_use.get(edition) {
                Self::log_removal(edition, edition.database(dir).remove_older_than(path));
            }
        }
    }

    fn log_removal(edition: DbIpEdition, removal: Removal) {
        for path in removal.removed {
            tracing::info!(?edition, path = %path.display(), "removed old geoip database file");
        }
        for (path, err) in removal.failed {
            tracing::info!(?edition, path = %path.display(), %err, "old geoip database file kept for now; retried later");
        }
    }

    fn hop(result: EnrichmentResult) -> HopEnrichment {
        let geo = result.geo.unwrap_or_default();
        let asn = geo.asn.unwrap_or_default();
        let city = geo.city.unwrap_or_default();
        HopEnrichment {
            rdns: result.hostname,
            asn: asn.asn,
            as_name: asn.organization,
            country: city.country.iso_code,
            // Bogon/private addresses are classified without a lookup, so
            // their result has no city at all and these stay `None`.
            lat: city.latitude,
            lon: city.longitude,
            city: city.city_name,
        }
    }
}

#[async_trait]
impl Enricher for EnrichmentAdapter {
    async fn enrich(&self, ips: &[IpAddr]) -> Vec<HopEnrichment> {
        let service = Arc::clone(&self.service.read());
        service
            .enrich_many(ips)
            .await
            .into_iter()
            .map(Self::hop)
            .collect()
    }

    fn enrich_local(&self, ips: &[IpAddr]) -> Option<Vec<HopEnrichment>> {
        let service = Arc::clone(&self.service.read());
        Some(service.geo_many(ips).into_iter().map(Self::hop).collect())
    }

    fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_enrich::geoip::{AsnInfo, CityInfo, CountryInfo, GeoIpRecord};
    use uplink_enrich::AddressClass;

    #[tokio::test]
    async fn an_empty_directory_reports_missing() {
        let dir = tempfile::tempdir().unwrap();
        let adapter = EnrichmentAdapter::open(dir.path());
        assert_eq!(adapter.status(), GeoIpState::Missing);
        assert!(adapter.status().any_missing());
        assert_eq!(GeoIpStatus::from(adapter.status()), GeoIpStatus::Missing);
    }

    #[test]
    fn present_state_converts_ages_to_whole_seconds() {
        let status = GeoIpStatus::from(GeoIpState::Present {
            city_age: Some(Duration::from_millis(90_500)),
            asn_age: None,
            city_present: true,
            asn_present: false,
        });
        assert_eq!(
            status,
            GeoIpStatus::Present {
                city_age_secs: Some(90),
                asn_age_secs: None,
                city_present: true,
                asn_present: false,
            }
        );
    }

    #[test]
    fn a_single_present_file_leaves_the_other_missing() {
        let state = GeoIpState::Present {
            city_age: None,
            asn_age: None,
            city_present: true,
            asn_present: false,
        };
        assert!(state.any_missing());
        assert!(!GeoIpState::Unreadable.any_missing());
    }

    #[tokio::test]
    async fn an_unreadable_file_reports_unreadable() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(ASN_DB), b"garbage").unwrap();
        let adapter = EnrichmentAdapter::open(dir.path());
        assert_eq!(adapter.status(), GeoIpState::Unreadable);
    }

    #[tokio::test]
    async fn reload_swaps_in_databases_written_after_open() {
        let dir = tempfile::tempdir().unwrap();
        let adapter = EnrichmentAdapter::open_with_rdns(dir.path(), None);
        let ip = [IpAddr::from([89, 160, 20, 112])];
        assert_eq!(adapter.enrich(&ip).await, vec![HopEnrichment::default()]);

        let fixtures =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../uplink-enrich/tests/fixtures");
        std::fs::copy(
            fixtures.join("GeoIP2-City-Test.mmdb"),
            dir.path().join(CITY_DB),
        )
        .unwrap();
        let state = adapter.reload();

        assert!(matches!(
            state,
            GeoIpState::Present {
                city_present: true,
                asn_present: false,
                ..
            }
        ));
        assert_eq!(adapter.status(), state);
        let hops = adapter.enrich(&ip).await;
        assert_eq!(hops[0].country.as_deref(), Some("SE"));
    }

    #[tokio::test]
    async fn reload_keeps_the_databases_in_use_when_a_file_is_unreadable() {
        let dir = tempfile::tempdir().unwrap();
        let fixtures =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../uplink-enrich/tests/fixtures");
        std::fs::copy(
            fixtures.join("GeoIP2-City-Test.mmdb"),
            dir.path().join(CITY_DB),
        )
        .unwrap();
        let adapter = EnrichmentAdapter::open_with_rdns(dir.path(), None);
        let before = adapter.status();

        std::fs::write(dir.path().join(ASN_DB), b"garbage").unwrap();
        assert_eq!(adapter.reload(), GeoIpState::Unreadable);

        assert_eq!(adapter.status(), before);
        let hops = adapter.enrich(&[IpAddr::from([89, 160, 20, 112])]).await;
        assert_eq!(hops[0].country.as_deref(), Some("SE"));
    }

    #[tokio::test]
    async fn generation_bumps_on_a_successful_reload_only() {
        let dir = tempfile::tempdir().unwrap();
        let adapter = EnrichmentAdapter::open_with_rdns(dir.path(), None);
        assert_eq!(adapter.generation(), 0);

        adapter.reload();
        assert_eq!(adapter.generation(), 1);

        std::fs::write(dir.path().join(ASN_DB), b"garbage").unwrap();
        assert_eq!(adapter.reload(), GeoIpState::Unreadable);
        assert_eq!(adapter.generation(), 1);
    }

    fn city_fixture() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../uplink-enrich/tests/fixtures/GeoIP2-City-Test.mmdb")
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    const SWEDEN: [u8; 4] = [89, 160, 20, 112];

    #[tokio::test]
    async fn an_unversioned_legacy_file_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join(CITY_DB);
        std::fs::copy(city_fixture(), &legacy).unwrap();

        let adapter = EnrichmentAdapter::open_with_rdns(dir.path(), None);

        assert_eq!(adapter.database_in_use(DbIpEdition::City), Some(legacy));
        let hops = adapter.enrich(&[IpAddr::from(SWEDEN)]).await;
        assert_eq!(hops[0].country.as_deref(), Some("SE"));
    }

    #[tokio::test]
    async fn startup_uses_the_newest_version_and_removes_older_ones_and_staged_files() {
        let dir = tempfile::tempdir().unwrap();
        let city = DbIpEdition::City.database(dir.path());
        for path in [
            city.legacy_path(),
            city.version_path(3),
            city.version_path(5),
        ] {
            std::fs::copy(city_fixture(), path).unwrap();
        }
        std::fs::write(dir.path().join(".dbip-city-lite.mmdb.tmp-1"), b"x").unwrap();
        std::fs::write(dir.path().join(".dbip-asn-lite.mmdb.download-2"), b"x").unwrap();

        let adapter = EnrichmentAdapter::open_with_rdns(dir.path(), None);

        assert_eq!(
            adapter.database_in_use(DbIpEdition::City),
            Some(city.version_path(5))
        );
        assert_eq!(names(dir.path()), ["dbip-city-lite-5.mmdb"]);
    }

    #[tokio::test]
    async fn reload_swaps_in_a_new_version_and_removes_the_one_it_replaced() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::copy(city_fixture(), dir.path().join(CITY_DB)).unwrap();
        let adapter = EnrichmentAdapter::open_with_rdns(dir.path(), None);
        let city = DbIpEdition::City.database(dir.path());
        let next = city.version_path(city.next_version());
        std::fs::copy(city_fixture(), &next).unwrap();

        adapter.reload();

        assert_eq!(adapter.database_in_use(DbIpEdition::City), Some(next));
        assert_eq!(names(dir.path()).len(), 1, "{:?}", names(dir.path()));
        assert!(!dir.path().join(CITY_DB).exists());
        let hops = adapter.enrich(&[IpAddr::from(SWEDEN)]).await;
        assert_eq!(hops[0].country.as_deref(), Some("SE"));
    }

    /// A lookup in flight keeps the replaced databases mapped. Windows then
    /// refuses the delete, so a later pass has to remove the file; Linux
    /// unlinks it at once and the mapping keeps answering.
    #[tokio::test]
    async fn a_version_still_held_by_a_lookup_is_removed_on_a_later_pass() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join(CITY_DB);
        std::fs::copy(city_fixture(), &legacy).unwrap();
        let adapter = EnrichmentAdapter::open_with_rdns(dir.path(), None);
        let held = Arc::clone(&adapter.service.read());
        let city = DbIpEdition::City.database(dir.path());
        std::fs::copy(city_fixture(), city.version_path(city.next_version())).unwrap();

        adapter.reload();

        let held_hit = held.geo_many(&[IpAddr::from(SWEDEN)]);
        assert!(held_hit[0]
            .geo
            .as_ref()
            .is_some_and(|geo| geo.city.is_some()));
        drop(held);
        adapter.remove_superseded();
        assert!(!legacy.exists());
        assert_eq!(names(dir.path()).len(), 1, "{:?}", names(dir.path()));
    }

    #[tokio::test]
    async fn a_newer_unreadable_version_falls_back_to_the_previous_one() {
        let dir = tempfile::tempdir().unwrap();
        let city = DbIpEdition::City.database(dir.path());
        std::fs::copy(city_fixture(), city.version_path(1)).unwrap();
        std::fs::write(city.version_path(2), b"garbage").unwrap();

        let adapter = EnrichmentAdapter::open_with_rdns(dir.path(), None);

        assert!(matches!(
            adapter.status(),
            GeoIpState::Present {
                city_present: true,
                ..
            }
        ));
        assert_eq!(
            adapter.database_in_use(DbIpEdition::City),
            Some(city.version_path(1))
        );
        assert!(
            city.version_path(2).exists(),
            "newer files are never removed"
        );
        let hops = adapter.enrich(&[IpAddr::from(SWEDEN)]).await;
        assert_eq!(hops[0].country.as_deref(), Some("SE"));
    }

    #[tokio::test]
    async fn preserves_arity_without_databases() {
        let adapter = EnrichmentAdapter::new(Arc::new(EnrichmentService::new(
            GeoIpResolver::empty(),
            None,
        )));
        let ips = [IpAddr::from([10, 0, 0, 1]), IpAddr::from([8, 8, 8, 8])];
        let hops = adapter.enrich(&ips).await;
        assert_eq!(hops, vec![HopEnrichment::default(); 2]);
    }

    #[test]
    fn maps_geo_asn_and_hostname() {
        let hop = EnrichmentAdapter::hop(EnrichmentResult {
            ip: IpAddr::from([89, 160, 20, 112]),
            address_class: AddressClass::Public,
            geo: Some(GeoIpRecord {
                city: Some(CityInfo {
                    country: CountryInfo {
                        iso_code: Some("SE".into()),
                        name: None,
                    },
                    city_name: Some("Stockholm".into()),
                    latitude: Some(59.3247),
                    longitude: Some(18.056),
                }),
                asn: Some(AsnInfo {
                    asn: Some(29518),
                    organization: Some("Bredband2".into()),
                }),
            }),
            hostname: Some("host.example".into()),
        });
        assert_eq!(
            hop,
            HopEnrichment {
                rdns: Some("host.example".into()),
                asn: Some(29518),
                as_name: Some("Bredband2".into()),
                country: Some("SE".into()),
                lat: Some(59.3247),
                lon: Some(18.056),
                city: Some("Stockholm".into()),
            }
        );
    }

    /// A private/bogon address is classified without any lookup, so its
    /// result carries no geo at all - which must map to "unknown"
    /// everywhere, never to a `0.0` position.
    #[test]
    fn a_bogon_result_maps_to_an_empty_enrichment() {
        let hop = EnrichmentAdapter::hop(EnrichmentResult {
            ip: IpAddr::from([10, 0, 0, 1]),
            address_class: AddressClass::Private,
            geo: None,
            hostname: None,
        });
        assert_eq!(hop, HopEnrichment::default());
        assert_eq!((hop.lat, hop.lon, hop.city), (None, None, None));
    }
}
