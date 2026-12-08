//! Reverse-DNS (PTR) resolution with a bounded, TTL-aware cache and rate
//! limiting, so bursty callers (e.g. the network collectors seeing many new
//! connections at once) don't hammer the configured resolver.
//!
//! The actual DNS I/O is behind the [`PtrLookupBackend`] trait so
//! [`ReverseDnsResolver`]'s cache/rate-limit behaviour can be unit tested
//! without a real resolver or network access (see the `cache_hit_*` tests at
//! the bottom of this file). [`HickoryPtrLookupBackend`] is the real,
//! network-performing implementation, built on hickory-resolver.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use hickory_resolver::config::ResolverOpts;
use hickory_resolver::{Resolver, TokioResolver};
use lru::LruCache;
use parking_lot::Mutex;
use thiserror::Error;

/// Error returned by [`ReverseDnsResolver::resolve`] and backend
/// constructors.
#[derive(Debug, Error)]
pub enum RdnsError {
    #[error("failed to build DNS resolver: {0}")]
    BuildResolver(String),
    #[error("PTR lookup failed for {ip}: {source}")]
    Lookup {
        ip: IpAddr,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
}

/// Performs the actual PTR lookup for one IP, with no caching or rate
/// limiting of its own - both are [`ReverseDnsResolver`]'s job so they apply
/// uniformly regardless of backend.
#[async_trait]
pub trait PtrLookupBackend: Send + Sync {
    /// Resolves `ip` to a hostname, or `Ok(None)` if the resolver reached a
    /// definitive "no PTR record" answer (as opposed to a lookup failure).
    async fn ptr_lookup(&self, ip: IpAddr) -> Result<Option<String>, RdnsError>;
}

/// [`PtrLookupBackend`] backed by a real hickory-resolver [`TokioResolver`]
/// using the OS's configured nameservers.
pub struct HickoryPtrLookupBackend {
    resolver: TokioResolver,
}

impl HickoryPtrLookupBackend {
    /// Builds a backend using the system's configured DNS servers
    /// (`/etc/resolv.conf` on Linux, the Windows resolver API on Windows).
    pub fn from_system_config() -> Result<Self, RdnsError> {
        let mut opts = ResolverOpts::default();
        // hickory-resolver's own response cache is disabled in favour of
        // ReverseDnsResolver's LRU+TTL cache, which is what the rate limiter
        // and cache-hit tests reason about; keeping a single cache layer
        // avoids surprising double-caching semantics.
        opts.cache_size = 0;
        // A dead or slow resolver must not hold a lookup for the default
        // multi-second timeout and retries.
        opts.timeout = Duration::from_secs(2);
        opts.attempts = 1;
        let mut builder =
            Resolver::builder_tokio().map_err(|e| RdnsError::BuildResolver(e.to_string()))?;
        *builder.options_mut() = opts;
        let resolver = builder
            .build()
            .map_err(|e| RdnsError::BuildResolver(e.to_string()))?;
        Ok(Self { resolver })
    }
}

#[async_trait]
impl PtrLookupBackend for HickoryPtrLookupBackend {
    async fn ptr_lookup(&self, ip: IpAddr) -> Result<Option<String>, RdnsError> {
        match self.resolver.reverse_lookup(ip).await {
            Ok(lookup) => Ok(lookup
                .answers()
                .iter()
                .find_map(|record| match &record.data {
                    hickory_resolver::proto::rr::RData::PTR(name) => Some(name.0.to_string()),
                    _ => None,
                })),
            Err(err) => {
                // A definitive NXDOMAIN-style "no records" response is not a
                // failure - it just means this address has no PTR record.
                if err.is_no_records_found() {
                    Ok(None)
                } else {
                    Err(RdnsError::Lookup {
                        ip,
                        source: Box::new(err),
                    })
                }
            }
        }
    }
}

/// Simple async token-bucket rate limiter, shared by all callers of one
/// [`ReverseDnsResolver`]. Bounds burst size to `capacity` tokens and
/// refills at `refill_per_sec` tokens/second, so a burst of new connections
/// (e.g. from the network collectors) is smoothed out instead of generating
/// one resolver query per IP simultaneously.
struct RateLimiter {
    capacity: f64,
    refill_per_sec: f64,
    state: Mutex<(f64, Instant)>,
}

impl RateLimiter {
    fn new(capacity: u32, refill_per_sec: u32) -> Self {
        let capacity = capacity.max(1) as f64;
        Self {
            capacity,
            refill_per_sec: refill_per_sec.max(1) as f64,
            state: Mutex::new((capacity, Instant::now())),
        }
    }

