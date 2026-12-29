//! Display helpers for alert rows.

use std::borrow::Cow;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

use uplink_proto::alerts::{AlertRecord, AlertState, Rule, Severity};
use uplink_proto::events::EventKind;

use super::client::BulkOp;
use super::options::Lookups;
use super::rule_preview::spoken_duration;
use crate::kit::badge::Tone;
use crate::kit::last_updated::{format_absolute, now_ms};
use crate::kit::snooze_dialog::SnoozeOption;

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// A fresh identifier for a rule or channel created in this app.
pub fn new_id(prefix: &str) -> String {
    let sequence = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    format!(
        "{prefix}-{:x}-{:x}-{sequence:x}",
        now_ms(),
        std::process::id()
    )
}

/// Shown for any absent value, never a blank cell or a fabricated zero.
pub const UNKNOWN_VALUE: &str = "-";

pub fn format_date_time(unix_ms: Option<i64>) -> String {
    match unix_ms {
        Some(ms) => format_absolute(u64::try_from(ms).unwrap_or(0)),
        None => UNKNOWN_VALUE.to_owned(),
    }
}

/// Whether a snooze is still in effect at `now_ms`.
pub fn is_alert_snoozed(record: &AlertRecord, now_ms: i64) -> bool {
    record
        .snoozed_until_unix_ms
        .is_some_and(|until| until > now_ms)
}

pub fn severity_tone(severity: Severity) -> Tone {
    match severity {
        Severity::Info => Tone::Info,
        Severity::Warning => Tone::Warning,
        Severity::Critical => Tone::Danger,
    }
}

pub fn severity_label(severity: Severity) -> &'static str {
    match severity {
        Severity::Info => "Info",
        Severity::Warning => "Warning",
        Severity::Critical => "Critical",
    }
}

pub fn state_label(state: AlertState) -> &'static str {
    match state {
        AlertState::Firing => "Active",
        AlertState::Resolved => "Cleared",
    }
}

/// The status shown for an alert; acknowledgement and snooze refine a firing alert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertStatus {
    Active,
    Acknowledged,
    Snoozed,
    Cleared,
}

impl AlertStatus {
    /// A cleared alert is `Cleared` whatever else applies; an acknowledged one is
    /// `Acknowledged` even while snoozed.
    pub fn of(record: &AlertRecord, now_ms: i64) -> Self {
        if record.state == AlertState::Resolved {
            Self::Cleared
        } else if record.acknowledged_at_unix_ms.is_some() {
            Self::Acknowledged
        } else if is_alert_snoozed(record, now_ms) {
            Self::Snoozed
        } else {
            Self::Active
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Active => "Active",
            Self::Acknowledged => "Acknowledged",
            Self::Snoozed => "Snoozed",
            Self::Cleared => "Cleared",
        }
    }

    pub fn tone(self) -> Tone {
        match self {
            Self::Active => Tone::Danger,
            Self::Acknowledged => Tone::Warning,
            Self::Snoozed => Tone::Info,
            Self::Cleared => Tone::Success,
        }
    }
}

/// Rule id prefix of alerts the agent raises itself; no user rule exists for them.
const BUILTIN_RULE_PREFIX: &str = "builtin:";
const BUILTIN_EVENT_PREFIX: &str = "builtin:events:";

/// How an alert's rule is named: a user rule, an agent-defined built-in, or one since deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleLabel<'a> {
    Named(&'a str),
    Builtin(String),
    Deleted,
}

impl<'a> RuleLabel<'a> {
    pub fn of(record: &AlertRecord, rules: &'a [Rule]) -> Self {
        if let Some(rule) = rules.iter().find(|rule| rule.id == record.rule_id) {
            Self::Named(rule.name.as_str())
        } else if record.rule_id.starts_with(BUILTIN_RULE_PREFIX) {
            Self::Builtin(builtin_title(&record.rule_id))
        } else {
            Self::Deleted
        }
    }

    pub fn text(&self) -> &str {
        match self {
            Self::Named(name) => name,
            Self::Builtin(title) => title,
            Self::Deleted => "Deleted rule",
        }
    }
}

