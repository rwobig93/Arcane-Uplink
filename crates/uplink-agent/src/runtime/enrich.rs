//! [`EnrichmentAdapter`]: `uplink_collectors::service::Enricher` over
//! `uplink_enrich::EnrichmentService`, reloadable when the geoip databases
//! change on disk.

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::{Mutex, RwLock};
use uplink_collectors::service::Enricher;
use uplink_enrich::updater::{database_age, DbIpEdition};
use uplink_enrich::{
    EnrichmentResult, EnrichmentService, GeoIpResolver, ReverseDnsConfig, ReverseDnsResolver,
};
use uplink_proto::network::GeoIpStatus;
use uplink_proto::reachability::HopEnrichment;

pub const CITY_DB: &str = DbIpEdition::City.file_name();
pub const ASN_DB: &str = DbIpEdition::Asn.file_name();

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

/// The geoip databases read from one directory.
struct LoadedGeoIp {
    /// `None` when a present file could not be opened.
    resolver: Option<GeoIpResolver>,
    state: GeoIpState,
    city_present: bool,
    asn_present: bool,
}

impl LoadedGeoIp {
    fn read(dir: &Path) -> Self {
        let existing = |name: &str| Some(dir.join(name)).filter(|path| path.is_file());
        let (city, asn) = (existing(CITY_DB), existing(ASN_DB));
        let resolver = GeoIpResolver::open_partial(city.as_deref(), asn.as_deref())
            .inspect_err(
                |err| tracing::warn!(%err, dir = %dir.display(), "geoip databases unreadable"),
            )
            .ok();
        let state = match (&resolver, &city, &asn) {
            (None, _, _) => GeoIpState::Unreadable,
            (Some(_), None, None) => GeoIpState::Missing,
            (Some(_), _, _) => GeoIpState::Present {
                city_age: city.as_deref().and_then(database_age),
                asn_age: asn.as_deref().and_then(database_age),
                city_present: city.is_some(),
                asn_present: asn.is_some(),
            },
        };
        Self {
            resolver,
            state,
            city_present: city.is_some(),
            asn_present: asn.is_some(),
        }
    }
}

/// Enrichment whose geoip databases can be swapped while collectors use it.
pub struct EnrichmentAdapter {
    service: RwLock<Arc<EnrichmentService>>,
    rdns: Option<Arc<ReverseDnsResolver>>,
    geoip_dir: Option<PathBuf>,
    geoip_state: Mutex<GeoIpState>,
    generation: AtomicU64,
}

impl EnrichmentAdapter {
    pub fn new(service: Arc<EnrichmentService>) -> Self {
        Self {
            service: RwLock::new(service),
            rdns: None,
            geoip_dir: None,
            geoip_state: Mutex::new(GeoIpState::Missing),
            generation: AtomicU64::new(0),
        }
    }

    /// State of the geoip databases in use.
    pub fn status(&self) -> GeoIpState {
        *self.geoip_state.lock()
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
    pub fn open_with_rdns(geoip_dir: &Path, rdns: Option<Arc<ReverseDnsResolver>>) -> Self {
        let loaded = LoadedGeoIp::read(geoip_dir);
        if loaded.state.any_missing() {
            tracing::warn!(
                dir = %geoip_dir.display(),
                city = loaded.city_present,
                asn = loaded.asn_present,
                "geoip databases not installed; country and ASN stay unknown until they are downloaded"
            );
        }
        let geoip = loaded.resolver.unwrap_or_else(GeoIpResolver::empty);
        Self {
            service: RwLock::new(Arc::new(EnrichmentService::new(geoip, rdns.clone()))),
            rdns,
            geoip_dir: Some(geoip_dir.to_path_buf()),
            geoip_state: Mutex::new(loaded.state),
            generation: AtomicU64::new(0),
        }
    }

    /// Re-reads the geoip directory and swaps its databases in. When a file
    /// cannot be opened the databases in use are kept and `Unreadable` is
    /// returned. Reads whole files, so call it off the async executor.
    pub fn reload(&self) -> GeoIpState {
        let Some(dir) = &self.geoip_dir else {
            return self.status();
        };
        let loaded = LoadedGeoIp::read(dir);
        if let Some(geoip) = loaded.resolver {
            let service = Arc::new(EnrichmentService::new(geoip, self.rdns.clone()));
            *self.service.write() = service;
            *self.geoip_state.lock() = loaded.state;
            self.generation.fetch_add(1, Ordering::Release);
        }
        loaded.state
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
        Some(
            service
                .geo_many(ips)
                .into_iter()
                .map(Self::hop)
                .collect(),
        )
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
