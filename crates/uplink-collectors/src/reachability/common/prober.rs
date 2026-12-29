//! [`Prober`]: per-OS ping + trace backend.

use std::net::IpAddr;
use std::time::Duration;

use async_trait::async_trait;
use thiserror::Error;
use uplink_proto::reachability::{
    AddressFamily, ProbeFailure, ProbeFailureKind, ProbeMode, ProbeModes, ProbeProtocol,
    ReachabilityCapabilities, Target, TraceStrategy,
};

use super::limits::ProbeLimits;

/// Gap between the echoes of one ping series. Not caller-controlled: with
/// [`ProbeLimits::max_ping_count`] it is what bounds the packet *rate* of a
/// single run.
pub const PROBE_SPACING: Duration = Duration::from_millis(200);

/// A target with its resolved destination address.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedTarget {
    pub target: Target,
    pub address: IpAddr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PingOptions {
    pub count: u32,
    pub interval: Duration,
    pub timeout: Duration,
}

impl PingOptions {
    /// Refuses an out-of-range target instead of clamping it (finding F3).
    ///
    /// The engine already refuses one at the configure boundary, so this is
    /// the second gate: a target that reached the prober another way - one
    /// persisted by an older build, or written straight into the settings
    /// store - still cannot turn the privileged agent into a flood tool.
    pub fn for_target(target: &Target, limits: ProbeLimits) -> Result<Self, ProbeError> {
        limits
            .validate(target)
            .map_err(|err| ProbeError::Io(err.to_string()))?;
        Ok(Self {
            count: target.ping_count,
            interval: PROBE_SPACING,
            timeout: Duration::from_millis(u64::from(target.timeout_ms)),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TraceOptions {
    pub max_hops: u8,
    pub probes_per_hop: u32,
    pub timeout: Duration,
    /// Degraded probers only support [`TraceStrategy::Classic`].
    pub strategy: TraceStrategy,
}

impl TraceOptions {
    /// Refuses an out-of-range target instead of clamping it; see
    /// [`PingOptions::for_target`]. A trace sends
    /// `max_hops * probes_per_hop` packets, so `max_hops` is a volume bound.
    pub fn for_target(target: &Target, limits: ProbeLimits) -> Result<Self, ProbeError> {
        limits
            .validate(target)
            .map_err(|err| ProbeError::Io(err.to_string()))?;
        Ok(Self {
            max_hops: target.max_hops,
            probes_per_hop: 3,
            timeout: Duration::from_millis(u64::from(target.timeout_ms)),
            strategy: target.strategy,
        })
    }
}

/// Per-probe RTTs of a ping series (`None` = lost), in send order.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PingSeries {
    pub rtts_ms: Vec<Option<f64>>,
}

/// Per-probe RTTs at one TTL. `address` is the (last) responder, if any.
#[derive(Debug, Clone, PartialEq)]
pub struct HopSeries {
    pub ttl: u8,
    pub address: Option<IpAddr>,
    pub rtts_ms: Vec<Option<f64>>,
    /// The destination itself answered at this TTL.
    pub is_destination: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProbeError {
    #[error("could not resolve target: {0}")]
    Resolve(String),
    #[error("protocol {0:?} not supported in this mode")]
    Unsupported(ProbeProtocol),
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    #[error("probe timed out")]
    Timeout,
    #[error("i/o error: {0}")]
    Io(String),
    /// The proxy failed, not the target. Io on the wire: a kind of its own
    /// would not decode in an older app.
    #[error("proxy error: {0}")]
    Proxy(String),
    /// Routers still answered at the last hop the target allows. Nothing was
    /// learned about the target, so this is not packet loss.
    #[error("the target was not reached within {0} hops; raise its maximum hops, or look for a routing loop")]
    HopLimit(u8),
}

impl ProbeError {
    /// Wire representation stored on `ProbeRun::failure`.
    pub fn to_failure(&self) -> ProbeFailure {
        let kind = match self {
            ProbeError::Resolve(_) => ProbeFailureKind::ResolveFailed,
            ProbeError::Unsupported(_) => ProbeFailureKind::UnsupportedProtocol,
            ProbeError::PermissionDenied(_) => ProbeFailureKind::PermissionDenied,
            ProbeError::Timeout => ProbeFailureKind::Timeout,
            // A kind of its own would not decode in an older app.
            ProbeError::Io(_) | ProbeError::Proxy(_) | ProbeError::HopLimit(_) => {
                ProbeFailureKind::Io
            }
        };
        ProbeFailure {
            kind,
            message: self.to_string(),
        }
    }
}

/// Ping + trace backend. Privileged implementations wrap trippy-core;
/// degraded implementations are ICMP-only and must return
/// [`ProbeError::Unsupported`] for TCP/UDP.
#[async_trait]
pub trait Prober: Send + Sync {
    fn mode(&self) -> ProbeMode;

    fn probe_modes(&self) -> ProbeModes;

    /// Reason this prober runs degraded, if it does.
    fn degraded_reason(&self) -> Option<String> {
        None
    }

    fn capabilities(&self) -> ReachabilityCapabilities {
        ReachabilityCapabilities {
            mode: self.mode(),
            probe_modes_available: self.probe_modes(),
            degraded_reason: self.degraded_reason(),
        }
    }

    async fn ping(
        &self,
        target: &ResolvedTarget,
        options: &PingOptions,
    ) -> Result<PingSeries, ProbeError>;

    async fn trace(
        &self,
        target: &ResolvedTarget,
        options: &TraceOptions,
    ) -> Result<Vec<HopSeries>, ProbeError>;
}

/// Resolves `target.host` (IP literal or hostname) honouring
/// [`AddressFamily`]. OS-agnostic; shared by every prober.
pub async fn resolve_target(target: &Target) -> Result<ResolvedTarget, ProbeError> {
    let host = target.host.trim();
    let candidates: Vec<IpAddr> = match host.parse::<IpAddr>() {
        Ok(ip) => vec![ip],
        Err(_) => tokio::net::lookup_host((host, 0))
            .await
            .map_err(|err| ProbeError::Resolve(format!("{host}: {err}")))?
            .map(|addr| addr.ip())
            .collect(),
    };
    pick_address(&candidates, target.family)
        .map(|address| ResolvedTarget {
            target: target.clone(),
            address,
        })
        .ok_or_else(|| {
            ProbeError::Resolve(format!(
                "{host}: no address for {:?} ({} candidates)",
                target.family,
                candidates.len()
            ))
        })
}

fn pick_address(candidates: &[IpAddr], family: AddressFamily) -> Option<IpAddr> {
    let v4 = candidates.iter().copied().find(IpAddr::is_ipv4);
    let v6 = candidates.iter().copied().find(IpAddr::is_ipv6);
    match family {
        AddressFamily::Any => candidates.first().copied(),
        AddressFamily::PreferV4 => v4.or(v6),
        AddressFamily::PreferV6 => v6.or(v4),
        AddressFamily::V4Only => v4,
        AddressFamily::V6Only => v6,
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use super::*;

    #[test]
    fn address_family_preference() {
        let v4 = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let v6 = IpAddr::V6(Ipv6Addr::LOCALHOST);
        let both = [v6, v4];
        assert_eq!(pick_address(&both, AddressFamily::Any), Some(v6));
        assert_eq!(pick_address(&both, AddressFamily::PreferV4), Some(v4));
        assert_eq!(pick_address(&[v6], AddressFamily::PreferV4), Some(v6));
        assert_eq!(pick_address(&[v6], AddressFamily::V4Only), None);
        assert_eq!(pick_address(&both, AddressFamily::V6Only), Some(v6));
    }

    #[tokio::test]
    async fn resolves_ip_literals_without_dns() {
        let mut target = Target::new("t", "192.0.2.7");
        assert_eq!(
            resolve_target(&target).await.unwrap().address,
            IpAddr::V4(Ipv4Addr::new(192, 0, 2, 7))
        );
        target.family = AddressFamily::V6Only;
        assert!(matches!(
            resolve_target(&target).await,
            Err(ProbeError::Resolve(_))
        ));
    }

    /// The probe path is the last gate before packets leave: it refuses,
    /// rather than clamping, and it never sends the caller's chosen volume
    /// silently reduced.
    #[test]
    fn probe_options_refuse_out_of_range_targets() {
        let limits = ProbeLimits::DEFAULT;
        let target = Target::new("t", "192.0.2.7");
        assert_eq!(
            PingOptions::for_target(&target, limits).expect("defaults are in range"),
            PingOptions {
                count: target.ping_count,
                interval: PROBE_SPACING,
                timeout: Duration::from_millis(u64::from(target.timeout_ms)),
            }
        );

        let mut flood = target.clone();
        flood.ping_count = limits.max_ping_count + 1;
        assert!(PingOptions::for_target(&flood, limits).is_err());
        let mut none = target.clone();
        none.ping_count = 0;
        assert!(PingOptions::for_target(&none, limits).is_err());

        let mut deep = target.clone();
        deep.max_hops = u8::MAX;
        assert!(TraceOptions::for_target(&deep, limits).is_err());
        assert_eq!(
            TraceOptions::for_target(&target, limits)
                .expect("defaults are in range")
                .max_hops,
            target.max_hops
        );
    }

    #[test]
    fn errors_map_to_wire_failures() {
        let failure = ProbeError::Unsupported(ProbeProtocol::Tcp { port: 443 }).to_failure();
        assert_eq!(failure.kind, ProbeFailureKind::UnsupportedProtocol);
        assert_eq!(
            ProbeError::Timeout.to_failure().kind,
            ProbeFailureKind::Timeout
        );
    }
}
