use std::collections::BTreeMap;

use time::UtcOffset;
use uplink_proto::installs::{InstallEvent, InstallEventKind, ReliabilityEvent};

use crate::kit::timeline::group_by_day;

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
        InstallEventKind::Uninstalled => "Removed",
        InstallEventKind::Updated { .. } => "Updated",
        InstallEventKind::Failed { .. } => "Install failed",
    }
}

#[derive(Debug, Clone)]
pub struct TimelineDayGroup<'a> {
    /// `YYYY-MM-DD` in the display offset.
    pub date_key: String,
    pub label: String,
    /// Each event with its position in the source collection.
    pub events: Vec<(usize, &'a InstallEvent)>,
    pub reliability_events: Vec<(usize, &'a ReliabilityEvent)>,
}

/// Groups install and reliability events by calendar day: newest day first, newest event first
/// within a day. Reliability events are always merged in; the caller decides whether to show them.
pub fn group_timeline_by_day<'a>(
    events: impl IntoIterator<Item = (usize, &'a InstallEvent)>,
    reliability_events: impl IntoIterator<Item = (usize, &'a ReliabilityEvent)>,
    offset: UtcOffset,
) -> Vec<TimelineDayGroup<'a>> {
    let mut groups: BTreeMap<String, TimelineDayGroup<'a>> = BTreeMap::new();
    let events: Vec<_> = events.into_iter().collect();
    let reliability_events: Vec<_> = reliability_events.into_iter().collect();
    for day in group_by_day(&events, |(_, e)| e.ts_unix_ms, offset) {
        groups.insert(
            day.date_key.clone(),
            TimelineDayGroup {
                date_key: day.date_key,
                label: day.label,
                events: day.items.into_iter().copied().collect(),
                reliability_events: Vec::new(),
            },
        );
    }
    for day in group_by_day(&reliability_events, |(_, e)| e.ts_unix_ms, offset) {
        groups
            .entry(day.date_key.clone())
            .or_insert_with(|| TimelineDayGroup {
                date_key: day.date_key,
                label: day.label,
                events: Vec::new(),
                reliability_events: Vec::new(),
            })
            .reliability_events = day.items.into_iter().copied().collect();
    }
    let mut days: Vec<_> = groups.into_values().collect();
    days.reverse();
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
        assert_eq!(event_kind_label(&InstallEventKind::Uninstalled), "Removed");
        assert_eq!(
            event_kind_label(&InstallEventKind::Updated { from_version: None }),
            "Updated"
        );
        assert_eq!(
            event_kind_label(&InstallEventKind::Failed { reason: "x".into() }),
            "Install failed"
        );
    }

    #[test]
    fn groups_by_day_newest_first() {
        let day1 = event(InstallEventKind::Installed, SEP_15 - DAY_MS + 10 * HOUR_MS);
        let day2a = event(InstallEventKind::Installed, SEP_15 + 9 * HOUR_MS);
        let day2b = event(InstallEventKind::Installed, SEP_15 + 18 * HOUR_MS);
        let all = [day1, day2a, day2b];
        let days = group_timeline_by_day(all.iter().enumerate(), [], UTC);
        assert_eq!(days.len(), 2);
        assert_eq!(days[0].date_key, "2026-09-15");
        assert_eq!(days[0].label, "September 15, 2026");
        assert_eq!(days[0].events[0].0, 2);
        assert_eq!(days[0].events[1].0, 1);
        assert_eq!(days[1].events[0].0, 0);
    }

    #[test]
    fn newer_days_sort_before_older_days() {
        let all = [
            event(InstallEventKind::Installed, SEP_15 - 14 * DAY_MS),
            event(InstallEventKind::Installed, SEP_15 + 5 * DAY_MS),
        ];
        let days = group_timeline_by_day(all.iter().enumerate(), [], UTC);
        assert_eq!(days[0].events[0].0, 1);
        assert_eq!(days[1].events[0].0, 0);
    }

    #[test]
    fn merges_reliability_events_into_the_matching_day() {
        let installs = [event(InstallEventKind::Installed, SEP_15 + 8 * HOUR_MS)];
        let crashes = [reliability(SEP_15 + 20 * HOUR_MS)];
        let days =
            group_timeline_by_day(installs.iter().enumerate(), crashes.iter().enumerate(), UTC);
        assert_eq!(days.len(), 1);
        assert_eq!(days[0].events.len(), 1);
        assert_eq!(days[0].reliability_events.len(), 1);
    }

    #[test]
    fn reliability_only_days_still_get_an_entry() {
        let crashes = [reliability(SEP_15 - 5 * DAY_MS)];
        let days = group_timeline_by_day([], crashes.iter().enumerate(), UTC);
        assert_eq!(days.len(), 1);
        assert!(days[0].events.is_empty());
        assert_eq!(days[0].reliability_events.len(), 1);
    }

    #[test]
    fn no_events_give_no_days() {
        assert!(group_timeline_by_day([], [], UTC).is_empty());
    }
}