    /// Waits (asynchronously) until at least one token is available, then
    /// consumes it.
    async fn acquire(&self) {
        loop {
            let wait = {
                let mut state = self.state.lock();
                let (tokens, last_refill) = &mut *state;
                let elapsed = last_refill.elapsed().as_secs_f64();
                *tokens = (*tokens + elapsed * self.refill_per_sec).min(self.capacity);
                *last_refill = Instant::now();
                if *tokens >= 1.0 {
                    *tokens -= 1.0;
                    None
                } else {
                    let deficit = 1.0 - *tokens;
                    Some(Duration::from_secs_f64(deficit / self.refill_per_sec))
                }
            };
            match wait {
                None => return,
                Some(d) => tokio::time::sleep(d).await,
            }
        }
    }
}

#[derive(Clone)]
struct CacheEntry {
    hostname: Option<String>,
    expires_at: Instant,
}

/// Configuration for [`ReverseDnsResolver::new`].
#[derive(Debug, Clone, Copy)]
pub struct ReverseDnsConfig {
    /// Maximum number of entries the LRU cache holds at once.
    pub cache_capacity: usize,
    /// How long a cached answer (positive or negative) is served before a
    /// fresh lookup is performed.
    pub cache_ttl: Duration,
    /// Maximum burst size of concurrent/immediate lookups before the rate
    /// limiter starts delaying callers.
    pub rate_limit_burst: u32,
    /// Sustained lookup rate (queries/second) once the burst allowance is
    /// exhausted.
    pub rate_limit_per_sec: u32,
}

impl Default for ReverseDnsConfig {
    fn default() -> Self {
        Self {
            cache_capacity: 4096,
            cache_ttl: Duration::from_secs(300),
            rate_limit_burst: 32,
            rate_limit_per_sec: 20,
        }
    }
}

/// Reverse-DNS resolver with a bounded LRU+TTL cache and rate limiting in
/// front of a [`PtrLookupBackend`].
pub struct ReverseDnsResolver {
    backend: Arc<dyn PtrLookupBackend>,
    cache: Mutex<LruCache<IpAddr, CacheEntry>>,
    ttl: Duration,
    limiter: RateLimiter,
}

impl ReverseDnsResolver {
    /// Builds a resolver around the real system DNS configuration.
    pub fn with_system_resolver(config: ReverseDnsConfig) -> Result<Self, RdnsError> {
        Ok(Self::new(
            Arc::new(HickoryPtrLookupBackend::from_system_config()?),
            config,
        ))
    }

    /// Builds a resolver around any [`PtrLookupBackend`] (a real one, or a
    /// mock/test double).
    pub fn new(backend: Arc<dyn PtrLookupBackend>, config: ReverseDnsConfig) -> Self {
        let capacity = std::num::NonZeroUsize::new(config.cache_capacity.max(1))
            .expect("cache_capacity clamped to at least 1");
        Self {
            backend,
            cache: Mutex::new(LruCache::new(capacity)),
            ttl: config.cache_ttl,
            limiter: RateLimiter::new(config.rate_limit_burst, config.rate_limit_per_sec),
        }
    }

    /// Resolves `ip` to a hostname, serving from cache when the entry is
    /// still within its TTL. Only cache misses go through the rate limiter
    /// and hit the backend.
    pub async fn resolve(&self, ip: IpAddr) -> Result<Option<String>, RdnsError> {
        if let Some(entry) = self.cached(ip) {
            return Ok(entry.hostname);
        }

        self.limiter.acquire().await;

        // Re-check the cache after acquiring a rate-limit slot: another
        // in-flight call for the same IP may have populated it while we
        // waited.
        if let Some(entry) = self.cached(ip) {
            return Ok(entry.hostname);
        }

        let hostname = self.backend.ptr_lookup(ip).await?;
        self.cache.lock().put(
            ip,
            CacheEntry {
                hostname: hostname.clone(),
                expires_at: Instant::now() + self.ttl,
            },
        );
        Ok(hostname)
    }

