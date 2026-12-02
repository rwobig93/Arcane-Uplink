//! Plain-language description of when a rule fires, computed from the editor's current state.

use uplink_proto::alerts::{Comparison, Rule, RuleKind};

use super::rule_kinds::{kind_name, package_source_name};

fn format_duration(ms: u64) -> String {
    if ms == 0 {
        return "0s".to_owned();
    }
    let total_seconds = (ms + 500) / 1000;
    let hours = total_seconds / 3600;
    let minutes = (total_seconds % 3600) / 60;
    let seconds = total_seconds % 60;
    let mut parts = Vec::new();
    if hours > 0 {
        parts.push(format!("{hours}h"));
    }
    if minutes > 0 {
        parts.push(format!("{minutes}m"));
    }
    if seconds > 0 || parts.is_empty() {
        parts.push(format!("{seconds}s"));
    }
    parts.join(" ")
}

fn join_kinds<T: std::fmt::Debug>(kinds: &[T], fallback: &str) -> String {
    if kinds.is_empty() {
        fallback.to_owned()
    } else {
        kinds.iter().map(kind_name).collect::<Vec<_>>().join(", ")
    }
}

/// Describes the rule without needing it saved. Reachability, network and install rules only
/// name the selected event kinds; incident wording belongs to a fired alert's own summary.
pub fn describe_rule(rule: &Rule) -> String {
    match &rule.kind {
        RuleKind::MetricThreshold {
            series,
            comparison,
            threshold,
            for_ms,
            ..
        } => {
            let series = match series.trim() {
                "" => "the metric",
                trimmed => trimmed,
            };
            let word = match comparison {
                Comparison::Above => "above",
                Comparison::Below => "below",
            };
            format!(
                "Alert when {series} is {word} {threshold} for {}.",
                format_duration(*for_ms)
            )
        }
        RuleKind::Reachability { target_id, kinds } => {
            let target = match target_id {
                Some(id) if !id.is_empty() => format!("target {id}"),
                _ => "any monitored target".to_owned(),
            };
            format!(
                "Alert on {} for {target}.",
                join_kinds(kinds, "any reachability event")
            )
        }
        RuleKind::NetworkActivity {
            app_identity_id,
            kinds,
            ..
        } => {
            let app = match app_identity_id {
                Some(id) if !id.is_empty() => format!("app {id}"),
                _ => "any app".to_owned(),
            };
            format!(
                "Alert on {} for {app}.",
                join_kinds(kinds, "any network activity event")
            )
        }
        RuleKind::InstallChange { kinds, source, .. } => {
            let source = match source {
                Some(source) => format!("from {}", package_source_name(source)),
                None => "from any source".to_owned(),
            };
            format!(
                "Alert on {} {source}.",
                join_kinds(kinds, "any install event")
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_proto::alerts::Severity;
    use uplink_proto::installs::{InstallChangeKind, PackageSourceKind};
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

    #[test]
    fn describes_a_metric_threshold_with_its_duration() {
        let text = describe_rule(&rule(RuleKind::MetricThreshold {
            series: " resources.cpu.total_pct ".into(),
            comparison: Comparison::Above,
            threshold: 90.0,
            hysteresis: 5.0,
            for_ms: 3_725_000,
        }));
        assert_eq!(
            text,
            "Alert when resources.cpu.total_pct is above 90 for 1h 2m 5s."
        );
    }

    #[test]
    fn an_unnamed_metric_and_zero_duration_read_naturally() {
        let text = describe_rule(&rule(RuleKind::MetricThreshold {
            series: String::new(),
            comparison: Comparison::Below,
            threshold: 0.5,
            hysteresis: 0.0,
            for_ms: 0,
        }));
        assert_eq!(text, "Alert when the metric is below 0.5 for 0s.");
    }

    #[test]
    fn event_rules_name_their_kinds_and_scope() {
        let reachability = describe_rule(&rule(RuleKind::Reachability {
            target_id: Some("t1".into()),
            kinds: vec![
                ReachabilityEventKind::EndpointDown,
                ReachabilityEventKind::PacketLoss,
            ],
        }));
        assert_eq!(
            reachability,
            "Alert on EndpointDown, PacketLoss for target t1."
        );
        let install = describe_rule(&rule(RuleKind::InstallChange {
            kinds: vec![InstallChangeKind::Installed],
            source: Some(PackageSourceKind::Winget),
            exclude: Vec::new(),
        }));
        assert_eq!(install, "Alert on Installed from Winget.");
        let any = describe_rule(&rule(RuleKind::NetworkActivity {
            app_identity_id: None,
            kinds: Vec::new(),
            exclude: Vec::new(),
        }));
        assert_eq!(any, "Alert on any network activity event for any app.");
    }
}
