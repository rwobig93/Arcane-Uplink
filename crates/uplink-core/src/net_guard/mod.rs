//! The single egress guard for everything the privileged agent is asked to
//! send to (security review finding F2, SSRF; `docs/security/privilege-boundary-review.md`).
//!
//! The agent runs as LocalSystem (Windows) or with `CAP_NET_RAW`/`CAP_NET_ADMIN`
//! (Linux), so any `Configure`-tier caller who can set a notifier URL or a
//! service-check target can aim a privileged process at the host's own network
//! position. Alert channels (`uplink-agent`) and service checks
//! (`uplink-collectors`) once carried separate validators; this module is the
//! union of both, and there is no second implementation left to drift from it.
//!
//! One destination passes through two gates:
//!
//! 1. **Gate one, before any socket** ([`NetGuard::validate_url`] /
//!    [`NetGuard::validate_host`]): scheme allow-list, no embedded
//!    credentials, host present, and an IP-literal host classified
//!    immediately.
//! 2. **Gate two, after DNS** ([`NetGuard::check_url`] /
//!    [`NetGuard::check_host`]): *every* resolved address is classified, and
//!    the caller is handed back the [`CheckedDestination`] it must pin the
//!    connection to. Re-resolving instead of using that address would reopen
//!    the DNS-rebinding window the second gate exists to close.
//!
//! Callers run both gates when a destination is saved *and* again immediately
//! before every send, and once more per redirect hop if their policy allows
//! any ([`GuardPolicy::max_redirects`]).
//!
//! Per-caller differences are [`GuardPolicy`] values, never a weaker code
//! path: [`GuardPolicy::strict`] (the [`Default`]) is the alert-channel policy
//! and [`GuardPolicy::service_check`] differs only in its redirect cap and
//! timeouts. The LAN opt-in ([`GuardPolicy::with_private_networks`]) unlocks
//! loopback/private/link-local/CGNAT/unique-local only - unspecified,
//! multicast, broadcast, documentation, benchmarking and reserved space are
//! refused for every caller, opted in or not.
//! [`GuardPolicy::with_this_computer`] unlocks loopback alone; mail channels
//! use it.
//!
//! A caller that sends HTTP asks [`ProxyRouter::route`] instead of calling the
//! second gate itself: it runs both gates and decides between a pinned direct
//! connection and a proxy.
//!
//! No rejection message carries the host or URL: for a webhook channel the
//! URL *is* the secret, and these strings reach `actions_log` and `Read`-tier
//! IPC callers (finding F1).

pub mod address;
#[cfg(feature = "http-client")]
mod client;
pub mod policy;
pub mod proxy;
pub mod url;

use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use ::url::Url;
use async_trait::async_trait;
use thiserror::Error;

pub use address::{classify, is_this_computer, AddressClass};
pub use policy::{
    validate_condition_count, validate_interval_secs, validate_timeout_ms, GuardPolicy,
    SchemeAllowList, MAX_BODY_BYTES, MAX_CHECK_REDIRECTS, MAX_CONDITIONS, MAX_INTERVAL_SECS,
    MAX_TIMEOUT_MS, MIN_INTERVAL_SECS, MIN_TIMEOUT_MS,
};
pub use proxy::{
    BypassList, EffectiveProxy, ProxyConfigError, ProxyError, ProxyLogin, ProxyOrigin, ProxyRouter,
    ProxyServer, ProxySetting, Route, RouteError, Via,
};
pub use url::SafeUrl;

/// Why a destination was refused.
///
/// No variant carries the host, the address or the URL - only the *class* of
/// the problem, because these messages are persisted and handed back over
/// IPC.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum GuardError {
    #[error("the destination URL could not be parsed")]
    Malformed,
    #[error("URL scheme '{scheme}' is not allowed (allowed: {allowed})")]
    Scheme {
        scheme: String,
        allowed: &'static str,
    },
    #[error("the destination URL must not embed credentials")]
    Credentials,
    #[error("the destination has no host")]
    MissingHost,
    #[error("the destination is a {class} address, which the agent refuses to send to")]
    BlockedAddress { class: AddressClass },
    #[error("the destination host resolved to no addresses")]
    Unresolvable,
    #[error("the destination host could not be resolved")]
    ResolutionFailed,
    #[error("{field} must be between {min} and {max}, got {value}")]
    OutOfRange {
        field: &'static str,
        value: u64,
        min: u64,
        max: u64,
    },
}

