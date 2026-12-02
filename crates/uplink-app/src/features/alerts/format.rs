//! Display helpers for alert rows.

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

use uplink_proto::alerts::{AlertRecord, Severity};

use crate::kit::badge::Tone;
use crate::kit::last_updated::{format_absolute, now_ms};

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

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_proto::alerts::{AlertContext, AlertState};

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
        }
    }

    #[test]
    fn a_snooze_counts_only_while_it_is_in_the_future() {
        assert!(is_alert_snoozed(&record(Some(101)), 100));
        assert!(!is_alert_snoozed(&record(Some(100)), 100));
        assert!(!is_alert_snoozed(&record(None), 100));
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
