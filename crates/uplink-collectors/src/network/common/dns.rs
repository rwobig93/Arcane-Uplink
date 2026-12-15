//! [`DnsCache`]: remote IP -> observed DNS name, fed by ETW DNS-Client
//! (Windows) or systemd-resolved varlink / port-53 parsing (Linux).
//!
//! Only *observed* answers go in here. DoH/DoT lookups are invisible to both
//! OS paths; callers must label those endpoints `HostSource::None` (or
//! enrichment rDNS), never guess.

use std::collections::{BTreeSet, HashMap};
use std::net::IpAddr;

use uplink_proto::query::UnixMs;

/// One observed DNS resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsObservation {
    /// Querying process, when the source reports it.
    pub pid: Option<u32>,
    pub query: String,
    pub answers: Vec<IpAddr>,
    pub ttl_secs: u32,
    pub ts_unix_ms: UnixMs,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    name: String,
    expires_unix_ms: UnixMs,
}

/// Bounded TTL cache. TTLs are clamped to `[min_ttl, max_ttl]` so zero-TTL
/// answers still attribute the connection that immediately follows them.
/// When full, expired entries are purged first, then the entry closest to
/// expiry is evicted.
#[derive(Debug, Clone)]
pub struct DnsCache {
    entries: HashMap<IpAddr, Entry>,
    /// `(expiry, ip)` of every entry, so purging and eviction only touch the
    /// soonest-expiring ones.
    by_expiry: BTreeSet<(UnixMs, IpAddr)>,
    capacity: usize,
    min_ttl_ms: i64,
    max_ttl_ms: i64,
}

impl Default for DnsCache {
    fn default() -> Self {
        Self::new(Self::DEFAULT_CAPACITY)
    }
}

impl DnsCache {
    pub const DEFAULT_CAPACITY: usize = 16_384;
    pub const DEFAULT_MIN_TTL_SECS: u32 = 60;
    pub const DEFAULT_MAX_TTL_SECS: u32 = 24 * 60 * 60;

    /// # Panics
    /// If `capacity == 0`.
    pub fn new(capacity: usize) -> Self {
        Self::with_ttl_bounds(
            capacity,
            Self::DEFAULT_MIN_TTL_SECS,
            Self::DEFAULT_MAX_TTL_SECS,
        )
    }

    /// # Panics
    /// If `capacity == 0` or `min_ttl_secs > max_ttl_secs`.
    pub fn with_ttl_bounds(capacity: usize, min_ttl_secs: u32, max_ttl_secs: u32) -> Self {
        assert!(capacity > 0, "capacity must be positive");
        assert!(min_ttl_secs <= max_ttl_secs, "min ttl exceeds max ttl");
        Self {
            entries: HashMap::new(),
            by_expiry: BTreeSet::new(),
            capacity,
            min_ttl_ms: i64::from(min_ttl_secs) * 1_000,
            max_ttl_ms: i64::from(max_ttl_secs) * 1_000,
        }
    }

    /// Records every answer of `observation`.
    pub fn observe(&mut self, observation: &DnsObservation) {
        for ip in &observation.answers {
            self.insert(
                *ip,
                &observation.query,
                observation.ttl_secs,
                observation.ts_unix_ms,
            );
        }
    }

    /// Inserts or refreshes `ip -> name` (latest observation wins).
    pub fn insert(&mut self, ip: IpAddr, name: &str, ttl_secs: u32, now_unix_ms: UnixMs) {
        let ttl_ms = (i64::from(ttl_secs) * 1_000).clamp(self.min_ttl_ms, self.max_ttl_ms);
        if !self.entries.contains_key(&ip) && self.entries.len() >= self.capacity {
            self.purge_expired(now_unix_ms);
            if self.entries.len() >= self.capacity {
                if let Some((_, evict)) = self.by_expiry.pop_first() {
                    self.entries.remove(&evict);
                }
            }
        }
        let expires_unix_ms = now_unix_ms.saturating_add(ttl_ms);
        let previous = self.entries.insert(
            ip,
            Entry {
                name: name.trim_end_matches('.').to_string(),
                expires_unix_ms,
            },
        );
        if let Some(previous) = previous {
            self.by_expiry.remove(&(previous.expires_unix_ms, ip));
        }
        self.by_expiry.insert((expires_unix_ms, ip));
    }

