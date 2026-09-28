//! Privileged Windows prober (item 20-9): ICMP through `IcmpSendEcho2`,
//! TCP/UDP through trippy.
//!
//! trippy receives replies on a raw ICMP socket, and Windows Defender
//! Firewall drops inbound ICMP to a raw socket unless an inbound ICMP allow
//! rule exists - so a default-configured machine saw 100% loss on every ICMP
//! target under the agent while `ping.exe` answered. `IcmpSendEcho2` is the
//! `ping.exe`/`tracert` mechanism: the stack matches the echo reply and the
//! time-exceeded replies itself, so it needs neither the rule nor elevation.
//! It is used for the ICMP ping series *and* the ICMP trace (per-TTL echoes,
//! the `tracert` technique); trippy never classified ICMP with Paris/Dublin
//! anyway, so no capability is lost.
//!
//! TCP/UDP have no helper-API equivalent and stay on trippy. Their transit
//! hops (ICMP time-exceeded) and UDP destination replies (ICMP port
//! unreachable) still depend on that firewall rule; a TCP destination's
//! handshake does not.

use std::sync::Arc;

use async_trait::async_trait;
use uplink_proto::reachability::{ProbeMode, ProbeModes, ProbeProtocol};

use super::{IcmpEchoProber, TrippyProber};
use crate::reachability::common::{
    HopSeries, PingOptions, PingSeries, ProbeError, Prober, ResolvedTarget, TraceOptions,
};

/// Routes each target to the backend that works for its protocol on Windows.
pub struct WindowsPrivilegedProber {
    icmp: Arc<dyn Prober>,
    other: Arc<dyn Prober>,
}

impl Default for WindowsPrivilegedProber {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsPrivilegedProber {
    /// `IcmpSendEcho2` for ICMP, trippy for TCP/UDP.
    pub fn new() -> Self {
        Self::with_probers(
            Arc::new(IcmpEchoProber::new()),
            Arc::new(TrippyProber::new()),
        )
    }

    /// The same routing over any two probers (tests substitute recorders).
    pub fn with_probers(icmp: Arc<dyn Prober>, other: Arc<dyn Prober>) -> Self {
        Self { icmp, other }
    }

    fn route(&self, target: &ResolvedTarget) -> &dyn Prober {
        match target.target.protocol {
            ProbeProtocol::Icmp => self.icmp.as_ref(),
            ProbeProtocol::Tcp { .. } | ProbeProtocol::Udp { .. } => self.other.as_ref(),
        }
    }
}

#[async_trait]
impl Prober for WindowsPrivilegedProber {
    fn mode(&self) -> ProbeMode {
        ProbeMode::Privileged
    }

    /// What the agent can do overall: trippy's protocols and strategies.
    fn probe_modes(&self) -> ProbeModes {
        self.other.probe_modes()
    }

    async fn ping(
        &self,
        target: &ResolvedTarget,
        options: &PingOptions,
    ) -> Result<PingSeries, ProbeError> {
        self.route(target).ping(target, options).await
    }

    async fn trace(
        &self,
        target: &ResolvedTarget,
        options: &TraceOptions,
    ) -> Result<Vec<HopSeries>, ProbeError> {
        self.route(target).trace(target, options).await
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};
    use std::sync::Mutex;
    use std::time::Duration;

    use uplink_proto::reachability::{Target, TraceStrategy};

    use super::*;

    /// Records which backend each call reached.
    struct Recorder {
        name: &'static str,
        modes: ProbeModes,
        calls: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl Prober for Recorder {
        fn mode(&self) -> ProbeMode {
            ProbeMode::Degraded
        }

        fn probe_modes(&self) -> ProbeModes {
            self.modes
        }

        fn degraded_reason(&self) -> Option<String> {
            Some(format!("{} is degraded", self.name))
        }

        async fn ping(
            &self,
            _target: &ResolvedTarget,
            _options: &PingOptions,
        ) -> Result<PingSeries, ProbeError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("{}:ping", self.name));
            Ok(PingSeries::default())
        }

        async fn trace(
            &self,
            _target: &ResolvedTarget,
            _options: &TraceOptions,
        ) -> Result<Vec<HopSeries>, ProbeError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("{}:trace", self.name));
            Ok(Vec::new())
        }
    }

    fn split() -> (WindowsPrivilegedProber, Arc<Mutex<Vec<String>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let prober = WindowsPrivilegedProber::with_probers(
            Arc::new(Recorder {
                name: "icmp",
                modes: ProbeModes::ICMP_ONLY,
                calls: Arc::clone(&calls),
            }),
            Arc::new(Recorder {
                name: "trippy",
                modes: ProbeModes::FULL,
                calls: Arc::clone(&calls),
            }),
        );
        (prober, calls)
    }

    fn resolved(protocol: ProbeProtocol) -> ResolvedTarget {
        let mut target = Target::new("t", "192.0.2.1");
        target.protocol = protocol;
        ResolvedTarget {
            target,
            address: IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)),
        }
    }

    const PING: PingOptions = PingOptions {
        count: 1,
        interval: Duration::from_millis(1),
        timeout: Duration::from_millis(1),
    };
    const TRACE: TraceOptions = TraceOptions {
        max_hops: 1,
        probes_per_hop: 1,
        timeout: Duration::from_millis(1),
        strategy: TraceStrategy::Paris,
    };

    #[tokio::test]
    async fn icmp_uses_the_helper_api_and_tcp_udp_use_trippy() {
        let (prober, calls) = split();
        for protocol in [
            ProbeProtocol::Icmp,
            ProbeProtocol::Tcp { port: 443 },
            ProbeProtocol::Udp { port: 33434 },
        ] {
            let target = resolved(protocol);
            prober.ping(&target, &PING).await.unwrap();
            prober.trace(&target, &TRACE).await.unwrap();
        }
        assert_eq!(
            *calls.lock().unwrap(),
            [
                "icmp:ping",
                "icmp:trace",
                "trippy:ping",
                "trippy:trace",
                "trippy:ping",
                "trippy:trace"
            ]
        );
    }

    #[test]
    fn reports_privileged_full_capabilities() {
        let (prober, _) = split();
        let capabilities = prober.capabilities();
        assert_eq!(capabilities.mode, ProbeMode::Privileged);
        assert_eq!(capabilities.probe_modes_available, ProbeModes::FULL);
        assert_eq!(capabilities.degraded_reason, None);

        let shipped = WindowsPrivilegedProber::new().capabilities();
        assert_eq!(shipped.mode, ProbeMode::Privileged);
        assert_eq!(shipped.probe_modes_available, ProbeModes::FULL);
        assert_eq!(shipped.degraded_reason, None);
    }
}
