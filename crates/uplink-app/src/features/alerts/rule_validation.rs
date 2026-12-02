//! Inline validation for the rule editor.

use uplink_proto::alerts::{Rule, RuleKind, SeriesName};

pub const NAME_REQUIRED: &str = "Name is required.";
pub const SERIES_INVALID: &str = "Reading name is not valid. Pick one from the list.";
pub const CHANNELS_REQUIRED: &str = "Select at least one notification channel.";
pub const COOLDOWN_INVALID: &str = "Cooldown must be zero or greater.";
pub const SERIES_REQUIRED: &str = "Metric series is required.";
pub const THRESHOLD_INVALID: &str = "Threshold must be a number.";
pub const HYSTERESIS_INVALID: &str = "Hysteresis must be zero or greater.";
pub const DURATION_INVALID: &str = "Duration must be zero or greater.";
pub const REACHABILITY_KINDS_REQUIRED: &str = "Select at least one reachability event.";
pub const NETWORK_KINDS_REQUIRED: &str = "Select at least one network activity event.";
pub const INSTALL_KINDS_REQUIRED: &str = "Select at least one install event.";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuleValidationErrors {
    pub name: Option<&'static str>,
    pub channels: Option<&'static str>,
    pub cooldown_secs: Option<&'static str>,
    pub series: Option<&'static str>,
    pub threshold: Option<&'static str>,
    pub hysteresis: Option<&'static str>,
    pub for_ms: Option<&'static str>,
    pub kinds: Option<&'static str>,
}

