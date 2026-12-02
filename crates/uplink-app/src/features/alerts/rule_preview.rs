//! Plain-language description of when a rule alerts, computed from the editor's current state.

use uplink_proto::alerts::{Comparison, Rule, RuleKind};

use super::options::{metric_unit, parse_series, series_label, Lookups};
use super::rule_kinds::{
    activity_kind_label, install_kind_label, package_source_name, ACTIVITY_KINDS,
};
use crate::copy;

fn plural(count: u64, unit: &str) -> String {
    if count == 1 {
        format!("{count} {unit}")
    } else {
        format!("{count} {unit}s")
    }
}

/// A duration in words, rounded to whole seconds: "1 hour 2 minutes 5 seconds".
pub fn spoken_duration(ms: u64) -> String {
    let total_seconds = ms.saturating_add(500) / 1000;
    let hours = total_seconds / 3600;
    let minutes = (total_seconds % 3600) / 60;
    let seconds = total_seconds % 60;
    let mut parts = Vec::new();
    if hours > 0 {
        parts.push(plural(hours, "hour"));
    }
    if minutes > 0 {
        parts.push(plural(minutes, "minute"));
    }
    if seconds > 0 || parts.is_empty() {
        parts.push(plural(seconds, "second"));
    }
    parts.join(" ")
}

fn with_unit(value: f64, unit: &str) -> String {
    match unit {
        "" => value.to_string(),
        "%" | "\u{b0}C" => format!("{value}{unit}"),
        _ => format!("{value} {unit}"),
    }
}

fn join_labels(labels: impl Iterator<Item = String>, fallback: &str) -> String {
    let labels: Vec<String> = labels.collect();
    if labels.is_empty() {
        fallback.to_owned()
    } else {
        labels.join(", ")
    }
}

