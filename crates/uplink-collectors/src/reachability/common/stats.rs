//! Raw RTT series -> wire statistics. Jitter is the mean absolute difference
//! between consecutive received RTTs (RFC 3550 style, unsmoothed).

use uplink_proto::reachability::{HopStat, PingSummary};

use super::prober::{HopSeries, PingSeries};

/// Summarises a ping series.
pub fn summarise(series: &PingSeries) -> PingSummary {
    summarise_rtts(&series.rtts_ms)
}

/// Per-hop statistics (enrichment is attached later by the service).
pub fn hop_stat(series: &HopSeries) -> HopStat {
    let summary = summarise_rtts(&series.rtts_ms);
    HopStat {
        ttl: series.ttl,
        address: series.address,
        sent: summary.sent,
        received: summary.received,
        loss_pct: summary.loss_pct,
        rtt_min_ms: summary.rtt_min_ms,
        rtt_avg_ms: summary.rtt_avg_ms,
        rtt_max_ms: summary.rtt_max_ms,
        jitter_ms: summary.jitter_ms,
        // mtr's "Last" column: the most recent probe that actually replied,
        // in send order. `None` when every probe at this ttl was lost.
        last_rtt_ms: series.rtts_ms.iter().rev().flatten().next().copied(),
        enrichment: None,
    }
}

fn summarise_rtts(rtts_ms: &[Option<f64>]) -> PingSummary {
    let received: Vec<f64> = rtts_ms.iter().flatten().copied().collect();
    let sent = u32::try_from(rtts_ms.len()).unwrap_or(u32::MAX);
    let received_count = u32::try_from(received.len()).unwrap_or(u32::MAX);
    let loss_pct = if sent == 0 {
        0.0
    } else {
        f64::from(sent - received_count) * 100.0 / f64::from(sent)
    };
    let (min, max, avg) = if received.is_empty() {
        (None, None, None)
    } else {
        let min = received.iter().copied().fold(f64::INFINITY, f64::min);
        let max = received.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let avg = received.iter().sum::<f64>() / received.len() as f64;
        (Some(min), Some(max), Some(avg))
    };
    let jitter = (received.len() >= 2).then(|| {
        received
            .windows(2)
            .map(|pair| (pair[1] - pair[0]).abs())
            .sum::<f64>()
            / (received.len() - 1) as f64
    });
    PingSummary {
        sent,
        received: received_count,
        loss_pct,
        rtt_min_ms: min,
        rtt_avg_ms: avg,
        rtt_max_ms: max,
        jitter_ms: jitter,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarises_loss_rtt_and_jitter() {
        let summary = summarise(&PingSeries {
            rtts_ms: vec![Some(10.0), None, Some(14.0), Some(12.0)],
        });
        assert_eq!((summary.sent, summary.received), (4, 3));
        assert_eq!(summary.loss_pct, 25.0);
        assert_eq!(summary.rtt_min_ms, Some(10.0));
        assert_eq!(summary.rtt_max_ms, Some(14.0));
        assert_eq!(summary.rtt_avg_ms, Some(12.0));
        assert_eq!(summary.jitter_ms, Some(3.0));
    }

    #[test]
    fn last_rtt_is_the_most_recent_answered_probe() {
        let hop = hop_stat(&HopSeries {
            ttl: 2,
            address: Some(std::net::IpAddr::from([10, 0, 0, 2])),
            // Newest probe was lost, so "last" is the one before it - not
            // the minimum, the average, or a fabricated 0.
            rtts_ms: vec![Some(10.0), Some(14.0), Some(12.0), None],
            is_destination: false,
        });
        assert_eq!(hop.last_rtt_ms, Some(12.0));
        assert_eq!(hop.rtt_min_ms, Some(10.0));
        assert_eq!(hop.rtt_avg_ms, Some(12.0));
    }

    #[test]
    fn empty_and_all_lost_series() {
        assert_eq!(summarise(&PingSeries::default()).loss_pct, 0.0);
        let hop = hop_stat(&HopSeries {
            ttl: 3,
            address: None,
            rtts_ms: vec![None, None],
            is_destination: false,
        });
        assert_eq!((hop.ttl, hop.sent, hop.received), (3, 2, 0));
        assert_eq!(hop.loss_pct, 100.0);
        assert_eq!((hop.rtt_avg_ms, hop.jitter_ms), (None, None));
        assert_eq!(hop.last_rtt_ms, None, "a fully lost hop has no last RTT");
    }
}
