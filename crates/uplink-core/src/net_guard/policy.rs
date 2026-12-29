//! [`GuardPolicy`]: the per-caller differences between two otherwise
//! identical egress guards, expressed as explicit values.
//!
//! Every field defaults to the strictest setting, so a caller that forgets to
//! configure something gets the alert-channel policy (`https` only, no LAN, no
//! redirects) rather than an open one. Relaxations are opt-in and named.

use std::time::Duration;

use super::GuardError;

/// Smallest accepted check interval, mirroring the reachability probe floor.
pub const MIN_INTERVAL_SECS: u32 = 5;
/// Largest accepted check interval (one day).
pub const MAX_INTERVAL_SECS: u32 = 86_400;
pub const MIN_TIMEOUT_MS: u32 = 100;
pub const MAX_TIMEOUT_MS: u32 = 30_000;
/// Conditions one service check may carry.
pub const MAX_CONDITIONS: usize = 16;
/// Response bytes read before the body is truncated.
pub const MAX_BODY_BYTES: usize = 64 * 1024;
/// Redirect hops a service check re-validates and follows.
pub const MAX_CHECK_REDIRECTS: u8 = 3;

/// Which URL schemes a caller may send to. Anything not listed is refused,
/// so a new scheme cannot leak in by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SchemeAllowList {
    /// Transport security is mandatory.
    #[default]
    HttpsOnly,
    /// Plaintext `http` as well - an explicit per-caller opt-in.
    HttpsOrHttp,
}

impl SchemeAllowList {
    pub fn allows(self, scheme: &str) -> bool {
        match self {
            Self::HttpsOnly => scheme == "https",
            Self::HttpsOrHttp => scheme == "https" || scheme == "http",
        }
    }

    /// Rendered in a rejection message, so it must stay input-free.
    pub fn label(self) -> &'static str {
        match self {
            Self::HttpsOnly => "https",
            Self::HttpsOrHttp => "https, http",
        }
    }
}

/// What one caller is allowed to reach, and with what caps.
///
/// Destination policy (scheme, LAN opt-in) and transport caps (redirects,
/// timeouts, body) live together because they are decided together: a caller
/// that may follow redirects must also re-validate every hop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuardPolicy {
    schemes: SchemeAllowList,
    allow_private_networks: bool,
    allow_this_computer: bool,
    allow_split_dns: bool,
    max_redirects: u8,
    timeout: Duration,
    connect_timeout: Option<Duration>,
    max_body_bytes: usize,
}

impl Default for GuardPolicy {
    fn default() -> Self {
        Self::strict()
    }
}

impl GuardPolicy {
    /// The default, and the alert-channel policy: `https` only, no
    /// non-routable destination, no redirect followed at all, 5 s connect /
    /// 15 s total.
    ///
    /// Redirects are capped at zero here because the notifier client cannot
    /// re-validate a hop before connecting to it.
    pub const fn strict() -> Self {
        Self {
            schemes: SchemeAllowList::HttpsOnly,
            allow_private_networks: false,
            allow_this_computer: false,
            allow_split_dns: false,
            max_redirects: 0,
            timeout: Duration::from_secs(15),
            connect_timeout: Some(Duration::from_secs(5)),
            max_body_bytes: MAX_BODY_BYTES,
        }
    }

    /// The service-check policy: same destination rules, but redirects may be
    /// followed because the check executor re-validates and re-pins every
    /// hop, and the overall timeout is the target's own (validated) value.
    pub const fn service_check() -> Self {
        Self {
            max_redirects: MAX_CHECK_REDIRECTS,
            timeout: Duration::from_secs(10),
            connect_timeout: None,
            ..Self::strict()
        }
    }

    /// Allow plaintext `http` as well as `https`.
    pub const fn with_plaintext_http(mut self) -> Self {
        self.schemes = SchemeAllowList::HttpsOrHttp;
        self
    }

    /// Opt in to loopback/private/link-local/CGNAT/unique-local destinations
    /// for a deliberate LAN check. Unspecified, multicast, broadcast,
    /// documentation, benchmarking and reserved space stay refused.
    pub const fn with_private_networks(mut self) -> Self {
        self.allow_private_networks = true;
        self
    }

    /// Opt in to loopback only: a service on this computer, and nothing else
    /// on the local network.
    pub const fn with_this_computer(mut self) -> Self {
        self.allow_this_computer = true;
        self
    }

    /// For a host fixed at build time, which a network may serve from an
    /// address of its own. Unlike [`Self::with_private_networks`] this does not
    /// mark the destination as local: a public answer may still use a proxy.
    /// Never for a host a caller or a redirect chose.
    pub const fn with_split_dns(mut self) -> Self {
        self.allow_split_dns = true;
        self
    }

    pub const fn with_max_redirects(mut self, hops: u8) -> Self {
        self.max_redirects = hops;
        self
    }

    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Applies a user-supplied timeout after range-checking it, so an
    /// out-of-range value is refused rather than silently clamped.
    pub fn with_timeout_ms(self, timeout_ms: u32) -> Result<Self, GuardError> {
        validate_timeout_ms(timeout_ms)?;
        Ok(self.with_timeout(Duration::from_millis(u64::from(timeout_ms))))
    }

    pub const fn with_max_body_bytes(mut self, bytes: usize) -> Self {
        self.max_body_bytes = bytes;
        self
    }

    pub fn schemes(&self) -> SchemeAllowList {
        self.schemes
    }

    pub fn allows_private_networks(&self) -> bool {
        self.allow_private_networks
    }

    pub fn allows_this_computer(&self) -> bool {
        self.allow_this_computer
    }

    pub fn allows_split_dns(&self) -> bool {
        self.allow_split_dns
    }

    pub fn max_redirects(&self) -> u8 {
        self.max_redirects
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    pub fn connect_timeout(&self) -> Option<Duration> {
        self.connect_timeout
    }

    pub fn max_body_bytes(&self) -> usize {
        self.max_body_bytes
    }
}

fn range_error(field: &'static str, value: u64, min: u64, max: u64) -> GuardError {
    GuardError::OutOfRange {
        field,
        value,
        min,
        max,
    }
}

pub fn validate_interval_secs(value: u32) -> Result<(), GuardError> {
    if (MIN_INTERVAL_SECS..=MAX_INTERVAL_SECS).contains(&value) {
        return Ok(());
    }
    Err(range_error(
        "interval_secs",
        u64::from(value),
        u64::from(MIN_INTERVAL_SECS),
        u64::from(MAX_INTERVAL_SECS),
    ))
}

pub fn validate_timeout_ms(value: u32) -> Result<(), GuardError> {
    if (MIN_TIMEOUT_MS..=MAX_TIMEOUT_MS).contains(&value) {
        return Ok(());
    }
    Err(range_error(
        "timeout_ms",
        u64::from(value),
        u64::from(MIN_TIMEOUT_MS),
        u64::from(MAX_TIMEOUT_MS),
    ))
}

pub fn validate_condition_count(value: usize) -> Result<(), GuardError> {
    if (1..=MAX_CONDITIONS).contains(&value) {
        return Ok(());
    }
    Err(range_error(
        "conditions",
        value as u64,
        1,
        MAX_CONDITIONS as u64,
    ))
}
