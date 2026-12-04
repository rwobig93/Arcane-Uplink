//! Idle, rate and row-identity rules for the live tables.

use uplink_proto::network::{FlowStat, MAX_LIVE_IDLE_PRUNE_SECS, MIN_LIVE_IDLE_PRUNE_SECS};

use super::degraded_labels::NetworkDataAvailability;
use crate::config::NetworkRateUnit;
use crate::format::rate::format_network_rate;

/// `Err` carries the message to show next to the field.
pub fn validate_idle_prune_secs(value: f64) -> Result<(), String> {
    if !value.is_finite() || value.fract() != 0.0 {
        return Err("Enter a whole number of seconds".into());
    }
    if value < f64::from(MIN_LIVE_IDLE_PRUNE_SECS) || value > f64::from(MAX_LIVE_IDLE_PRUNE_SECS) {
        return Err(format!(
            "Must be between {MIN_LIVE_IDLE_PRUNE_SECS} and {MAX_LIVE_IDLE_PRUNE_SECS} seconds"
        ));
    }
    Ok(())
}

pub fn format_idle(secs: u32) -> String {
    format!("Idle for {secs} s")
}

/// Seconds a listed flow has been idle, or `None` when it moved bytes this window or the idle
/// time is unknown (no byte counts, or an agent that predates the field).
pub fn flow_idle_secs(flow: &FlowStat) -> Option<u32> {
    flow.idle_secs
}

/// An app is idle only when every one of its listed flows is; it has then been idle for as long
/// as its most recently active flow. Any active or unknown flow makes the idle time `None`.
pub fn app_idle_secs<'a>(flows: impl IntoIterator<Item = &'a FlowStat>) -> Option<u32> {
    let mut idle: Option<u32> = None;
    for flow in flows {
        let secs = flow_idle_secs(flow)?;
        idle = Some(idle.map_or(secs, |current| current.min(secs)));
    }
    idle
}

/// A rate cell: "Idle for N s" in place of a zero rate for an idle flow or app, otherwise the rate,
/// or "unknown" when bytes are not counted.
pub fn format_rate_or_idle(
    value: Option<f64>,
    idle_secs: Option<u32>,
    availability: &NetworkDataAvailability,
    unit: NetworkRateUnit,
) -> String {
    if let Some(secs) = idle_secs {
        if availability.byte_counts_available {
            return format_idle(secs);
        }
    }
    availability.format_value(value, |v| format_network_rate(Some(v), unit))
}

/// Stable row id for a live flow, built from every part of the agent's flow key that reaches the
/// UI so a row keeps its identity across the periodic pushes.
pub fn flow_row_id(flow: &FlowStat) -> String {
    let pid = flow
        .app
        .pid
        .map_or_else(|| "-".to_owned(), |pid| pid.to_string());
    format!(
        "{}|{}|{:?}|{:?}|{}|{}",
        flow.app.app_identity_id,
        pid,
        flow.transport,
        flow.direction,
        flow.remote.ip,
        flow.remote.port
    )
}

/// Shown while the live view is the last good one kept through a hiccup.
pub fn stale_label(reason: Option<&str>) -> String {
    match reason {
        Some(reason) if !reason.is_empty() => {
            format!("Not updating - live data paused ({reason})")
        }
        _ => "Not updating - live data paused".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::network::{CollectionMode, Direction, NetworkCapabilities, Transport};

    use super::super::aggregate_by_host::tests::flow;
    use super::*;

    fn caps(byte_counts: bool) -> NetworkDataAvailability {
        NetworkDataAvailability::derive(Some(&NetworkCapabilities {
            mode: if byte_counts {
                CollectionMode::Full
            } else {
                CollectionMode::ConnectionsOnly
            },
            byte_counts_available: byte_counts,
            all_processes_visible: true,
            dns_names_available: byte_counts,
            service_attribution_available: true,
            events_lost: 0,
            degraded_reason: None,
            geoip: Default::default(),
        }))
    }

    fn idle(secs: Option<u32>) -> FlowStat {
        let mut f = flow();
        f.idle_secs = secs;
        f
    }

    #[test]
    fn shows_idle_instead_of_a_zero_rate_for_an_idle_flow() {
        let with_bytes = caps(true);
        let unit = NetworkRateUnit::Bits;
        assert_eq!(
            format_rate_or_idle(Some(0.0), Some(7), &with_bytes, unit),
            "Idle for 7 s"
        );
        // 2048 bytes/s is 16,384 bits/s.
        assert_eq!(
            format_rate_or_idle(Some(2048.0), None, &with_bytes, unit),
            "16.4 Kbps"
        );
        assert_eq!(
            format_rate_or_idle(Some(2048.0), None, &with_bytes, NetworkRateUnit::Bytes),
            "2.0 KiB/s"
        );
    }

    #[test]
    fn never_turns_unknown_into_idle_or_zero_without_byte_counts() {
        let connections_only = caps(false);
        let unit = NetworkRateUnit::Bits;
        assert_eq!(
            format_rate_or_idle(None, Some(7), &connections_only, unit),
            "unknown"
        );
        assert_eq!(
            format_rate_or_idle(None, None, &connections_only, unit),
            "unknown"
        );
    }

    #[test]
    fn a_missing_idle_secs_is_unknown() {
        assert_eq!(flow_idle_secs(&idle(None)), None);
    }

    #[test]
    fn an_app_is_idle_only_when_all_its_flows_are_for_the_shortest_time() {
        let both = [idle(Some(9)), idle(Some(4))];
        assert_eq!(app_idle_secs(&both), Some(4));
        let mixed = [idle(Some(9)), idle(None)];
        assert_eq!(app_idle_secs(&mixed), None);
        assert_eq!(app_idle_secs(&[]), None);
    }

    #[test]
    fn flow_row_id_is_stable_and_distinct_per_app_process_and_direction() {
        let base = flow();
        assert_eq!(flow_row_id(&flow()), flow_row_id(&base));

        let mut other_app = flow();
        other_app.app.app_identity_id = "app-2".into();
        let mut other_pid = flow();
        other_pid.app.pid = Some(11);
        let mut inbound = flow();
        inbound.direction = Direction::Inbound;
        let mut udp = flow();
        udp.transport = Transport::Udp;

        let ids: std::collections::HashSet<String> = [base, other_app, other_pid, inbound, udp]
            .iter()
            .map(flow_row_id)
            .collect();
        assert_eq!(ids.len(), 5);
    }

    #[test]
    fn idle_prune_accepts_five_to_three_hundred_whole_seconds() {
        for ok in [15.0, 5.0, 300.0] {
            assert!(validate_idle_prune_secs(ok).is_ok());
        }
        for bad in [4.0, 301.0, 7.5, f64::NAN] {
            assert!(validate_idle_prune_secs(bad).is_err());
        }
    }

    #[test]
    fn stale_label_names_the_reason_when_there_is_one() {
        assert_eq!(
            stale_label(Some("agent gone")),
            "Not updating - live data paused (agent gone)"
        );
        assert_eq!(stale_label(None), "Not updating - live data paused");
    }
}
