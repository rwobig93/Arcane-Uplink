//! Remote endpoint labelling: observed DNS answers first, then reverse DNS
//! from the enrichment service, otherwise unlabeled. DoH/DoT
//! lookups never reach the DNS-Client provider and fall through to rDNS.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;

use uplink_proto::network::{HostSource, RemoteEndpoint};
use uplink_proto::query::UnixMs;
use uplink_proto::reachability::HopEnrichment;

use super::super::common::{DnsCache, DnsObservation};

#[derive(Debug, Default)]
pub struct HostResolver {
    dns: DnsCache,
    /// One entry per IP already asked about; an entry whose `rdns` is
    /// `None` means enrichment answered without a name (do not ask again).
    enrichment: HashMap<IpAddr, HopEnrichment>,
    enrichment_generation: u64,
    /// IPs handed to the enrichment worker whose answer has not arrived.
    in_flight: HashSet<IpAddr>,
}

impl HostResolver {
    pub const MAX_ENRICHMENT_ENTRIES: usize = 16_384;
    /// Max IPs sent to the enricher per flush.
    pub const ENRICH_BATCH: usize = 64;

    pub fn observe_dns(&mut self, observation: &DnsObservation) {
        self.dns.observe(observation);
    }

    /// The endpoint for `ip`, named from the observed DNS answer when there
    /// is one and from reverse DNS otherwise, with whatever geolocation/ASN
    /// enrichment has supplied (`None` throughout for private/bogon
    /// addresses, which are never looked up).
    pub fn endpoint(&self, ip: IpAddr, port: u16, now_unix_ms: UnixMs) -> RemoteEndpoint {
        let enrichment = self.enrichment.get(&ip);
        let (host, host_source) = match self.dns.lookup(&ip, now_unix_ms) {
            Some(name) => (Some(name.to_string()), HostSource::DnsObserved),
            None => match enrichment.and_then(|entry| entry.rdns.clone()) {
                Some(name) => (Some(name), HostSource::ReverseDns),
                None => (None, HostSource::None),
            },
        };
        RemoteEndpoint::new(ip, port, host, host_source).with_enrichment(enrichment)
    }

    /// IPs not yet enriched, capped at [`Self::ENRICH_BATCH`]. Unspecified
    /// addresses (listeners) are skipped. An endpoint that already has an
    /// observed DNS name is still enriched: the name says nothing about its
    /// geolocation or ASN.
    pub fn needs_enrichment(&self, ips: impl IntoIterator<Item = IpAddr>) -> Vec<IpAddr> {
        let mut out = Vec::new();
        for ip in ips {
            if out.len() >= Self::ENRICH_BATCH {
                break;
            }
            if ip.is_unspecified()
                || out.contains(&ip)
                || self.enrichment.contains_key(&ip)
                || self.in_flight.contains(&ip)
            {
                continue;
            }
            out.push(ip);
        }
        out
    }

    /// Drops cached enrichment when the enricher's generation moved, so
    /// those IPs are asked about again.
    pub fn sync_enrichment_generation(&mut self, generation: u64) {
        if self.enrichment_generation != generation {
            self.enrichment_generation = generation;
            self.enrichment.clear();
            self.in_flight.clear();
        }
    }

    /// Marks `ips` as handed to the enrichment worker so they are not
    /// requested again before it answers.
    pub fn mark_in_flight(&mut self, ips: &[IpAddr]) {
        self.in_flight.extend(ips.iter().copied());
    }

    /// Forgets `ips` that could not be handed over, so a later flush asks again.
    pub fn release_in_flight(&mut self, ips: &[IpAddr]) {
        for ip in ips {
            self.in_flight.remove(ip);
        }
    }

    pub fn record_enrichment(&mut self, ip: IpAddr, mut enrichment: HopEnrichment) {
        self.in_flight.remove(&ip);
        if self.enrichment.len() >= Self::MAX_ENRICHMENT_ENTRIES
            && !self.enrichment.contains_key(&ip)
        {
            self.enrichment.clear();
        }
        enrichment.rdns = enrichment.rdns.filter(|name| !name.is_empty());
        self.enrichment.insert(ip, enrichment);
    }

    pub fn purge_expired(&mut self, now_unix_ms: UnixMs) {
        self.dns.purge_expired(now_unix_ms);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_generation_change_makes_empty_cached_ips_resolvable_again() {
        let ip = IpAddr::from([89, 160, 20, 112]);
        let mut hosts = HostResolver::default();
        hosts.record_enrichment(ip, HopEnrichment::default());
        assert!(hosts.needs_enrichment([ip]).is_empty());

        hosts.sync_enrichment_generation(0);
        assert!(hosts.needs_enrichment([ip]).is_empty());

        hosts.sync_enrichment_generation(1);
        assert_eq!(hosts.needs_enrichment([ip]), vec![ip]);
    }

    #[test]
    fn in_flight_ips_are_not_requested_again() {
        let ip = IpAddr::from([89, 160, 20, 112]);
        let other = IpAddr::from([89, 160, 20, 113]);
        let mut hosts = HostResolver::default();
        assert_eq!(hosts.needs_enrichment([ip, other]), vec![ip, other]);

        hosts.mark_in_flight(&[ip]);
        assert_eq!(hosts.needs_enrichment([ip, other]), vec![other]);

        hosts.release_in_flight(&[ip]);
        assert_eq!(hosts.needs_enrichment([ip]), vec![ip]);

        hosts.mark_in_flight(&[ip]);
        hosts.record_enrichment(ip, HopEnrichment::default());
        assert!(hosts.needs_enrichment([ip]).is_empty());
        hosts.sync_enrichment_generation(1);
        assert_eq!(hosts.needs_enrichment([ip]), vec![ip]);
    }
}
