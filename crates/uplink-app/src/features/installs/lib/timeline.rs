use std::collections::BTreeMap;

use time::UtcOffset;
use uplink_proto::installs::{InstallEvent, InstallEventKind, ReliabilityEvent};

use super::calendar::{date_key, day_label};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionDiff {
    pub from: String,
    pub to: String,
}

/// `old -> new` for an update event, `None` for every other kind.
pub fn version_diff_for(event: &InstallEvent) -> Option<VersionDiff> {
    let InstallEventKind::Updated { from_version } = &event.kind else {
        return None;
    };
    Some(VersionDiff {
        from: from_version.clone().unwrap_or_else(|| "unknown".into()),
        to: event
            .package
            .version
            .clone()
            .unwrap_or_else(|| "unknown".into()),
    })
}

/// Short label for an event kind, independent of its payload.
pub fn event_kind_label(kind: &InstallEventKind) -> &'static str {
    match kind {
        InstallEventKind::Installed => "Installed",
        InstallEventKind::Uninstalled => "Uninstalled",
        InstallEventKind::Updated { .. } => "Updated",
        InstallEventKind::Failed { .. } => "Failed",
    }
}

#[derive(Debug, Clone)]
pub struct TimelineDayGroup<'a> {
    /// `YYYY-MM-DD` in the display offset.
    pub date_key: String,
    pub label: String,
    pub events: Vec<&'a InstallEvent>,
    pub reliability_events: Vec<&'a ReliabilityEvent>,
}

/// Groups install and reliability events by calendar day: newest day first, newest event first
/// within a day. Reliability events are always merged in; the caller decides whether to show them.
pub fn group_timeline_by_day<'a>(
    events: impl IntoIterator<Item = &'a InstallEvent>,
    reliability_events: impl IntoIterator<Item = &'a ReliabilityEvent>,
    offset: UtcOffset,
) -> Vec<TimelineDayGroup<'a>> {
    let mut groups: BTreeMap<String, TimelineDayGroup<'a>> = BTreeMap::new();
    fn group_for<'g, 'a>(
        groups: &'g mut BTreeMap<String, TimelineDayGroup<'a>>,
        ts: i64,
        offset: UtcOffset,
    ) -> &'g mut TimelineDayGroup<'a> {
        let key = date_key(ts, offset);
        groups
            .entry(key.clone())
            .or_insert_with(|| TimelineDayGroup {
                date_key: key,
                label: day_label(ts, offset),
                events: Vec::new(),
                reliability_events: Vec::new(),
            })
    }
    for event in events {
        group_for(&mut groups, event.ts_unix_ms, offset)
            .events
            .push(event);
    }
    for event in reliability_events {
        group_for(&mut groups, event.ts_unix_ms, offset)
            .reliability_events
            .push(event);
    }
    let mut days: Vec<_> = groups.into_values().collect();
    days.reverse();
    for day in &mut days {
        day.events.sort_by_key(|e| std::cmp::Reverse(e.ts_unix_ms));
        day.reliability_events
            .sort_by_key(|e| std::cmp::Reverse(e.ts_unix_ms));
    }
    days
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::installs::lib::calendar::{DAY_MS, HOUR_MS};
    use crate::features::installs::lib::fixtures::{event, package, reliability};
    use uplink_proto::installs::PackageRecord;

    const UTC: UtcOffset = UtcOffset::UTC;
    /// 2026-09-15T00:00:00Z.
    const SEP_15: i64 = 1_789_430_400_000;

    fn updated(from: Option<&str>, to: &str) -> InstallEvent {
        InstallEvent {
            package: PackageRecord {
                version: Some(to.into()),
                ..package("Widget")
            },
            ..event(
                InstallEventKind::Updated {
                    from_version: from.map(Into::into),
                },
                SEP_15,
            )
        }
    }

    #[test]
    fn non_update_events_have_no_diff() {
        for kind in [
            InstallEventKind::Installed,
            InstallEventKind::Uninstalled,
            InstallEventKind::Failed {
                reason: "boom".into(),
            },
        ] {
            assert_eq!(version_diff_for(&event(kind, 0)), None);
        }
    }

    #[test]
    fn update_diff_uses_the_known_versions() {
        assert_eq!(
            version_diff_for(&updated(Some("1.0.0"), "2.0.0")),
            Some(VersionDiff {
                from: "1.0.0".into(),
                to: "2.0.0".into()
            })
        );
    }

    #[test]
    fn unknown_previous_version_reads_unknown() {
        assert_eq!(
            version_diff_for(&updated(None, "2.0.0")),
            Some(VersionDiff {
                from: "unknown".into(),
                to: "2.0.0".into()
            })
        );
    }

    #[test]
    fn labels_every_kind() {
        assert_eq!(event_kind_label(&InstallEventKind::Installed), "Installed");
        assert_eq!(
            event_kind_label(&InstallEventKind::Uninstalled),
            "Uninstalled"
        );
        assert_eq!(
            event_kind_label(&InstallEventKind::Updated { from_version: None }),
            "Updated"
        );
        assert_eq!(
            event_kind_label(&InstallEventKind::Failed { reason: "x".into() }),
            "Failed"
        );
    }

    #[test]
    fn groups_by_day_newest_first() {
        let day1 = event(InstallEventKind::Installed, SEP_15 - DAY_MS + 10 * HOUR_MS);
        let day2a = event(InstallEventKind::Installed, SEP_15 + 9 * HOUR_MS);
        let day2b = event(InstallEventKind::Installed, SEP_15 + 18 * HOUR_MS);
        let all = [day1, day2a, day2b];
        let days = group_timeline_by_day(&all, [], UTC);
        assert_eq!(days.len(), 2);
        assert_eq!(days[0].date_key, "2026-09-15");
        assert_eq!(days[0].label, "September 15, 2026");
        assert!(std::ptr::eq(days[0].events[0], &all[2]));
        assert!(std::ptr::eq(days[0].events[1], &all[1]));
        assert!(std::ptr::eq(days[1].events[0], &all[0]));
    }

    #[test]
    fn newer_days_sort_before_older_days() {
        let all = [
            event(InstallEventKind::Installed, SEP_15 - 14 * DAY_MS),
            event(InstallEventKind::Installed, SEP_15 + 5 * DAY_MS),
        ];
        let days = group_timeline_by_day(&all, [], UTC);
        assert!(std::ptr::eq(days[0].events[0], &all[1]));
        assert!(std::ptr::eq(days[1].events[0], &all[0]));
    }

    #[test]
    fn merges_reliability_events_into_the_matching_day() {
        let installs = [event(InstallEventKind::Installed, SEP_15 + 8 * HOUR_MS)];
        let crashes = [reliability(SEP_15 + 20 * HOUR_MS)];
        let days = group_timeline_by_day(&installs, &crashes, UTC);
        assert_eq!(days.len(), 1);
        assert_eq!(days[0].events.len(), 1);
        assert_eq!(days[0].reliability_events.len(), 1);
    }

    #[test]
    fn reliability_only_days_still_get_an_entry() {
        let crashes = [reliability(SEP_15 - 5 * DAY_MS)];
        let days = group_timeline_by_day([], &crashes, UTC);
        assert_eq!(days.len(), 1);
        assert!(days[0].events.is_empty());
        assert_eq!(days[0].reliability_events.len(), 1);
    }

    #[test]
    fn no_events_give_no_days() {
        assert!(group_timeline_by_day([], [], UTC).is_empty());
    }
}
