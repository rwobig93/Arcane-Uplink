//! [`EnrichmentService`]: the single public facade combining bogon
//! classification, GeoIP/ASN lookup and reverse DNS, exposed as one
//! batch-friendly call so the network and reachability
//! collectors make one call per flush/poll cycle instead of one call per IP.

use std::net::IpAddr;
use std::sync::Arc;

use futures_util::StreamExt;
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
    /// Lookups in flight at once within one `enrich_many` call.
    const CONCURRENCY: usize = 8;

    pub fn new(geoip: GeoIpResolver, rdns: Option<Arc<ReverseDnsResolver>>) -> Self {
        Self { geoip, rdns }
    }

    /// Enriches every IP in `ips`, one call per flush/poll cycle. Bogon
    /// addresses are classified but skip GeoIP/rDNS entirely (both to avoid
    /// wasted lookups and to avoid leaking private IPs to an external
    /// resolver). Never panics, including on an empty slice.
    pub async fn enrich_many(&self, ips: &[IpAddr]) -> Vec<EnrichmentResult> {
        // `buffered` keeps input order; the rDNS rate limiter bounds the
        // query rate, so concurrency only stops one slow lookup from
        // holding up the rest.
        // Futures are built eagerly into a Vec so the stream holds no closure
        // over borrowed items, which breaks `Send` inference for callers.
        let lookups: Vec<_> = ips.iter().copied().map(|ip| self.enrich_one(ip)).collect();
        futures_util::stream::iter(lookups)
            .buffered(Self::CONCURRENCY)
            .collect()
            .await
    }

    /// Classification and GeoIP/ASN for every IP in `ips` from the local
    /// databases only: no network access and no waiting on the rDNS rate
    /// limiter, so `hostname` is always unset. Callers deliver this first and
    /// follow up with [`Self::enrich_many`] for host names.
    pub fn geo_many(&self, ips: &[IpAddr]) -> Vec<EnrichmentResult> {
        ips.iter().copied().map(|ip| self.geo_one(ip)).collect()
    }

    fn geo_one(&self, ip: IpAddr) -> EnrichmentResult {
        let address_class = bogon::classify(ip);
        let geo = address_class
            .is_publicly_routable()
            .then(|| self.geoip.lookup(ip));
        EnrichmentResult {
            ip,
            address_class,
            geo,
            hostname: None,
        }
    }

    async fn enrich_one(&self, ip: IpAddr) -> EnrichmentResult {
        let EnrichmentResult {
            address_class, geo, ..
        } = self.geo_one(ip);
        if geo.is_none() {
            return EnrichmentResult {
                ip,
                address_class,
                geo: None,
                hostname: None,
            };
        }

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

    /// Resolves after a per-IP delay (milliseconds from the last octet),
    /// recording how many lookups ran at once.
    struct DelayedBackend {
        running: std::sync::atomic::AtomicUsize,
        peak: std::sync::atomic::AtomicUsize,
    }

    #[async_trait]
    impl PtrLookupBackend for DelayedBackend {
        async fn ptr_lookup(&self, ip: IpAddr) -> Result<Option<String>, RdnsError> {
            use std::sync::atomic::Ordering;
            let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(now, Ordering::SeqCst);
            let delay = match ip {
                IpAddr::V4(v4) => u64::from(v4.octets()[3]),
                IpAddr::V6(_) => 0,
            };
            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
            self.running.fetch_sub(1, Ordering::SeqCst);
            Ok(Some(format!("host-{ip}")))
        }
    }

    fn delayed_service() -> (EnrichmentService, Arc<DelayedBackend>) {
        let backend = Arc::new(DelayedBackend {
            running: Default::default(),
            peak: Default::default(),
        });
        let config = ReverseDnsConfig {
            rate_limit_burst: 1_000,
            rate_limit_per_sec: 1_000,
            ..ReverseDnsConfig::default()
        };
        let rdns = ReverseDnsResolver::new(backend.clone(), config);
        (
            EnrichmentService::new(GeoIpResolver::empty(), Some(Arc::new(rdns))),
            backend,
        )
    }

    #[tokio::test(start_paused = true)]
    async fn enrich_many_keeps_input_order_with_concurrent_lookups() {
        let (service, backend) = delayed_service();
        // Later inputs finish first.
        let ips: Vec<IpAddr> = (1..=6u8)
            .map(|i| IpAddr::from([8, 8, 8, 70 - i * 10]))
            .collect();
        let results = service.enrich_many(&ips).await;
        let got: Vec<IpAddr> = results.iter().map(|r| r.ip).collect();
        assert_eq!(got, ips);
        for result in &results {
            assert_eq!(result.hostname, Some(format!("host-{}", result.ip)));
        }
        assert!(
            backend.peak.load(std::sync::atomic::Ordering::SeqCst) > 1,
            "lookups must overlap"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_lookup_does_not_delay_the_others() {
        let (service, _) = delayed_service();
        let slow = IpAddr::from([8, 8, 8, 200]);
        let ips: Vec<IpAddr> = std::iter::once(slow)
            .chain((1..=7u8).map(|i| IpAddr::from([8, 8, 4, i])))
            .collect();
        let started = tokio::time::Instant::now();
        let results = service.enrich_many(&ips).await;
        assert_eq!(results.len(), 8);
        // Serial lookups would take 200 + 28 ms; concurrent ones only the
        // slowest.
        assert!(
            started.elapsed() < std::time::Duration::from_millis(220),
            "took {:?}",
            started.elapsed()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn geo_is_available_while_the_rdns_limiter_is_exhausted() {
        let backend = Arc::new(StubBackend);
        let config = ReverseDnsConfig {
            rate_limit_burst: 1,
            rate_limit_per_sec: 1,
            ..ReverseDnsConfig::default()
        };
        let rdns = ReverseDnsResolver::new(backend, config);
        let geoip = GeoIpResolver::open_partial(
            Some(&fixtures_dir().join("GeoIP2-City-Test.mmdb")),
            Some(&fixtures_dir().join("GeoLite2-ASN-Test.mmdb")),
        )
        .expect("fixtures should open");
        let service = EnrichmentService::new(geoip, Some(Arc::new(rdns)));
        let ips: Vec<IpAddr> = vec![
            "89.160.20.112".parse().unwrap(),
            "1.128.0.123".parse().unwrap(),
            "10.0.0.1".parse().unwrap(),
            "89.160.20.113".parse().unwrap(),
            "89.160.20.114".parse().unwrap(),
        ];

        let started = tokio::time::Instant::now();
        let geo = service.geo_many(&ips);
        assert_eq!(started.elapsed(), std::time::Duration::ZERO);
        assert_eq!(geo.len(), ips.len());
        assert!(geo[0].geo.is_some());
        assert!(geo[1].geo.as_ref().unwrap().asn.is_some());
        assert!(geo[2].geo.is_none());
        assert!(geo.iter().all(|r| r.hostname.is_none()));

        let full = service.enrich_many(&ips).await;
        assert!(
            started.elapsed() >= std::time::Duration::from_secs(2),
            "the limiter must have throttled the host names"
        );
        assert_eq!(full[0].geo, geo[0].geo);
        assert_eq!(full[0].hostname.as_deref(), Some("stub.example.test"));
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
