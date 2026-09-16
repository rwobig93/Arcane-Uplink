//! [`EnrichmentService`]: the single public facade combining bogon
//! classification, GeoIP/ASN lookup and reverse DNS, exposed as one
//! batch-friendly call so the network (2-4/2-5) and reachability (2-6)
//! collectors make one call per flush/poll cycle instead of one call per IP.

use std::net::IpAddr;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::bogon::{self, AddressClass};
use crate::geoip::{GeoIpRecord, GeoIpResolver};
use crate::rdns::ReverseDnsResolver;

/// Per-IP result of [`EnrichmentService::enrich_many`]. Bogon/private/CGNAT/
/// link-local addresses always have `geo: None` and `hostname: None` - they
/// are classified but never looked up (see [`bogon::classify`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnrichmentResult {
    pub ip: IpAddr,
    pub address_class: AddressClass,
    pub geo: Option<GeoIpRecord>,
    pub hostname: Option<String>,
}

// `AddressClass` doesn't derive Serialize/Deserialize (it has no payload
// fields worth round-tripping generically); provide a manual, stable
// string mapping so `EnrichmentResult` can still be serialized as-is.
impl Serialize for AddressClass {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for AddressClass {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        AddressClass::from_str(&s)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown address class: {s}")))
    }
}

/// Combines bogon classification with optional GeoIP and reverse-DNS
/// resolvers. Both resolvers are optional: a service built with only a
/// [`GeoIpResolver`] (no `rdns`) simply leaves `hostname` unset, and vice
/// versa - callers on constrained platforms/tiers can opt out of either.
pub struct EnrichmentService {
    geoip: GeoIpResolver,
    rdns: Option<Arc<ReverseDnsResolver>>,
}

impl EnrichmentService {
    pub fn new(geoip: GeoIpResolver, rdns: Option<Arc<ReverseDnsResolver>>) -> Self {
        Self { geoip, rdns }
    }

    /// Enriches every IP in `ips`, one call per flush/poll cycle. Bogon
    /// addresses are classified but skip GeoIP/rDNS entirely (both to avoid
    /// wasted lookups and to avoid leaking private IPs to an external
    /// resolver). Never panics, including on an empty slice.
    pub async fn enrich_many(&self, ips: &[IpAddr]) -> Vec<EnrichmentResult> {
        let mut results = Vec::with_capacity(ips.len());
        for &ip in ips {
            results.push(self.enrich_one(ip).await);
        }
        results
    }

    async fn enrich_one(&self, ip: IpAddr) -> EnrichmentResult {
        let address_class = bogon::classify(ip);
        if !address_class.is_publicly_routable() {
            return EnrichmentResult {
                ip,
                address_class,
                geo: None,
                hostname: None,
            };
        }

        let geo = Some(self.geoip.lookup(ip));
        let hostname = match &self.rdns {
            // A single failed rDNS lookup (timeout, resolver error) must not
            // fail the whole batch - just leave that entry's hostname unset.
            Some(rdns) => rdns.resolve(ip).await.unwrap_or_default(),
            None => None,
        };

        EnrichmentResult {
            ip,
            address_class,
            geo,
            hostname,
        }
    }
}

