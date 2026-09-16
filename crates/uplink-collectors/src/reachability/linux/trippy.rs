//! Privileged prober over trippy-core 0.13, shared by Linux (agent with
//! `CAP_NET_RAW`) and Windows (agent as LocalSystem; `windows/mod.rs`
//! includes this file). OS-agnostic - a candidate for hoisting into
//! `reachability/common` once that directory is unfrozen.
//!
//! - ICMP, UDP and TCP probing; Paris and Dublin ECMP strategies apply to UDP
//!   (trippy fixes both ports and encodes the sequence in the UDP checksum or
//!   IP id). ICMP/TCP always trace with the classic strategy.
//! - The ping series is a trace with one round per probe whose RTTs are read
//!   from the destination hop, so TCP/UDP targets get handshake/port RTTs.
//!   (A single high-TTL round records no destination samples in trippy.)
//! - `Tracer::run` blocks, so both operations run on the blocking pool.

use std::net::IpAddr;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use trippy_core::{
    Builder, Hop, MultipathStrategy, Port, PortDirection, PrivilegeMode, Protocol, State,
};
use uplink_proto::reachability::{ProbeMode, ProbeModes, ProbeProtocol, TraceStrategy};

use crate::reachability::common::scheduler::TtlSweep;
use crate::reachability::common::{
    HopSeries, PingOptions, PingSeries, ProbeError, Prober, ResolvedTarget, TraceOptions,
};

/// TTL used for the ping series; far beyond any real path.
const MIN_ROUND: Duration = Duration::from_millis(100);

static NEXT_TRACE_ID: AtomicU16 = AtomicU16::new(1);

/// Unique ICMP identifier / port seed per tracer so concurrent traces never
/// claim each other's replies.
fn next_trace_id() -> u16 {
    loop {
        let id = NEXT_TRACE_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct TrippyProber;

impl TrippyProber {
    pub fn new() -> Self {
        Self
    }

    fn builder(target: &ResolvedTarget, strategy: TraceStrategy) -> Builder {
        let trace_id = next_trace_id();
        let (protocol, ports, multipath) = match (target.target.protocol, strategy) {
            (ProbeProtocol::Icmp, _) => (
                Protocol::Icmp,
                PortDirection::None,
                MultipathStrategy::Classic,
            ),
            (ProbeProtocol::Tcp { port }, _) => (
                Protocol::Tcp,
                PortDirection::FixedDest(Port(port)),
                MultipathStrategy::Classic,
            ),
            (ProbeProtocol::Udp { port }, TraceStrategy::Classic) => (
                Protocol::Udp,
                PortDirection::FixedDest(Port(port)),
                MultipathStrategy::Classic,
            ),
            (ProbeProtocol::Udp { port }, TraceStrategy::Paris) => (
                Protocol::Udp,
                PortDirection::FixedBoth(Port(source_port(trace_id)), Port(port)),
                MultipathStrategy::Paris,
            ),
            (ProbeProtocol::Udp { port }, TraceStrategy::Dublin) => (
                Protocol::Udp,
                PortDirection::FixedBoth(Port(source_port(trace_id)), Port(port)),
                MultipathStrategy::Dublin,
            ),
        };
        Builder::new(target.address)
            .privilege_mode(PrivilegeMode::Privileged)
            .protocol(protocol)
            .port_direction(ports)
            .multipath_strategy(multipath)
            .trace_identifier(trace_id)
    }
}

fn source_port(trace_id: u16) -> u16 {
    50_000 + trace_id % 10_000
}

fn map_error(message: String) -> ProbeError {
    let lower = message.to_ascii_lowercase();
    let denied = [
        "permission",
        "not permitted",
        "access is denied",
        "privilege",
        "10013",
    ];
    if denied.iter().any(|needle| lower.contains(needle)) {
        ProbeError::PermissionDenied(message)
    } else {
        ProbeError::Io(message)
    }
}

async fn run_tracer(builder: Builder) -> Result<State, ProbeError> {
    tokio::task::spawn_blocking(move || {
        let tracer = builder.build().map_err(|err| map_error(err.to_string()))?;
        tracer.run().map_err(|err| map_error(err.to_string()))?;
        let state = tracer.snapshot();
        match state.error() {
            Some(error) => Err(map_error(error.to_string())),
            None => Ok(state),
        }
    })
    .await
    .map_err(|err| ProbeError::Io(err.to_string()))?
}

fn hop_series(hop: &Hop, destination: IpAddr) -> HopSeries {
    let address = hop
        .addrs_with_counts()
        .max_by_key(|(_, count)| **count)
        .map(|(address, _)| *address);
    let received = hop.total_recv();
    let sent = hop.total_sent().max(received);
    let mut rtts_ms: Vec<Option<f64>> = hop
        .samples()
        .iter()
        .take(received)
        .map(|rtt| Some(rtt.as_secs_f64() * 1_000.0))
        .collect();
    rtts_ms.extend(std::iter::repeat_n(None, sent - received));
    HopSeries {
        ttl: hop.ttl(),
        address,
        rtts_ms,
        is_destination: hop.addrs().any(|address| *address == destination),
    }
}

#[async_trait]
impl Prober for TrippyProber {
    fn mode(&self) -> ProbeMode {
        ProbeMode::Privileged
    }

    fn probe_modes(&self) -> ProbeModes {
        ProbeModes::FULL
    }

    async fn ping(
        &self,
        target: &ResolvedTarget,
        options: &PingOptions,
    ) -> Result<PingSeries, ProbeError> {
        let count = options.count.max(1);
        let timeout = options.timeout.max(MIN_ROUND);
        let builder = Self::builder(target, TraceStrategy::Classic)
            .first_ttl(1)
            .max_ttl(target.target.max_hops.max(1))
            .max_rounds(Some(count as usize))
            .min_round_duration(options.interval.clamp(MIN_ROUND, timeout))
            .max_round_duration(timeout)
            .grace_duration(Duration::from_millis(50));
        let state = run_tracer(builder).await?;
        let reply = state
            .hops()
            .iter()
            .find(|hop| hop.addrs().any(|address| *address == target.address));
        Ok(PingSeries {
            rtts_ms: reply.map_or_else(
                || vec![None; count as usize],
                |hop| hop_series(hop, target.address).rtts_ms,
            ),
        })
    }

    async fn trace(
        &self,
        target: &ResolvedTarget,
        options: &TraceOptions,
    ) -> Result<Vec<HopSeries>, ProbeError> {
        let timeout = options.timeout.max(MIN_ROUND);
        let builder = Self::builder(target, options.strategy)
            .first_ttl(1)
            .max_ttl(options.max_hops.max(1))
            .max_rounds(Some(options.probes_per_hop.max(1) as usize))
            .min_round_duration(MIN_ROUND)
            .max_round_duration(timeout)
            .grace_duration(Duration::from_millis(100));
        let state = run_tracer(builder).await?;
        let hops = state
            .hops()
            .iter()
            .map(|hop| hop_series(hop, target.address))
            .collect();
        Ok(TtlSweep::finish(hops))
    }
}