    fn cached(&self, ip: IpAddr) -> Option<CacheEntry> {
        let mut cache = self.cache.lock();
        match cache.get(&ip) {
            Some(entry) if entry.expires_at > Instant::now() => Some(entry.clone()),
            Some(_) => {
                cache.pop(&ip);
                None
            }
            None => None,
        }
    }

    /// Number of live (non-expired) cache entries; primarily for tests.
    #[cfg(test)]
    fn cache_len(&self) -> usize {
        self.cache.lock().len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingBackend {
        calls: AtomicUsize,
        hostname: Option<String>,
    }

    #[async_trait]
    impl PtrLookupBackend for CountingBackend {
        async fn ptr_lookup(&self, _ip: IpAddr) -> Result<Option<String>, RdnsError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(self.hostname.clone())
        }
    }

    fn fast_config() -> ReverseDnsConfig {
        ReverseDnsConfig {
            cache_capacity: 16,
            cache_ttl: Duration::from_secs(60),
            rate_limit_burst: 100,
            rate_limit_per_sec: 100,
        }
    }

    #[tokio::test]
    async fn second_lookup_within_ttl_is_served_from_cache() {
        let backend = Arc::new(CountingBackend {
            calls: AtomicUsize::new(0),
            hostname: Some("example.test".to_string()),
        });
        let resolver = ReverseDnsResolver::new(backend.clone(), fast_config());
        let ip: IpAddr = "203.0.113.5".parse().unwrap();

        let first = resolver.resolve(ip).await.unwrap();
        let second = resolver.resolve(ip).await.unwrap();

        assert_eq!(first.as_deref(), Some("example.test"));
        assert_eq!(second.as_deref(), Some("example.test"));
        assert_eq!(
            backend.calls.load(Ordering::SeqCst),
            1,
            "second lookup within TTL must not re-resolve"
        );
    }

    #[tokio::test]
    async fn expired_entry_triggers_a_fresh_resolution() {
        let backend = Arc::new(CountingBackend {
            calls: AtomicUsize::new(0),
            hostname: Some("example.test".to_string()),
        });
        let mut config = fast_config();
        config.cache_ttl = Duration::from_millis(1);
        let resolver = ReverseDnsResolver::new(backend.clone(), config);
        let ip: IpAddr = "203.0.113.6".parse().unwrap();

        resolver.resolve(ip).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        resolver.resolve(ip).await.unwrap();

        assert_eq!(backend.calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn negative_answers_are_cached_too() {
        let backend = Arc::new(CountingBackend {
            calls: AtomicUsize::new(0),
            hostname: None,
        });
        let resolver = ReverseDnsResolver::new(backend.clone(), fast_config());
        let ip: IpAddr = "203.0.113.7".parse().unwrap();

        assert_eq!(resolver.resolve(ip).await.unwrap(), None);
        assert_eq!(resolver.resolve(ip).await.unwrap(), None);
        assert_eq!(backend.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn cache_is_bounded_by_capacity() {
        let backend = Arc::new(CountingBackend {
            calls: AtomicUsize::new(0),
            hostname: Some("h".to_string()),
        });
        let mut config = fast_config();
        config.cache_capacity = 4;
        let resolver = ReverseDnsResolver::new(backend, config);

        for i in 0..10u8 {
            let ip: IpAddr = std::net::Ipv4Addr::new(203, 0, 113, i).into();
            resolver.resolve(ip).await.unwrap();
        }
        assert!(resolver.cache_len() <= 4);
    }

    #[tokio::test]
    async fn rate_limiter_delays_bursts_beyond_capacity() {
        let backend = Arc::new(CountingBackend {
            calls: AtomicUsize::new(0),
            hostname: Some("h".to_string()),
        });
        let config = ReverseDnsConfig {
            cache_capacity: 32,
            cache_ttl: Duration::from_secs(60),
            rate_limit_burst: 2,
            rate_limit_per_sec: 1000, // fast refill so the test stays quick
        };
        let resolver = ReverseDnsResolver::new(backend, config);

        let start = Instant::now();
        for i in 0..5u8 {
            let ip: IpAddr = std::net::Ipv4Addr::new(198, 51, 100, i).into();
            resolver.resolve(ip).await.unwrap();
        }
        // 5 distinct IPs against a burst of 2 must take at least a little
        // wall-clock time (i.e. the limiter actually throttled), without
        // asserting an exact duration (would be flaky under CI load).
        assert!(start.elapsed() >= Duration::from_millis(1));
    }
}
