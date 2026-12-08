//! Display text for hops, shared by the hop table and the path graph. Unknown values (no reply
//! at this ttl, a stat not computed yet, or a hop read back from the store, which keeps no last
//! RTT) read "unknown", never 0.

use uplink_proto::reachability::{HopEnrichment, HopLabel, HopStat, ProbeProtocol};

use super::model::path_layout::HopSeverity;
use crate::format::UNKNOWN;
use crate::kit::badge;
use crate::kit::chart::Tone;

pub fn format_ms(value: Option<f64>) -> String {
    value.map_or_else(|| UNKNOWN.to_owned(), |v| format!("{v:.1} ms"))
}

pub fn format_loss(loss_pct: f64) -> String {
    format!("{loss_pct:.0}%")
}

/// Reverse DNS when known, else the address.
pub fn host_label(hop: &HopStat) -> String {
    match hop.address {
        None => UNKNOWN.to_owned(),
        Some(address) => hop
            .enrichment
            .as_ref()
            .and_then(|e| e.rdns.clone())
            .unwrap_or_else(|| address.to_string()),
    }
}

pub fn asn_label(enrichment: Option<&HopEnrichment>) -> String {
    match enrichment.and_then(|e| e.asn.map(|asn| (asn, e.as_name.as_deref()))) {
        None => UNKNOWN.to_owned(),
        Some((asn, Some(name))) => format!("AS{asn} ({name})"),
        Some((asn, None)) => format!("AS{asn}"),
    }
}

/// ASN with organisation and country code of a stored label, joined with `-`. `None` when the
/// label records neither, so a hop without them shows no placeholder.
pub fn label_detail(label: &HopLabel) -> Option<String> {
    let asn = label.asn.map(|asn| {
        asn_label(Some(&HopEnrichment {
            asn: Some(asn),
            as_name: label.as_name.clone(),
            ..HopEnrichment::default()
        }))
    });
    let parts: Vec<String> = asn.into_iter().chain(label.country.clone()).collect();
    (!parts.is_empty()).then(|| parts.join(" - "))
}

/// City and country, when either is known.
pub fn location_label(enrichment: Option<&HopEnrichment>) -> Option<String> {
    let e = enrichment?;
    match (e.city.as_deref(), e.country.as_deref()) {
        (Some(city), Some(country)) => Some(format!("{city}, {country}")),
        (Some(one), None) | (None, Some(one)) => Some(one.to_owned()),
        (None, None) => None,
    }
}

pub fn protocol_label(protocol: ProbeProtocol) -> String {
    match protocol {
        ProbeProtocol::Icmp => "ICMP".into(),
        ProbeProtocol::Tcp { port } => format!("TCP:{port}"),
        ProbeProtocol::Udp { port } => format!("UDP:{port}"),
    }
}

/// Colour role of a hop severity on canvases.
pub fn severity_tone(severity: HopSeverity) -> Tone {
    match severity {
        HopSeverity::Ok => Tone::Success,
        HopSeverity::Warning => Tone::Warning,
        HopSeverity::Danger => Tone::Danger,
        HopSeverity::Unknown => Tone::Muted,
    }
}

/// Colour role of a hop severity on widgets.
pub fn severity_badge_tone(severity: HopSeverity) -> badge::Tone {
    match severity {
        HopSeverity::Ok => badge::Tone::Success,
        HopSeverity::Warning => badge::Tone::Warning,
        HopSeverity::Danger => badge::Tone::Danger,
        HopSeverity::Unknown => badge::Tone::Neutral,
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};

    use super::*;

    #[test]
    fn unknown_values_never_read_as_zero() {
        assert_eq!(format_ms(None), "unknown");
        assert_eq!(format_ms(Some(1.25)), "1.2 ms");
        assert_eq!(asn_label(None), "unknown");
    }

    #[test]
    fn label_detail_joins_what_is_recorded_without_stray_separators() {
        let full = HopLabel {
            rdns: Some("edge.example.net".into()),
            asn: Some(64500),
            as_name: Some("Example".into()),
            country: Some("NL".into()),
        };
        assert_eq!(
            label_detail(&full).as_deref(),
            Some("AS64500 (Example) - NL")
        );
        let asn_only = HopLabel {
            asn: Some(64500),
            ..HopLabel::default()
        };
        assert_eq!(label_detail(&asn_only).as_deref(), Some("AS64500"));
        let country_only = HopLabel {
            country: Some("NL".into()),
            ..HopLabel::default()
        };
        assert_eq!(label_detail(&country_only).as_deref(), Some("NL"));
        let host_only = HopLabel {
            rdns: Some("edge.example.net".into()),
            ..HopLabel::default()
        };
        assert_eq!(label_detail(&host_only), None);
    }

    #[test]
    fn host_prefers_reverse_dns_and_asn_carries_its_name() {
        let enrichment = HopEnrichment {
            rdns: Some("edge.example.net".into()),
            asn: Some(64500),
            as_name: Some("Example".into()),
            ..HopEnrichment::default()
        };
        let hop = HopStat {
            ttl: 1,
            address: Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))),
            sent: 1,
            received: 1,
            loss_pct: 0.0,
            rtt_min_ms: None,
            rtt_avg_ms: None,
            rtt_max_ms: None,
            jitter_ms: None,
            last_rtt_ms: None,
            enrichment: Some(enrichment.clone()),
        };
        assert_eq!(host_label(&hop), "edge.example.net");
        assert_eq!(asn_label(Some(&enrichment)), "AS64500 (Example)");
        let silent = HopStat {
            address: None,
            ..hop
        };
        assert_eq!(host_label(&silent), "unknown");
    }
}
