//! Loss and per-hop history reshaped from stored runs.
//!
//! There is no loss or per-hop history read command (only `LatencyHistory`), so these reshape
//! the `Runs` history the engine already persists. Every point comes from a completed run that
//! observed the value; a hop that did not reply is skipped, never charted as 0.

use std::net::IpAddr;

use uplink_proto::query::SeriesPoint;
use uplink_proto::reachability::{HopStat, ProbeRun};

fn oldest_first(runs: &[ProbeRun]) -> Vec<&ProbeRun> {
    let mut sorted: Vec<&ProbeRun> = runs.iter().collect();
    sorted.sort_by_key(|run| run.started_unix_ms);
    sorted
}

fn hop_in(run: &ProbeRun, ttl: u8, address: Option<IpAddr>) -> Option<&HopStat> {
    run.hops
        .iter()
        .find(|h| h.ttl == ttl && h.address == address)
}

/// Per-target loss %, oldest first.
pub fn loss_history_from_runs(runs: &[ProbeRun]) -> Vec<SeriesPoint> {
    oldest_first(runs)
        .into_iter()
        .map(|run| SeriesPoint {
            ts_unix_ms: run.started_unix_ms,
            value: run.ping.loss_pct,
        })
        .collect()
}

/// Average RTT of one hop in each run that observed it with a reply.
pub fn hop_latency_history_from_runs(
    runs: &[ProbeRun],
    ttl: u8,
    address: Option<IpAddr>,
) -> Vec<SeriesPoint> {
    oldest_first(runs)
        .into_iter()
        .filter_map(|run| {
            let value = hop_in(run, ttl, address)?.rtt_avg_ms?;
            Some(SeriesPoint {
                ts_unix_ms: run.started_unix_ms,
                value,
            })
        })
        .collect()
}

/// Loss % of one hop in each run that observed it; full loss is a real measured value.
pub fn hop_loss_history_from_runs(
    runs: &[ProbeRun],
    ttl: u8,
    address: Option<IpAddr>,
) -> Vec<SeriesPoint> {
    oldest_first(runs)
        .into_iter()
        .filter_map(|run| {
            let hop = hop_in(run, ttl, address)?;
            Some(SeriesPoint {
                ts_unix_ms: run.started_unix_ms,
                value: hop.loss_pct,
            })
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::net::{IpAddr, Ipv4Addr};

    use uplink_proto::reachability::{HopStat, PingSummary, ProbeMode, ProbeProtocol, ProbeRun};

    pub fn run(started: i64, loss_pct: f64, hops: Vec<HopStat>) -> ProbeRun {
        ProbeRun {
            target_id: "t1".into(),
            started_unix_ms: started,
            finished_unix_ms: started + 1,
            resolved_address: Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))),
            protocol: ProbeProtocol::Icmp,
            mode: ProbeMode::Privileged,
            ping: PingSummary {
                sent: 10,
                received: 10,
                loss_pct,
                rtt_min_ms: Some(1.0),
                rtt_avg_ms: Some(2.0),
                rtt_max_ms: Some(3.0),
                jitter_ms: Some(0.1),
            },
            hops,
            destination_reached: true,
            failure: None,
        }
    }

    pub fn hop(ttl: u8, address: Option<IpAddr>, loss_pct: f64, avg: Option<f64>) -> HopStat {
        let replied = avg.is_some();
        HopStat {
            ttl,
            address,
            sent: 10,
            received: if replied { 10 } else { 0 },
            loss_pct,
            rtt_min_ms: avg.map(|a| a - 1.0),
            rtt_avg_ms: avg,
            rtt_max_ms: avg.map(|a| a + 1.0),
            jitter_ms: avg.map(|_| 0.2),
            last_rtt_ms: avg.map(|a| a + 1.0),
            enrichment: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::test_support::{hop, run};
    use super::*;

    fn addr() -> Option<IpAddr> {
        Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 3)))
    }

    fn point(ts: i64, value: f64) -> SeriesPoint {
        SeriesPoint {
            ts_unix_ms: ts,
            value,
        }
    }

    #[test]
    fn orders_loss_points_oldest_first_from_each_run() {
        let points = loss_history_from_runs(&[run(2000, 50.0, vec![]), run(1000, 10.0, vec![])]);
        assert_eq!(points, vec![point(1000, 10.0), point(2000, 50.0)]);
    }

    #[test]
    fn skips_runs_where_the_hop_did_not_reply_never_fabricating_a_zero() {
        let runs = [
            run(1000, 0.0, vec![hop(3, addr(), 100.0, None)]),
            run(2000, 0.0, vec![hop(3, addr(), 0.0, Some(5.0))]),
        ];
        assert_eq!(
            hop_latency_history_from_runs(&runs, 3, addr()),
            vec![point(2000, 5.0)]
        );
    }

    #[test]
    fn returns_no_points_when_the_hop_never_appears_in_range() {
        assert!(hop_latency_history_from_runs(&[run(0, 0.0, vec![])], 3, addr()).is_empty());
    }

    #[test]
    fn includes_full_hop_loss_as_a_real_measured_value() {
        let runs = [run(1000, 0.0, vec![hop(3, addr(), 100.0, None)])];
        assert_eq!(
            hop_loss_history_from_runs(&runs, 3, addr()),
            vec![point(1000, 100.0)]
        );
    }
}