/// Name-to-address lookup, behind a trait so a test can make resolution
/// change between two calls (DNS rebinding) without a network.
#[async_trait]
pub trait HostResolver: Send + Sync {
    async fn lookup(&self, host: &str, port: u16) -> Result<Vec<IpAddr>, GuardError>;
}

/// The host's own resolver.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemResolver;

#[async_trait]
impl HostResolver for SystemResolver {
    async fn lookup(&self, host: &str, port: u16) -> Result<Vec<IpAddr>, GuardError> {
        let resolved = tokio::net::lookup_host((host, port))
            .await
            .map_err(|_| GuardError::ResolutionFailed)?;
        Ok(resolved.map(|socket| socket.ip()).collect())
    }
}

/// A destination that passed both gates, plus the addresses it resolved to.
///
/// Holding the checked address is the point: the caller connects to
/// [`Self::pinned`] rather than resolving the name again, so a rebinding
/// answer cannot land between the check and the connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedDestination {
    url: Option<SafeUrl>,
    host: String,
    port: u16,
    addresses: Vec<IpAddr>,
}

impl CheckedDestination {
    pub fn url(&self) -> Option<&SafeUrl> {
        self.url.as_ref()
    }

    /// The URL to actually request. Never log this.
    pub fn request_url(&self) -> Option<&Url> {
        self.url.as_ref().map(SafeUrl::as_request_url)
    }

    pub fn into_url(self) -> Option<Url> {
        self.url.map(SafeUrl::into_url)
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Every address the host resolved to, all of them checked.
    pub fn addresses(&self) -> &[IpAddr] {
        &self.addresses
    }

    /// Every checked address with the port, for a client that tries them in
    /// turn.
    pub fn socket_addresses(&self) -> Vec<SocketAddr> {
        self.addresses
            .iter()
            .map(|address| SocketAddr::new(*address, self.port))
            .collect()
    }

    /// Whether a connection can only end on this computer.
    pub fn is_this_computer(&self) -> bool {
        self.addresses.iter().copied().all(is_this_computer)
    }

    /// Whether every address is an ordinary internet address.
    pub fn is_public(&self) -> bool {
        self.addresses
            .iter()
            .all(|address| classify(*address).is_global())
    }

    /// The address the connection must be pinned to. Never empty: a
    /// destination that resolved to nothing is [`GuardError::Unresolvable`].
    pub fn pinned(&self) -> SocketAddr {
        SocketAddr::new(self.addresses[0], self.port)
    }
}

/// Validates every user-supplied destination before a socket is opened.
#[derive(Clone)]
pub struct NetGuard {
    policy: GuardPolicy,
    resolver: Arc<dyn HostResolver>,
}

impl Default for NetGuard {
    fn default() -> Self {
        Self::strict()
    }
}

impl fmt::Debug for NetGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NetGuard")
            .field("policy", &self.policy)
            .finish_non_exhaustive()
    }
}

impl NetGuard {
    pub fn new(policy: GuardPolicy) -> Self {
        Self {
            policy,
            resolver: Arc::new(SystemResolver),
        }
    }

    /// The default policy: `https` only, no non-routable destination, no
    /// redirects.
    pub fn strict() -> Self {
        Self::new(GuardPolicy::strict())
    }

    /// Swaps the resolver. Used by tests to simulate a rebinding answer.
    pub fn with_resolver(mut self, resolver: Arc<dyn HostResolver>) -> Self {
        self.resolver = resolver;
        self
    }

    /// The same guard, resolver included, under another policy.
    pub fn with_policy(mut self, policy: GuardPolicy) -> Self {
        self.policy = policy;
        self
    }

    pub fn policy(&self) -> &GuardPolicy {
        &self.policy
    }

