//! Recent-activity lists shown beneath the tiles.

use uplink_proto::alerts::AlertRecord;
use uplink_proto::events::{self, Criticality};
use uplink_proto::installs::InstallEventKind;

pub const RECENT_ALERTS_LIMIT: usize = 5;
pub const RECENT_INSTALLS_LIMIT: u32 = 5;
pub const RECENT_EVENTS_LIMIT: u32 = 5;
/// How far back the recent events list looks.
pub const RECENT_EVENTS_LOOKBACK_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// The lowest criticality the recent events list shows.
pub const RECENT_EVENTS_MIN_CRITICALITY: Criticality = Criticality::Event;
/// Items each recent-activity list shows in the compact layout.
pub const ZEN_RECENT_LIMIT: usize = 1;
/// How far back the recent installs list looks.
pub const RECENT_INSTALLS_LOOKBACK_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// The newest `limit` alerts; the store already returns them newest first.
pub fn take_recent_alerts(alerts: &[AlertRecord], limit: usize) -> &[AlertRecord] {
    &alerts[..alerts.len().min(limit)]
}

/// Whether an appended event belongs in the recent events list, using the list query's own
/// criticality floor and lookback.
pub fn appended_event_qualifies(criticality: Criticality, ts_unix_ms: i64, now_ms: i64) -> bool {
    criticality >= RECENT_EVENTS_MIN_CRITICALITY && ts_unix_ms >= now_ms - RECENT_EVENTS_LOOKBACK_MS
}

/// Whether a streamed event means the recent events list should be read again: an appended
/// row that qualifies, or a read-state change that can alter which rows are stored.
pub fn event_reloads_recent(event: &events::Event, now_ms: i64) -> bool {
    match event {
        events::Event::Appended(record) => {
            appended_event_qualifies(record.criticality, record.ts_unix_ms, now_ms)
        }
        events::Event::ReadStateChanged => true,
        _ => false,
    }
}

/// Short label for an install event kind, independent of its payload.
pub fn install_kind_label(kind: &InstallEventKind) -> &'static str {
    match kind {
        InstallEventKind::Installed => "Installed",
        InstallEventKind::Uninstalled => "Removed",
        InstallEventKind::Updated { .. } => "Updated",
        InstallEventKind::Failed { .. } => "Install failed",
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use uplink_proto::alerts::{AlertContext, AlertState, Severity};

    use super::*;

    fn alert(id: i64, fired_unix_ms: i64) -> AlertRecord {
        AlertRecord {
            id,
            rule_id: "rule-1".into(),
            severity: Severity::Warning,
            state: AlertState::Firing,
            fired_unix_ms,
            resolved_unix_ms: None,
            context: AlertContext {
                summary: format!("alert {id}"),
                dedup_key: "dedup".into(),
                details: BTreeMap::new(),
            },
            notifications_suppressed: false,
            acknowledged_at_unix_ms: None,
            acknowledged_by: None,
            snoozed_until_unix_ms: None,
            acknowledged_by_name: None,
        }
    }

    fn ids(alerts: &[AlertRecord]) -> Vec<i64> {
        alerts.iter().map(|a| a.id).collect()
    }

    #[test]
    fn keeps_only_the_limit_in_the_given_order() {
        let alerts = [
            alert(1, 300),
            alert(2, 200),
            alert(3, 100),
            alert(4, 50),
            alert(5, 10),
            alert(6, 1),
        ];
        assert_eq!(ids(take_recent_alerts(&alerts, 5)), [1, 2, 3, 4, 5]);
    }

    #[test]
    fn returns_everything_below_the_limit() {
        let alerts = [alert(1, 300), alert(2, 200)];
        assert_eq!(take_recent_alerts(&alerts, 5), alerts.as_slice());
    }

    #[test]
    fn the_standard_limit_is_five() {
        let alerts: Vec<AlertRecord> = (0..10).map(|i| alert(i, 1000 - i)).collect();
        assert_eq!(take_recent_alerts(&alerts, RECENT_ALERTS_LIMIT).len(), 5);
    }

    #[test]
    fn the_events_list_shows_five_from_the_last_week() {
        assert_eq!(RECENT_EVENTS_LIMIT, 5);
        assert_eq!(RECENT_EVENTS_LOOKBACK_MS, 7 * 24 * 60 * 60 * 1000);
    }

    #[test]
    fn only_recent_events_above_the_log_level_qualify() {
        let now = 10 * RECENT_EVENTS_LOOKBACK_MS;
        assert!(!appended_event_qualifies(Criticality::Log, now, now));
        assert!(appended_event_qualifies(Criticality::Event, now, now));
        assert!(appended_event_qualifies(Criticality::Notify, now, now));
        let stale = now - RECENT_EVENTS_LOOKBACK_MS - 1;
        assert!(!appended_event_qualifies(Criticality::Notify, stale, now));
    }

    #[test]
    fn a_read_state_change_reloads_the_recent_events() {
        assert!(event_reloads_recent(&events::Event::ReadStateChanged, 0));
        assert!(!event_reloads_recent(&events::Event::UnreadCount(3), 0));
    }

    #[test]
    fn labels_install_kinds() {
        assert_eq!(
            install_kind_label(&InstallEventKind::Installed),
            "Installed"
        );
        assert_eq!(
            install_kind_label(&InstallEventKind::Updated { from_version: None }),
            "Updated"
        );
        assert_eq!(
            install_kind_label(&InstallEventKind::Failed { reason: "x".into() }),
            "Install failed"
        );
    }
}
