//! The Incidents tab's list: which loaded records show, and how each outage ended.

use std::collections::{HashMap, HashSet};

use uplink_proto::query::UnixMs;
use uplink_proto::reachability::{
    ReachabilityEvent, ReachabilityEventKind, ReachabilityEventRecord,
};

use super::incident_detail::IncidentOutcome;
use super::incident_events::EventKey;

/// How much of the event log the list shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IncidentScope {
    /// Outages and degradations only.
    #[default]
    Incidents,
    /// Incidents and the recoveries that end them.
    WithRecoveries,
    /// Every event, including route changes and silent hops.
    AllEvents,
}

impl IncidentScope {
    pub const ALL: [Self; 3] = [Self::Incidents, Self::WithRecoveries, Self::AllEvents];

    pub fn label(self) -> &'static str {
        match self {
            Self::Incidents => "Incidents",
            Self::WithRecoveries => "With recoveries",
            Self::AllEvents => "All events",
        }
    }

    pub fn shows(self, kind: ReachabilityEventKind) -> bool {
        use ReachabilityEventKind as K;
        match kind {
            K::EndpointDown | K::HighLatency | K::PacketLoss | K::HopFailure => true,
            K::EndpointRecovered => self != Self::Incidents,
            K::PathChanged | K::HopsSilentDestinationReachable => self == Self::AllEvents,
        }
    }

    /// The kinds a kind filter can pick while this scope is active.
    pub fn kinds(self) -> Vec<ReachabilityEventKind> {
        use ReachabilityEventKind as K;
        [
            K::EndpointDown,
            K::PacketLoss,
            K::HighLatency,
            K::HopFailure,
            K::EndpointRecovered,
            K::PathChanged,
            K::HopsSilentDestinationReachable,
        ]
        .into_iter()
        .filter(|kind| self.shows(*kind))
        .collect()
    }
}

/// What narrows the loaded records.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IncidentFilter {
    pub scope: IncidentScope,
    /// Kinds to keep; empty keeps every kind the scope shows.
    pub kinds: HashSet<ReachabilityEventKind>,
}

impl IncidentFilter {
    pub fn toggle_kind(&mut self, kind: ReachabilityEventKind) {
        if !self.kinds.remove(&kind) {
            self.kinds.insert(kind);
        }
    }

    pub fn set_scope(&mut self, scope: IncidentScope) {
        self.scope = scope;
        self.kinds.retain(|kind| scope.shows(*kind));
    }

    fn keeps(&self, kind: ReachabilityEventKind) -> bool {
        self.scope.shows(kind) && (self.kinds.is_empty() || self.kinds.contains(&kind))
    }
}

/// One shown record with how its outage ended.
#[derive(Debug, Clone, PartialEq)]
pub struct IncidentRow<'a> {
    pub record: &'a ReachabilityEventRecord,
    pub key: EventKey,
    pub outcome: IncidentOutcome,
}