/// A readable title for a built-in rule id; unknown kinds are humanised from the id.
fn builtin_title(rule_id: &str) -> String {
    let kind = rule_id
        .strip_prefix(BUILTIN_EVENT_PREFIX)
        .unwrap_or_else(|| rule_id.trim_start_matches(BUILTIN_RULE_PREFIX));
    match EventKind::from_id(kind) {
        EventKind::Other(id) => humanise(&id).unwrap_or_else(|| "Built-in alert".to_owned()),
        known => crate::copy::event_kind_label(&known),
    }
}

/// `some_new_key` as "Some new key".
fn humanise(id: &str) -> Option<String> {
    let spaced = id.replace(['_', '.', ':'], " ");
    let mut chars = spaced.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
}

/// Stands in for a target whose name is not known; the service words its summaries the same way.
pub const UNKNOWN_TARGET: &str = "A monitored target";

/// The name of the target an alert concerns, when the loaded targets know it.
pub fn target_name<'a>(record: &AlertRecord, lookups: &'a Lookups) -> Option<&'a str> {
    lookups.target_name(record.context.details.get("target")?)
}

/// The stored summary. One the service wrote without knowing the target's name starts with the
/// target's id, which is replaced here.
pub fn alert_summary<'a>(record: &'a AlertRecord, target_name: Option<&str>) -> Cow<'a, str> {
    let summary = record.context.summary.as_str();
    let after_id = record
        .context
        .details
        .get("target")
        .and_then(|id| summary.strip_prefix(id.as_str()))
        .filter(|rest| rest.starts_with(' '));
    match after_id {
        Some(rest) => Cow::Owned(format!("{}{rest}", target_name.unwrap_or(UNKNOWN_TARGET))),
        None => Cow::Borrowed(summary),
    }
}

/// Who acknowledged a record: the account name, else the raw peer id, else a placeholder.
pub fn acknowledger(record: &AlertRecord) -> &str {
    record
        .acknowledged_by_name
        .as_deref()
        .or(record.acknowledged_by.as_deref())
        .unwrap_or("Unknown user")
}

/// The label for a context detail key; unknown keys are humanised.
pub fn detail_label(key: &str) -> String {
    let label = match key {
        "value" => "Value",
        "threshold" => "Threshold",
        "target" => "Target",
        "down_for_ms" => "Down for",
        "rtt_ms" => "Round trip (ms)",
        "threshold_ms" => "Threshold (ms)",
        "loss_pct" => "Packet loss (%)",
        "threshold_pct" => "Threshold (%)",
        "hop_ttl" => "Hop",
        "app" => "App",
        "consecutive_failures" => "Failed checks in a row",
        "details" => "Details",
        "observed_bps" => "Observed rate (bytes/s)",
        "package" => "Package",
        "version" => "Version",
        "source" => "Source",
        _ => return humanise(key).unwrap_or_default(),
    };
    label.to_owned()
}

/// The value of a context detail; durations are spoken, everything else is shown as recorded.
pub fn detail_value(key: &str, value: &str) -> String {
    match (key, value.trim().parse::<u64>()) {
        ("down_for_ms", Ok(ms)) => spoken_duration(ms),
        _ => value.to_owned(),
    }
}

/// A snooze duration offered on an alert row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnoozePreset {
    pub label: &'static str,
    pub minutes: i64,
}

impl SnoozePreset {
    /// Absolute end of the snooze when started at `now_ms`.
    pub fn until_unix_ms(self, now_ms: i64) -> i64 {
        now_ms.saturating_add(self.minutes * 60 * 1000)
    }
}

impl fmt::Display for SnoozePreset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label)
    }
}

pub const SNOOZE_PRESETS: &[SnoozePreset] = &[
    SnoozePreset {
        label: "15 minutes",
        minutes: 15,
    },
    SnoozePreset {
        label: "1 hour",
        minutes: 60,
    },
    SnoozePreset {
        label: "4 hours",
        minutes: 4 * 60,
    },
    SnoozePreset {
        label: "24 hours",
        minutes: 24 * 60,
    },
];

/// The presets as the snooze dialog's options.
pub fn snooze_options() -> Vec<SnoozeOption> {
    SNOOZE_PRESETS
        .iter()
        .map(|preset| SnoozeOption::new(preset.label, preset.minutes.unsigned_abs() * 60_000))
        .collect()
}

fn alert_count(n: usize) -> String {
    if n == 1 {
        "1 alert".to_owned()
    } else {
        format!("{n} alerts")
    }
}