impl RuleValidationErrors {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Required fields, numeric bounds, at least one notification channel and, for the three
/// event-driven kinds, at least one event kind. The cooldown and duration are unsigned, so
/// their errors come from the editor when the typed text is not a whole number.
pub fn validate_rule(rule: &Rule) -> RuleValidationErrors {
    let mut errors = RuleValidationErrors::default();
    if rule.name.trim().is_empty() {
        errors.name = Some(NAME_REQUIRED);
    }
    if rule.channels.is_empty() {
        errors.channels = Some(CHANNELS_REQUIRED);
    }
    match &rule.kind {
        RuleKind::MetricThreshold {
            series,
            threshold,
            hysteresis,
            ..
        } => {
            if series.trim().is_empty() {
                errors.series = Some(SERIES_REQUIRED);
            } else if SeriesName::parse(series).is_err() {
                errors.series = Some(SERIES_INVALID);
            }
            if !threshold.is_finite() {
                errors.threshold = Some(THRESHOLD_INVALID);
            }
            if !hysteresis.is_finite() || *hysteresis < 0.0 {
                errors.hysteresis = Some(HYSTERESIS_INVALID);
            }
        }
        RuleKind::Reachability { kinds, .. } if kinds.is_empty() => {
            errors.kinds = Some(REACHABILITY_KINDS_REQUIRED);
        }
        RuleKind::NetworkActivity { kinds, .. } if kinds.is_empty() => {
            errors.kinds = Some(NETWORK_KINDS_REQUIRED);
        }
        RuleKind::InstallChange { kinds, .. } if kinds.is_empty() => {
            errors.kinds = Some(INSTALL_KINDS_REQUIRED);
        }
        _ => {}
    }
    errors
}

pub fn is_rule_valid(rule: &Rule) -> bool {
    validate_rule(rule).is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::alerts::rule_kinds::{default_rule_kind, RuleKindTag};
    use uplink_proto::alerts::{Comparison, ExclusionField, ExclusionPattern, Severity};
    use uplink_proto::installs::InstallChangeKind;
    use uplink_proto::network::ActivityKind;
    use uplink_proto::reachability::ReachabilityEventKind;

    fn base_rule() -> Rule {
        Rule {
            id: "rule-1".into(),
            name: "Test rule".into(),
            enabled: true,
            severity: Severity::Warning,
            kind: default_rule_kind(RuleKindTag::MetricThreshold),
            channels: vec!["channel-1".into()],
            cooldown_secs: 60,
        }
    }

    fn metric(series: &str, threshold: f64, hysteresis: f64) -> RuleKind {
        RuleKind::MetricThreshold {
            series: series.into(),
            comparison: Comparison::Above,
            threshold,
            hysteresis,
            for_ms: 0,
        }
    }

    #[test]
    fn requires_a_name() {
        let rule = Rule {
            name: "  ".into(),
            ..base_rule()
        };
        assert!(validate_rule(&rule).name.is_some());
    }

    #[test]
    fn requires_at_least_one_notification_channel() {
        let rule = Rule {
            channels: Vec::new(),
            ..base_rule()
        };
        assert!(validate_rule(&rule).channels.is_some());
    }

    #[test]
    fn is_valid_when_every_required_field_is_present() {
        let rule = Rule {
            kind: metric("cpu.percent", 90.0, 5.0),
            ..base_rule()
        };
        assert!(is_rule_valid(&rule));
    }

    #[test]
    fn metric_threshold_requires_a_non_empty_series() {
        let rule = Rule {
            kind: metric("", 1.0, 0.0),
            ..base_rule()
        };
        assert!(validate_rule(&rule).series.is_some());
    }

    #[test]
    fn metric_threshold_refuses_malformed_names_but_not_unknown_valid_ones() {
        for bad in ["CPU total", "cpu", "resources.disk.read_bps[sda"] {
            let rule = Rule {
                kind: metric(bad, 1.0, 0.0),
                ..base_rule()
            };
            assert_eq!(validate_rule(&rule).series, Some(SERIES_INVALID), "{bad}");
        }
        let rule = Rule {
            kind: metric("resources.gpu.util_pct[9]", 1.0, 0.0),
            ..base_rule()
        };
        assert!(is_rule_valid(&rule));
    }

    #[test]
    fn metric_threshold_requires_a_finite_threshold() {
        let rule = Rule {
            kind: metric("x", f64::NAN, 0.0),
            ..base_rule()
        };
        assert!(validate_rule(&rule).threshold.is_some());
    }

    #[test]
    fn metric_threshold_rejects_negative_or_non_finite_hysteresis() {
        for hysteresis in [-1.0, f64::NAN, f64::INFINITY] {
            let rule = Rule {
                kind: metric("x", 1.0, hysteresis),
                ..base_rule()
            };
            assert!(validate_rule(&rule).hysteresis.is_some());
        }
    }

    #[test]
    fn reachability_requires_an_event_kind() {
        let mut rule = base_rule();
        rule.kind = RuleKind::Reachability {
            target_id: None,
            kinds: Vec::new(),
        };
        assert!(validate_rule(&rule).kinds.is_some());
        rule.kind = RuleKind::Reachability {
            target_id: None,
            kinds: vec![ReachabilityEventKind::EndpointDown],
        };
        assert!(is_rule_valid(&rule));
    }

    #[test]
    fn network_activity_requires_an_activity_kind() {
        let mut rule = base_rule();
        rule.kind = RuleKind::NetworkActivity {
            app_identity_id: None,
            kinds: Vec::new(),
            exclude: Vec::new(),
        };
        assert!(validate_rule(&rule).kinds.is_some());
        rule.kind = RuleKind::NetworkActivity {
            app_identity_id: None,
            kinds: vec![ActivityKind::NewAppConnection],
            exclude: vec![ExclusionPattern {
                field: ExclusionField::Name,
                pattern: "x".into(),
            }],
        };
        assert!(is_rule_valid(&rule));
    }

    #[test]
    fn install_change_requires_an_install_kind() {
        let mut rule = base_rule();
        rule.kind = RuleKind::InstallChange {
            kinds: Vec::new(),
            source: None,
            exclude: Vec::new(),
        };
        assert!(validate_rule(&rule).kinds.is_some());
        rule.kind = RuleKind::InstallChange {
            kinds: vec![InstallChangeKind::Installed],
            source: None,
            exclude: Vec::new(),
        };
        assert!(is_rule_valid(&rule));
    }
}
