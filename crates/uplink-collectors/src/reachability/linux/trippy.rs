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
//!
//! Windows: trippy receives on a raw ICMP socket, and Windows Defender
//! Firewall drops inbound ICMP to a raw socket unless an inbound ICMP allow
//! rule exists (trippy's own Windows firewall guide). `ping.exe`/`tracert`
//! and `IcmpSendEcho2` are unaffected - the stack matches those replies
//! itself - so on Windows this prober only carries TCP/UDP and ICMP goes
//! through `IcmpSendEcho2` (`windows/privileged.rs`).

use std::net::IpAddr;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use trippy_core::{
    Builder, Hop, IcmpPacketType, MultipathStrategy, Port, PortDirection, PrivilegeMode, Protocol,
    State,
};
use uplink_proto::reachability::{ProbeMode, ProbeModes, ProbeProtocol, TraceStrategy};

use crate::reachability::common::scheduler::TtlSweep;
use crate::reachability::common::{
    HopSeries, PingOptions, PingSeries, ProbeError, Prober, ResolvedTarget, TraceOptions,
};

/// Shortest round trippy may run: the floor for the ping spacing, the trace
/// round length and the per-round timeout.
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
    HopSeries {
        ttl: hop.ttl(),
        address,
        rtts_ms: send_order_rtts(hop.samples(), hop.total_sent(), hop.total_recv()),
        is_destination: hop.addrs().any(|address| *address == destination),
    }
}

/// Per-probe RTTs in send order from trippy's sample history.
///
/// trippy inserts one sample per sent probe at the *front* of the history and
/// records a lost (awaited) or failed probe as a zero duration, so the
/// history is newest first with placeholders interleaved. The previous
/// reading - the first `total_recv` samples - counted a zero placeholder as a
/// 0 ms reply and dropped real replies behind it.
fn send_order_rtts(samples: &[Duration], sent: usize, received: usize) -> Vec<Option<f64>> {
    let sent = sent.max(received);
    let mut rtts_ms: Vec<Option<f64>> = Vec::with_capacity(sent);
    // The history is capped (trippy's `max_samples`); probes older than it
    // are unknown to us, so they count as lost rather than being invented.
    rtts_ms.extend(std::iter::repeat_n(
        None,
        sent.saturating_sub(samples.len()),
    ));
    rtts_ms.extend(
        samples
            .iter()
            .take(sent)
            .rev()
            .map(|rtt| (!rtt.is_zero()).then_some(rtt.as_secs_f64() * 1_000.0)),
    );
    rtts_ms
}

/// One hop of a ping, which is a trace whose destination hop is of interest.
struct PingHop {
    series: HopSeries,
    /// The last answer said that the probe ran out of hops here.
    expired: bool,
}

/// The destination's round trips. Without an answer from it, a router that
/// still reports expired probes at `max_hops` means the limit is too low;
/// anything else is loss.
fn ping_series(hops: Vec<PingHop>, count: u32, max_hops: u8) -> Result<PingSeries, ProbeError> {
    let limit_hit = hops
        .iter()
        .any(|hop| hop.series.ttl == max_hops && hop.expired);
    match hops.into_iter().find(|hop| hop.series.is_destination) {
        Some(hop) => Ok(PingSeries {
            rtts_ms: hop.series.rtts_ms,
        }),
        None if limit_hit => Err(ProbeError::HopLimit(max_hops)),
        None => Ok(PingSeries {
            rtts_ms: vec![None; count as usize],
        }),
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
        let max_hops = target.target.max_hops.max(1);
        let timeout = options.timeout.max(MIN_ROUND);
        let builder = Self::builder(target, TraceStrategy::Classic)
            .first_ttl(1)
            .max_ttl(max_hops)
            .max_rounds(Some(count as usize))
            .min_round_duration(options.interval.clamp(MIN_ROUND, timeout))
            .max_round_duration(timeout)
            .grace_duration(Duration::from_millis(50));
        let state = run_tracer(builder).await?;
        let hops = state
            .hops()
            .iter()
            .map(|hop| PingHop {
                series: hop_series(hop, target.address),
                expired: matches!(
                    hop.last_icmp_packet_type(),
                    Some(IcmpPacketType::TimeExceeded(_))
                ),
            })
            .collect();
        ping_series(hops, count, max_hops)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    fn hop(ttl: u8, rtt: Option<f64>, expired: bool) -> PingHop {
        PingHop {
            series: HopSeries {
                ttl,
                address: rtt.map(|_| IpAddr::from([192, 0, 2, ttl])),
                rtts_ms: vec![rtt; 2],
                is_destination: false,
            },
            expired,
        }
    }

    #[test]
    fn a_target_beyond_the_hop_limit_is_not_packet_loss() {
        let hops = vec![hop(1, Some(1.0), true), hop(2, Some(2.0), true)];
        assert_eq!(ping_series(hops, 2, 2), Err(ProbeError::HopLimit(2)));
    }

    #[test]
    fn silence_or_a_refusal_at_the_last_hop_is_still_loss() {
        let lost = Ok(PingSeries {
            rtts_ms: vec![None; 2],
        });
        // The route ends before the limit, at a silent hop.
        let silent = vec![hop(1, Some(1.0), true), hop(2, None, false)];
        assert_eq!(ping_series(silent, 2, 30), lost);
        // Silent at the limit itself: the target may well be there.
        let silent = vec![hop(1, Some(1.0), true), hop(2, None, false)];
        assert_eq!(ping_series(silent, 2, 2), lost);
        // A firewall answered "unreachable".
        let refused = vec![hop(1, Some(1.0), true), hop(2, Some(2.0), false)];
        assert_eq!(ping_series(refused, 2, 2), lost);
        assert_eq!(ping_series(Vec::new(), 2, 2), lost);
    }

    #[test]
    fn a_destination_at_the_hop_limit_is_reached() {
        let mut last = hop(2, Some(2.0), false);
        last.series.is_destination = true;
        let hops = vec![hop(1, Some(1.0), true), last];
        assert_eq!(
            ping_series(hops, 2, 2).map(|series| series.rtts_ms),
            Ok(vec![Some(2.0); 2])
        );
    }

    #[test]
    fn samples_become_send_order_with_losses_as_none() {
        // trippy history, newest first: 10 ms, lost, 30 ms (oldest).
        let samples = [ms(10), Duration::ZERO, ms(30)];
        assert_eq!(
            send_order_rtts(&samples, 3, 2),
            vec![Some(30.0), None, Some(10.0)]
        );
    }

    #[test]
    fn a_newest_loss_is_not_read_as_a_zero_ms_reply() {
        // The previous `take(received)` reading returned [0 ms, 12 ms, lost].
        let samples = [Duration::ZERO, ms(12), ms(11)];
        let rtts = send_order_rtts(&samples, 3, 2);
        assert_eq!(rtts, vec![Some(11.0), Some(12.0), None]);
        assert!(rtts.iter().flatten().all(|rtt| *rtt > 0.0));
    }

    #[test]
    fn all_lost_and_a_history_shorter_than_sent() {
        assert_eq!(send_order_rtts(&[Duration::ZERO; 3], 3, 0), vec![None; 3]);
        assert_eq!(send_order_rtts(&[ms(5)], 3, 1), vec![None, None, Some(5.0)]);
        assert!(send_order_rtts(&[], 0, 0).is_empty());
    }
}