    /// Unexpired name for `ip`.
    pub fn lookup(&self, ip: &IpAddr, now_unix_ms: UnixMs) -> Option<&str> {
        self.entries
            .get(ip)
            .filter(|entry| entry.expires_unix_ms > now_unix_ms)
            .map(|entry| entry.name.as_str())
    }

    /// Removes expired entries; returns how many were removed.
    pub fn purge_expired(&mut self, now_unix_ms: UnixMs) -> usize {
        let mut removed = 0;
        while let Some(&(expires, ip)) = self.by_expiry.first() {
            if expires > now_unix_ms {
                break;
            }
            self.by_expiry.pop_first();
            self.entries.remove(&ip);
            removed += 1;
        }
        removed
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    fn ip(last: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(192, 0, 2, last))
    }

    #[test]
    fn observations_expire_after_clamped_ttl() {
        let mut cache = DnsCache::with_ttl_bounds(8, 10, 100);
        cache.observe(&DnsObservation {
            pid: Some(4),
            query: "example.com.".into(),
            answers: vec![ip(1), ip(2)],
            ttl_secs: 0,
            ts_unix_ms: 0,
        });
        assert_eq!(cache.lookup(&ip(1), 9_999), Some("example.com"));
        assert_eq!(cache.lookup(&ip(2), 10_000), None);

        cache.insert(ip(3), "long.example", 1_000_000, 0);
        assert!(cache.lookup(&ip(3), 99_999).is_some());
        assert!(cache.lookup(&ip(3), 100_000).is_none());
        assert_eq!(cache.purge_expired(100_000), 3);
        assert!(cache.is_empty());
    }

    #[test]
    fn latest_observation_wins() {
        let mut cache = DnsCache::new(4);
        cache.insert(ip(1), "old.example", 300, 0);
        cache.insert(ip(1), "new.example", 300, 1);
        assert_eq!(cache.lookup(&ip(1), 2), Some("new.example"));
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn full_cache_evicts_expired_then_soonest_expiry() {
        let mut cache = DnsCache::with_ttl_bounds(2, 1, 1_000);
        cache.insert(ip(1), "a", 1, 0);
        cache.insert(ip(2), "b", 500, 0);
        cache.insert(ip(3), "c", 500, 5_000);
        assert!(cache.lookup(&ip(1), 5_000).is_none());
        assert_eq!(cache.len(), 2);

        cache.insert(ip(4), "d", 1_000, 5_000);
        assert_eq!(cache.len(), 2);
        assert!(cache.lookup(&ip(2), 5_000).is_none());
        assert_eq!(cache.lookup(&ip(3), 5_000), Some("c"));
        assert_eq!(cache.lookup(&ip(4), 5_000), Some("d"));
    }

    #[test]
    fn refreshing_an_entry_keeps_the_expiry_index_in_step() {
        let mut cache = DnsCache::with_ttl_bounds(2, 1, 1_000);
        cache.insert(ip(1), "a", 10, 0);
        cache.insert(ip(1), "a", 500, 0);
        cache.insert(ip(2), "b", 100, 0);
        assert_eq!(cache.by_expiry.len(), cache.len());
        // ip(1) now outlives ip(2); its stale 10s slot must not matter.
        cache.insert(ip(3), "c", 300, 0);
        assert_eq!(cache.lookup(&ip(1), 1), Some("a"));
        assert!(cache.lookup(&ip(2), 1).is_none());
        assert_eq!(cache.by_expiry.len(), cache.len());
        assert_eq!(cache.purge_expired(400_000), 1);
        assert_eq!(cache.by_expiry.len(), cache.len());
    }

    /// Timing record: 10k inserts into a full default-size cache.
    #[test]
    #[ignore = "timing"]
    fn timing_inserts_into_a_full_cache() {
        let mut cache = DnsCache::default();
        for i in 0..DnsCache::DEFAULT_CAPACITY as u32 {
            cache.insert(IpAddr::V4(Ipv4Addr::from(i)), "n", 3_600, i64::from(i));
        }
        let start = std::time::Instant::now();
        for i in 0..10_000u32 {
            let ip = IpAddr::V4(Ipv4Addr::from(1_000_000 + i));
            cache.insert(ip, "n", 3_600, 20_000 + i64::from(i));
        }
        eprintln!("10k inserts into full cache: {:?}", start.elapsed());
        assert_eq!(cache.len(), DnsCache::DEFAULT_CAPACITY);
    }
}