/// Describes the rule without needing it saved. Names come from the loaded lookups and fall back
/// to a generic phrase, so no id is ever shown.
pub fn describe_rule(rule: &Rule, lookups: &Lookups) -> String {
    match &rule.kind {
        RuleKind::MetricThreshold {
            series,
            comparison,
            threshold,
            for_ms,
            ..
        } => {
            let (metric, unit) = match series.trim() {
                "" => ("the reading".to_owned(), ""),
                trimmed => match (series_label(trimmed), parse_series(trimmed)) {
                    (Some(label), Some(key)) => (label, metric_unit(key.metric)),
                    _ => ("the selected reading".to_owned(), ""),
                },
            };
            let word = match comparison {
                Comparison::Above => "above",
                Comparison::Below => "below",
            };
            let limit = with_unit(*threshold, unit);
            if *for_ms == 0 {
                format!("Alert when {metric} is {word} {limit}.")
            } else {
                format!(
                    "Alert when {metric} is {word} {limit} for {}.",
                    spoken_duration(*for_ms)
                )
            }
        }
        RuleKind::Reachability { target_id, kinds } => {
            let target = match target_id.as_deref().filter(|id| !id.is_empty()) {
                Some(id) => format!(
                    "'{}'",
                    lookups.target_name(id).unwrap_or("the selected target")
                ),
                None => "any monitored target".to_owned(),
            };
            let events = join_labels(
                kinds
                    .iter()
                    .map(|kind| copy::reachability_event_label(*kind).to_owned()),
                "any target problem",
            );
            format!("Alert for {target} on: {events}.")
        }
        RuleKind::NetworkActivity {
            app_identity_id,
            kinds,
            ..
        } => {
            let app = match app_identity_id.as_deref().filter(|id| !id.is_empty()) {
                Some(id) => lookups
                    .app_name(id)
                    .unwrap_or("the selected app")
                    .to_owned(),
                None => "any app".to_owned(),
            };
            let events = join_labels(
                ACTIVITY_KINDS
                    .iter()
                    .filter(|kind| kinds.contains(kind))
                    .map(|kind| activity_kind_label(*kind).to_owned()),
                "any network activity",
            );
            format!("Alert for {app} on: {events}.")
        }
        RuleKind::InstallChange { kinds, source, .. } => {
            let source = match source {
                Some(source) => format!("from {}", package_source_name(source)),
                None => "from any source".to_owned(),
            };
            let changes = join_labels(
                kinds
                    .iter()
                    .map(|kind| install_kind_label(*kind).to_owned()),
                "any install change",
            );
            format!("Alert on: {changes} {source}.")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::options::PickOption;
    use super::*;
    use uplink_proto::alerts::Severity;
    use uplink_proto::installs::{InstallChangeKind, PackageSourceKind};
    use uplink_proto::network::ActivityKind;
    use uplink_proto::reachability::ReachabilityEventKind;

    fn rule(kind: RuleKind) -> Rule {
        Rule {
            id: "r".into(),
            name: "n".into(),
            enabled: true,
            severity: Severity::Info,
            kind,
            channels: Vec::new(),
            cooldown_secs: 0,
        }
    }

    fn lookups() -> Lookups {
        Lookups {
            series: None,
            apps: Some(vec![PickOption::new("app-1", "Chrome")]),
            targets: Some(vec![PickOption::new("t1", "Router")]),
        }
    }

    #[test]
    fn describes_a_metric_limit_with_its_unit_and_spoken_duration() {
        let text = describe_rule(
            &rule(RuleKind::MetricThreshold {
                series: " resources.cpu.total_pct ".into(),
                comparison: Comparison::Above,
                threshold: 90.0,
                hysteresis: 5.0,
                for_ms: 3_725_000,
            }),
            &lookups(),
        );
        assert_eq!(
            text,
            "Alert when CPU total is above 90% for 1 hour 2 minutes 5 seconds."
        );
    }

    #[test]
    fn rates_carry_their_unit_and_an_instant_rule_has_no_duration() {
        let text = describe_rule(
            &rule(RuleKind::MetricThreshold {
                series: "resources.disk.read_bps[sda]".into(),
                comparison: Comparison::Below,
                threshold: 0.5,
                hysteresis: 0.0,
                for_ms: 0,
            }),
            &lookups(),
        );
        assert_eq!(
            text,
            "Alert when Disk read (sda) is below 0.5 bytes per second."
        );
    }

    #[test]
    fn an_unnamed_or_unknown_reading_never_shows_a_raw_name() {
        let metric = |series: &str| {
            describe_rule(
                &rule(RuleKind::MetricThreshold {
                    series: series.into(),
                    comparison: Comparison::Below,
                    threshold: 1.0,
                    hysteresis: 0.0,
                    for_ms: 60_000,
                }),
                &lookups(),
            )
        };
        assert_eq!(
            metric(""),
            "Alert when the reading is below 1 for 1 minute."
        );
        assert_eq!(
            metric("resources.gpu.fan_rpm"),
            "Alert when the selected reading is below 1 for 1 minute."
        );
    }

    #[test]
    fn reachability_rules_name_the_target_and_events() {
        let reachability = describe_rule(
            &rule(RuleKind::Reachability {
                target_id: Some("t1".into()),
                kinds: vec![
                    ReachabilityEventKind::EndpointDown,
                    ReachabilityEventKind::PacketLoss,
                ],
            }),
            &lookups(),
        );
        assert_eq!(
            reachability,
            "Alert for 'Router' on: Target went down, Packet loss."
        );
        assert!(!reachability.contains("t1"));
        let unknown = describe_rule(
            &rule(RuleKind::Reachability {
                target_id: Some("t9".into()),
                kinds: Vec::new(),
            }),
            &lookups(),
        );
        assert_eq!(
            unknown,
            "Alert for 'the selected target' on: any target problem."
        );
    }

    #[test]
    fn network_and_install_rules_use_readable_names() {
        let network = describe_rule(
            &rule(RuleKind::NetworkActivity {
                app_identity_id: Some("app-1".into()),
                kinds: vec![ActivityKind::NewAppConnection],
                exclude: Vec::new(),
            }),
            &lookups(),
        );
        assert_eq!(
            network,
            "Alert for Chrome on: New app connected to the network."
        );
        let any = describe_rule(
            &rule(RuleKind::NetworkActivity {
                app_identity_id: None,
                kinds: Vec::new(),
                exclude: Vec::new(),
            }),
            &lookups(),
        );
        assert_eq!(any, "Alert for any app on: any network activity.");
        let install = describe_rule(
            &rule(RuleKind::InstallChange {
                kinds: vec![InstallChangeKind::Uninstalled],
                source: Some(PackageSourceKind::Winget),
                exclude: Vec::new(),
            }),
            &lookups(),
        );
        assert_eq!(install, "Alert on: Removed from Winget.");
    }

    #[test]
    fn durations_are_spoken_with_plurals() {
        assert_eq!(spoken_duration(0), "0 seconds");
        assert_eq!(spoken_duration(1_000), "1 second");
        assert_eq!(spoken_duration(120_000), "2 minutes");
    }
}