    /// Gate one for a URL: scheme, credentials, host, and the address itself
    /// when the host is an IP literal.
    pub fn validate_url(&self, raw: &str) -> Result<SafeUrl, GuardError> {
        let parsed = Url::parse(raw.trim()).map_err(|_| GuardError::Malformed)?;
        let scheme = parsed.scheme();
        if !self.policy.schemes().allows(scheme) {
            return Err(GuardError::Scheme {
                scheme: scheme.to_string(),
                allowed: self.policy.schemes().label(),
            });
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(GuardError::Credentials);
        }
        let safe = SafeUrl::new(parsed);
        if safe.host().is_empty() {
            return Err(GuardError::MissingHost);
        }
        self.validate_host(safe.host())?;
        Ok(safe)
    }

    /// Gate one for a bare host (SMTP, TCP/TLS/DNS checks). A hostname passes
    /// here precisely because it is not yet an address - gate two is what
    /// judges it.
    pub fn validate_host(&self, host: &str) -> Result<(), GuardError> {
        let host = host.trim();
        if host.is_empty() {
            return Err(GuardError::MissingHost);
        }
        match host.trim_matches(['[', ']']).parse::<IpAddr>() {
            Ok(address) => self.validate_address(address),
            Err(_) => Ok(()),
        }
    }

    /// Gate two: every address a host resolved to.
    pub fn validate_resolved(&self, addresses: &[IpAddr]) -> Result<(), GuardError> {
        for address in addresses {
            self.validate_address(*address)?;
        }
        Ok(())
    }

    /// Classifies one address against the policy. Pure and synchronous, so
    /// every range is table-testable.
    pub fn validate_address(&self, address: IpAddr) -> Result<(), GuardError> {
        let class = classify(address);
        let allowed = if class.is_global() {
            true
        } else if class.is_never_allowed() {
            false
        } else {
            self.policy.allows_private_networks()
                || (self.policy.allows_split_dns() && class != AddressClass::LinkLocal)
                || (self.policy.allows_this_computer() && is_this_computer(address))
        };
        if allowed {
            Ok(())
        } else {
            Err(GuardError::BlockedAddress { class })
        }
    }

    /// Both gates for a raw URL string: parse and vet it, resolve the host,
    /// then vet every answer.
    ///
    /// Run this when a destination is saved *and* again immediately before
    /// each send: the answer may have changed in between, and only the
    /// address returned here is safe to connect to.
    pub async fn check_url(&self, raw: &str) -> Result<CheckedDestination, GuardError> {
        let url = self.validate_url(raw)?;
        self.check_safe_url(&url).await
    }

    /// Gate two for an already-validated URL - a redirect hop, which must be
    /// re-validated and re-pinned like any other destination.
    pub async fn check_safe_url(&self, url: &SafeUrl) -> Result<CheckedDestination, GuardError> {
        let port = url.port().ok_or(GuardError::MissingHost)?;
        let mut destination = self.check_host(url.host(), port).await?;
        destination.url = Some(url.clone());
        Ok(destination)
    }

    /// The addresses of `host`, not yet checked; a literal is its own answer.
    async fn lookup(&self, host: &str, port: u16) -> Result<Vec<IpAddr>, GuardError> {
        match host.parse::<IpAddr>() {
            Ok(address) => Ok(vec![address]),
            Err(_) => self.resolver.lookup(host, port).await,
        }
    }

    /// [`Self::lookup`] that gives up after `limit`.
    async fn lookup_within(
        &self,
        host: &str,
        port: u16,
        limit: Duration,
    ) -> Result<Vec<IpAddr>, GuardError> {
        tokio::time::timeout(limit, self.lookup(host, port))
            .await
            .unwrap_or(Err(GuardError::ResolutionFailed))
    }

    /// Both gates for a bare `host:port` destination.
    pub async fn check_host(
        &self,
        host: &str,
        port: u16,
    ) -> Result<CheckedDestination, GuardError> {
        let host = host.trim().trim_matches(['[', ']']);
        self.validate_host(host)?;
        let addresses = self.lookup(host, port).await?;
        if addresses.is_empty() {
            return Err(GuardError::Unresolvable);
        }
        self.validate_resolved(&addresses)?;
        Ok(CheckedDestination {
            url: None,
            host: host.to_string(),
            port,
            addresses,
        })
    }
}