/// A bulk run in flight: what it does and to how many alerts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BulkProgress {
    pub op: BulkOp,
    pub total: usize,
    /// The run covers everything a filter matches; `total` is the count when it started.
    pub matching: bool,
}

impl BulkProgress {
    /// The present-tense line shown while the run is in flight.
    pub fn label(&self) -> String {
        let verb = match self.op {
            BulkOp::Acknowledge => "Acknowledging",
            BulkOp::Snooze { .. } => "Snoozing",
            BulkOp::Unsnooze => "Cancelling snooze on",
        };
        if self.matching {
            return format!("{verb} all {} matching alerts...", self.total);
        }
        format!("{verb} {}...", alert_count(self.total))
    }
}

/// One line for the toast after a bulk run of `total` alerts of which `done` succeeded.
pub fn bulk_summary(op: BulkOp, done: usize, total: usize) -> String {
    let verb = match op {
        BulkOp::Acknowledge => "Acknowledged",
        BulkOp::Snooze { .. } => "Snoozed",
        BulkOp::Unsnooze => "Cancelled snooze on",
    };
    if done == total {
        format!("{verb} {}", alert_count(total))
    } else {
        let plural = if total == 1 { "alert" } else { "alerts" };
        format!("{verb} {done} of {total} {plural}, {} failed", total - done)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_proto::alerts::{AlertContext, RuleKind};

    #[test]
    fn rule_labels_cover_user_builtin_and_deleted_rules() {
        let rules = [rule("r1", "Gateway down")];
        let label = |id: &str| RuleLabel::of(&detailed(1, id, "s"), &rules);
        assert_eq!(label("r1"), RuleLabel::Named("Gateway down"));
        assert_eq!(
            label("builtin:events:install_failed").text(),
            "Install failed"
        );
        assert_eq!(
            label("builtin:events:hardware_changed.gpu").text(),
            "Hardware changed: GPU"
        );
        assert_eq!(
            label("builtin:events:agent_version_changed").text(),
            "Arcane Uplink updated"
        );
        assert_eq!(
            label("builtin:events:some_new_kind").text(),
            "Some new kind"
        );
        assert_eq!(label("rule-1a-2-3"), RuleLabel::Deleted);
        assert_eq!(label("rule-1a-2-3").text(), "Deleted rule");
    }

    #[test]
    fn the_acknowledger_prefers_the_name_then_the_raw_id_then_a_placeholder() {
        let mut r = detailed(1, "r1", "s");
        r.acknowledged_by = Some("S-1-5-21-9".into());
        r.acknowledged_by_name = Some("HOST\\alice".into());
        assert_eq!(acknowledger(&r), "HOST\\alice");
        r.acknowledged_by_name = None;
        assert_eq!(acknowledger(&r), "S-1-5-21-9");
        r.acknowledged_by = None;
        assert_eq!(acknowledger(&r), "Unknown user");
    }

    #[test]
    fn bulk_summaries_name_the_action_and_count() {
        let snooze = BulkOp::Snooze { until_unix_ms: 1 };
        assert_eq!(
            bulk_summary(BulkOp::Acknowledge, 5, 5),
            "Acknowledged 5 alerts"
        );
        assert_eq!(
            bulk_summary(BulkOp::Acknowledge, 1, 1),
            "Acknowledged 1 alert"
        );
        assert_eq!(bulk_summary(snooze, 3, 3), "Snoozed 3 alerts");
        assert_eq!(
            bulk_summary(BulkOp::Unsnooze, 2, 2),
            "Cancelled snooze on 2 alerts"
        );
        assert_eq!(
            bulk_summary(BulkOp::Acknowledge, 3, 5),
            "Acknowledged 3 of 5 alerts, 2 failed"
        );
        assert_eq!(
            bulk_summary(BulkOp::Acknowledge, 0, 1),
            "Acknowledged 0 of 1 alert, 1 failed"
        );
    }

    #[test]
    fn progress_labels_use_the_present_tense_and_count() {
        let label = |op, total| {
            BulkProgress {
                op,
                total,
                matching: false,
            }
            .label()
        };
        assert_eq!(
            label(BulkOp::Acknowledge, 200),
            "Acknowledging 200 alerts..."
        );
        assert_eq!(label(BulkOp::Acknowledge, 1), "Acknowledging 1 alert...");
        assert_eq!(
            label(BulkOp::Snooze { until_unix_ms: 1 }, 2),
            "Snoozing 2 alerts..."
        );
        assert_eq!(
            label(BulkOp::Snooze { until_unix_ms: 1 }, 1),
            "Snoozing 1 alert..."
        );
        assert_eq!(
            label(BulkOp::Unsnooze, 3),
            "Cancelling snooze on 3 alerts..."
        );
        assert_eq!(
            label(BulkOp::Unsnooze, 1),
            "Cancelling snooze on 1 alert..."
        );
    }

    #[test]
    fn a_matching_run_names_the_count_it_started_with() {
        let progress = BulkProgress {
            op: BulkOp::Acknowledge,
            total: 2000,
            matching: true,
        };
        assert_eq!(
            progress.label(),
            "Acknowledging all 2000 matching alerts..."
        );
    }

    fn rule(id: &str, name: &str) -> Rule {
        Rule {
            id: id.into(),
            name: name.into(),
            enabled: true,
            severity: Severity::Warning,
            kind: RuleKind::Reachability {
                target_id: None,
                kinds: vec![],
            },
            channels: vec![],
            cooldown_secs: 0,
        }
    }

    fn detailed(id: i64, rule_id: &str, summary: &str) -> AlertRecord {
        let mut r = record(None);
        r.id = id;
        r.rule_id = rule_id.into();
        r.severity = Severity::Critical;
        r.state = AlertState::Resolved;
        r.acknowledged_by = Some("Alice".into());
        r.context.summary = summary.into();
        r.context.dedup_key = "dedup-77".into();
        r.context
            .details
            .insert("target".into(), "router-lan".into());
        r
    }

    fn record(snoozed_until: Option<i64>) -> AlertRecord {
        AlertRecord {
            id: 1,
            rule_id: "r".into(),
            severity: Severity::Warning,
            state: AlertState::Firing,
            fired_unix_ms: 0,
            resolved_unix_ms: None,
            context: AlertContext::default(),
            notifications_suppressed: false,
            acknowledged_at_unix_ms: None,
            acknowledged_by: None,
            snoozed_until_unix_ms: snoozed_until,
            acknowledged_by_name: None,
        }
    }

    #[test]
    fn a_snooze_counts_only_while_it_is_in_the_future() {
        assert!(is_alert_snoozed(&record(Some(101)), 100));
        assert!(!is_alert_snoozed(&record(Some(100)), 100));
        assert!(!is_alert_snoozed(&record(None), 100));
    }

    #[test]
    fn the_status_precedence_is_cleared_then_acknowledged_then_snoozed() {
        let cases = [
            (AlertState::Firing, None, None, AlertStatus::Active),
            (AlertState::Firing, None, Some(200), AlertStatus::Snoozed),
            (AlertState::Firing, None, Some(100), AlertStatus::Active),
            (
                AlertState::Firing,
                Some(50),
                None,
                AlertStatus::Acknowledged,
            ),
            (
                AlertState::Firing,
                Some(50),
                Some(200),
                AlertStatus::Acknowledged,
            ),
            (AlertState::Resolved, None, None, AlertStatus::Cleared),
            (
                AlertState::Resolved,
                Some(50),
                Some(200),
                AlertStatus::Cleared,
            ),
        ];
        for (state, acknowledged_at, snoozed_until, expected) in cases {
            let mut alert = record(snoozed_until);
            alert.state = state;
            alert.acknowledged_at_unix_ms = acknowledged_at;
            assert_eq!(
                AlertStatus::of(&alert, 100),
                expected,
                "{state:?} acknowledged {acknowledged_at:?} snoozed {snoozed_until:?}"
            );
        }
    }

    #[test]
    fn generated_ids_are_unique() {
        assert_ne!(new_id("rule"), new_id("rule"));
        assert!(new_id("rule").starts_with("rule-"));
    }

    #[test]
    fn absent_values_render_as_a_dash() {
        assert_eq!(format_date_time(None), "-");
    }

    #[test]
    fn presets_end_in_the_future_by_their_length() {
        assert_eq!(SNOOZE_PRESETS[1].until_unix_ms(1_000), 1_000 + 3_600_000);
    }
}
