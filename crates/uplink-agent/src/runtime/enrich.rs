//! [`EnrichmentAdapter`]: `uplink_collectors::service::Enricher` over
//! `uplink_enrich::EnrichmentService`.

use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use uplink_collectors::service::Enricher;
use uplink_enrich::{
    EnrichmentResult, EnrichmentService, GeoIpResolver, ReverseDnsConfig, ReverseDnsResolver,
};
use uplink_proto::reachability::HopEnrichment;

pub const CITY_DB: &str = "dbip-city-lite.mmdb";
pub const ASN_DB: &str = "dbip-asn-lite.mmdb";

pub struct EnrichmentAdapter {
    service: Arc<EnrichmentService>,
}

impl EnrichmentAdapter {
    pub fn new(service: Arc<EnrichmentService>) -> Self {
        Self { service }
    }

    /// GeoIP/ASN from `geoip_dir` (absent files leave those fields empty)
    /// plus system reverse DNS. Call inside the tokio runtime.
    pub fn open(geoip_dir: &Path) -> Self {
        let existing = |name: &str| Some(geoip_dir.join(name)).filter(|path| path.is_file());
        let (city, asn) = (existing(CITY_DB), existing(ASN_DB));
        let geoip = GeoIpResolver::open_partial(city.as_deref(), asn.as_deref()).unwrap_or_else(
            |err| {
                tracing::warn!(%err, dir = %geoip_dir.display(), "geoip databases unreadable; enriching without geoip");
                GeoIpResolver::empty()
            },
        );
        let rdns = ReverseDnsResolver::with_system_resolver(ReverseDnsConfig::default())
            .inspect_err(
                |err| tracing::warn!(%err, "system resolver unavailable; enriching without rdns"),
            )
            .ok()
            .map(Arc::new);
        Self::new(Arc::new(EnrichmentService::new(geoip, rdns)))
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
        self.service
            .enrich_many(ips)
            .await
            .into_iter()
            .map(Self::hop)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_enrich::geoip::{AsnInfo, CityInfo, CountryInfo, GeoIpRecord};
    use uplink_enrich::AddressClass;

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