/// The records `filter` keeps, in the order given. An outage is paired with its recovery among
/// all `records`, hidden or not, so narrowing the list never turns a resolved outage into an
/// open one.
pub fn visible_incidents<'a>(
    records: &'a [ReachabilityEventRecord],
    filter: &IncidentFilter,
) -> Vec<IncidentRow<'a>> {
    let mut recoveries: HashMap<&str, Vec<(UnixMs, u64)>> = HashMap::new();
    for record in records {
        if let ReachabilityEvent::EndpointRecovered {
            target_id,
            down_for_ms,
            ts_unix_ms,
        } = &record.event
        {
            recoveries
                .entry(target_id.as_str())
                .or_default()
                .push((*ts_unix_ms, *down_for_ms));
        }
    }
    records
        .iter()
        .filter(|record| filter.keeps(record.event.kind()))
        .map(|record| {
            let key = EventKey::of(record);
            let outcome = if key.kind == ReachabilityEventKind::EndpointDown {
                recoveries
                    .get(key.target_id.as_str())
                    .into_iter()
                    .flatten()
                    .filter(|(ts, _)| *ts >= key.ts_unix_ms)
                    .min_by_key(|(ts, _)| *ts)
                    .map_or(IncidentOutcome::Ongoing, |(recovered_at, down_for_ms)| {
                        IncidentOutcome::Resolved {
                            recovered_at: *recovered_at,
                            down_for_ms: *down_for_ms,
                        }
                    })
            } else {
                IncidentOutcome::NotAnOutage
            };
            IncidentRow {
                record,
                key,
                outcome,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(event: ReachabilityEvent) -> ReachabilityEventRecord {
        ReachabilityEventRecord {
            event,
            summary: "s".into(),
        }
    }

    fn down(ts: i64, target: &str) -> ReachabilityEventRecord {
        record(ReachabilityEvent::EndpointDown {
            target_id: target.into(),
            consecutive_failures: 3,
            blamed_hop: None,
            ts_unix_ms: ts,
        })
    }

    fn recovered(ts: i64, target: &str, down_for_ms: u64) -> ReachabilityEventRecord {
        record(ReachabilityEvent::EndpointRecovered {
            target_id: target.into(),
            down_for_ms,
            ts_unix_ms: ts,
        })
    }

    fn loss(ts: i64, target: &str) -> ReachabilityEventRecord {
        record(ReachabilityEvent::PacketLoss {
            target_id: target.into(),
            loss_pct: 40.0,
            threshold_pct: 20.0,
            from_hop: None,
            ts_unix_ms: ts,
        })
    }

    fn feed() -> Vec<ReachabilityEventRecord> {
        vec![
            recovered(5_000, "a", 2_000),
            down(3_000, "a"),
            down(2_500, "b"),
            loss(2_000, "a"),
        ]
    }

    fn timestamps(rows: &[IncidentRow<'_>]) -> Vec<i64> {
        rows.iter().map(|r| r.key.ts_unix_ms).collect()
    }

    #[test]
    fn recoveries_are_hidden_until_asked_for() {
        let records = feed();
        let incidents = visible_incidents(&records, &IncidentFilter::default());
        assert_eq!(timestamps(&incidents), [3_000, 2_500, 2_000]);

        let mut filter = IncidentFilter::default();
        filter.set_scope(IncidentScope::WithRecoveries);
        assert_eq!(
            timestamps(&visible_incidents(&records, &filter)),
            [5_000, 3_000, 2_500, 2_000]
        );
    }

    #[test]
    fn an_outage_reads_resolved_or_open_from_its_own_targets_recovery() {
        let records = feed();
        let rows = visible_incidents(&records, &IncidentFilter::default());
        assert_eq!(
            rows[0].outcome,
            IncidentOutcome::Resolved {
                recovered_at: 5_000,
                down_for_ms: 2_000
            }
        );
        assert_eq!(rows[1].outcome, IncidentOutcome::Ongoing, "target b");
        assert_eq!(rows[2].outcome, IncidentOutcome::NotAnOutage);
    }

    #[test]
    fn hiding_recoveries_does_not_reopen_a_resolved_outage() {
        let records = feed();
        let mut filter = IncidentFilter::default();
        filter.toggle_kind(ReachabilityEventKind::EndpointDown);
        let rows = visible_incidents(&records, &filter);
        assert_eq!(timestamps(&rows), [3_000, 2_500]);
        assert!(matches!(rows[0].outcome, IncidentOutcome::Resolved { .. }));
    }

    #[test]
    fn a_kind_filter_keeps_only_the_picked_kinds() {
        let records = feed();
        let mut filter = IncidentFilter::default();
        filter.toggle_kind(ReachabilityEventKind::PacketLoss);
        assert_eq!(timestamps(&visible_incidents(&records, &filter)), [2_000]);
        filter.toggle_kind(ReachabilityEventKind::PacketLoss);
        assert_eq!(visible_incidents(&records, &filter).len(), 3);
    }

    #[test]
    fn narrowing_the_scope_drops_kinds_it_no_longer_offers() {
        let mut filter = IncidentFilter::default();
        filter.set_scope(IncidentScope::AllEvents);
        filter.toggle_kind(ReachabilityEventKind::PathChanged);
        filter.toggle_kind(ReachabilityEventKind::PacketLoss);
        filter.set_scope(IncidentScope::Incidents);
        assert_eq!(
            filter.kinds,
            HashSet::from([ReachabilityEventKind::PacketLoss])
        );
    }

    #[test]
    fn a_recovery_older_than_the_outage_does_not_end_it() {
        let records = vec![down(9_000, "a"), recovered(1_000, "a", 500)];
        let rows = visible_incidents(&records, &IncidentFilter::default());
        assert_eq!(rows[0].outcome, IncidentOutcome::Ongoing);
    }
}