impl AddressClass {
    fn as_str(self) -> &'static str {
        match self {
            AddressClass::Public => "public",
            AddressClass::Unspecified => "unspecified",
            AddressClass::Loopback => "loopback",
            AddressClass::Private => "private",
            AddressClass::CarrierGradeNat => "carrier_grade_nat",
            AddressClass::LinkLocal => "link_local",
            AddressClass::Multicast => "multicast",
            AddressClass::Documentation => "documentation",
            AddressClass::Benchmarking => "benchmarking",
            AddressClass::Reserved => "reserved",
        }
    }

    fn from_str(s: &str) -> Option<Self> {
        Some(match s {
            "public" => AddressClass::Public,
            "unspecified" => AddressClass::Unspecified,
            "loopback" => AddressClass::Loopback,
            "private" => AddressClass::Private,
            "carrier_grade_nat" => AddressClass::CarrierGradeNat,
            "link_local" => AddressClass::LinkLocal,
            "multicast" => AddressClass::Multicast,
            "documentation" => AddressClass::Documentation,
            "benchmarking" => AddressClass::Benchmarking,
            "reserved" => AddressClass::Reserved,
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rdns::{PtrLookupBackend, RdnsError, ReverseDnsConfig};
    use async_trait::async_trait;

    struct StubBackend;

    #[async_trait]
    impl PtrLookupBackend for StubBackend {
        async fn ptr_lookup(&self, _ip: IpAddr) -> Result<Option<String>, RdnsError> {
            Ok(Some("stub.example.test".to_string()))
        }
    }

    fn fixtures_dir() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
    }

    fn service_with_fixtures() -> EnrichmentService {
        let geoip = GeoIpResolver::open_partial(
            Some(&fixtures_dir().join("GeoIP2-City-Test.mmdb")),
            Some(&fixtures_dir().join("GeoLite2-ASN-Test.mmdb")),
        )
        .expect("fixtures should open");
        let rdns = ReverseDnsResolver::new(Arc::new(StubBackend), ReverseDnsConfig::default());
        EnrichmentService::new(geoip, Some(Arc::new(rdns)))
    }

    #[tokio::test]
    async fn enrich_many_handles_empty_input_without_panicking() {
        let service = service_with_fixtures();
        let results = service.enrich_many(&[]).await;
        assert!(results.is_empty());
    }

    #[tokio::test]
    async fn enrich_many_handles_a_single_public_ip() {
        let service = service_with_fixtures();
        let results = service
            .enrich_many(&["89.160.20.112".parse().unwrap()])
            .await;
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].address_class, AddressClass::Public);
        assert!(results[0].geo.is_some());
        assert_eq!(results[0].hostname.as_deref(), Some("stub.example.test"));
    }

    #[tokio::test]
    async fn enrich_many_handles_a_mix_of_bogon_and_public_addresses() {
        let service = service_with_fixtures();
        let ips: Vec<IpAddr> = vec![
            "10.0.0.1".parse().unwrap(),      // private - must skip lookups
            "89.160.20.112".parse().unwrap(), // public - has fixture data
            "127.0.0.1".parse().unwrap(),     // loopback - must skip lookups
            "1.128.0.123".parse().unwrap(),   // public - ASN fixture data
        ];

        let results = service.enrich_many(&ips).await;
        assert_eq!(results.len(), 4);

        assert_eq!(results[0].address_class, AddressClass::Private);
        assert!(results[0].geo.is_none());
        assert!(results[0].hostname.is_none());

        assert_eq!(results[1].address_class, AddressClass::Public);
        assert!(results[1].geo.is_some());

        assert_eq!(results[2].address_class, AddressClass::Loopback);
        assert!(results[2].geo.is_none());

        assert_eq!(results[3].address_class, AddressClass::Public);
        let asn = results[3].geo.as_ref().unwrap().asn.as_ref().unwrap();
        assert_eq!(asn.asn, Some(1221));
    }

    #[tokio::test]
    async fn enrich_many_without_an_rdns_resolver_leaves_hostname_unset() {
        let geoip = GeoIpResolver::empty();
        let service = EnrichmentService::new(geoip, None);
        let results = service.enrich_many(&["8.8.8.8".parse().unwrap()]).await;
        assert_eq!(results[0].hostname, None);
    }

    #[test]
    fn address_class_serde_round_trips() {
        for class in [
            AddressClass::Public,
            AddressClass::Private,
            AddressClass::CarrierGradeNat,
            AddressClass::LinkLocal,
        ] {
            let json = serde_json::to_string(&class).unwrap();
            let back: AddressClass = serde_json::from_str(&json).unwrap();
            assert_eq!(class, back);
        }
    }
}
