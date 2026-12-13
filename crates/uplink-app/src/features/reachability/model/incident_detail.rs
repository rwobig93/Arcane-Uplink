//! One incident opened in a dialog: the record itself, how the outage ended and the evidence
//! behind its likely cause.
//!
//! [`IncidentLink`] is the stable id other screens use to open an incident: the kind, target
//! and timestamp of the incident's own event (for an outage, when it went down, never a later
//! repeat).

use uplink_proto::query::UnixMs;
use uplink_proto::reachability::{
    IncidentAnalysis, ReachabilityEvent, ReachabilityEventKind, ReachabilityEventRecord,
};

use super::incident_events::EventKey;
use crate::features::reachability::client::Failure;
use crate::features::reachability::Loadable;

/// Identifies one incident; the same triple that names its report.
pub type IncidentLink = EventKey;

/// Whether an incident of this kind has recorded evidence for its likely cause.
pub fn has_analysis(kind: ReachabilityEventKind) -> bool {
    matches!(
        kind,
        ReachabilityEventKind::EndpointDown
            | ReachabilityEventKind::PacketLoss
            | ReachabilityEventKind::HopFailure
    )
}

/// How an outage ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IncidentOutcome {
    /// The target went down and no recovery is recorded after it.
    Ongoing,
    Resolved {
        recovered_at: UnixMs,
        down_for_ms: u64,
    },
    /// The incident is not an outage, so it has no end.
    NotAnOutage,
}

impl IncidentOutcome {
    /// Pairs an `EndpointDown` with the next `EndpointRecovered` of the same target in
    /// `records`, which may be in any order.
    pub fn of(records: &[ReachabilityEventRecord], key: &IncidentLink) -> Self {
        if key.kind != ReachabilityEventKind::EndpointDown {
            return Self::NotAnOutage;
        }
        records
            .iter()
            .filter_map(|record| match record.event {
                ReachabilityEvent::EndpointRecovered {
                    ref target_id,
                    down_for_ms,
                    ts_unix_ms,
                } if *target_id == key.target_id && ts_unix_ms >= key.ts_unix_ms => {
                    Some((ts_unix_ms, down_for_ms))
                }
                _ => None,
            })
            .min_by_key(|(ts, _)| *ts)
            .map_or(Self::Ongoing, |(recovered_at, down_for_ms)| {
                Self::Resolved {
                    recovered_at,
                    down_for_ms,
                }
            })
    }
}

/// State of the incident dialog.
#[derive(Debug)]
pub struct IncidentDetail {
    key: IncidentLink,
    /// `Ready(None)` once the incident is known to be gone from the store.
    record: Loadable<Option<ReachabilityEventRecord>>,
    /// Records of the target at or after the incident, for how an outage ended.
    following: Vec<ReachabilityEventRecord>,
    analysis: Loadable<Option<IncidentAnalysis>>,
}

impl IncidentDetail {
    /// Waits for the incident to be fetched.
    pub fn loading(key: IncidentLink) -> Self {
        Self {
            key,
            record: Loadable::Loading,
            following: Vec::new(),
            analysis: Loadable::Idle,
        }
    }

    /// Opens on an incident already at hand, with the records that may hold its recovery.
    pub fn found(
        key: IncidentLink,
        record: ReachabilityEventRecord,
        following: Vec<ReachabilityEventRecord>,
    ) -> Self {
        Self {
            key,
            record: Loadable::Ready(Some(record)),
            following,
            analysis: Loadable::Idle,
        }
    }

    pub fn key(&self) -> &IncidentLink {
        &self.key
    }

    pub fn record(&self) -> &Loadable<Option<ReachabilityEventRecord>> {
        &self.record
    }

    pub fn analysis(&self) -> &Loadable<Option<IncidentAnalysis>> {
        &self.analysis
    }

    /// The incident, once found.
    pub fn found_record(&self) -> Option<&ReachabilityEventRecord> {
        self.record.ready().and_then(Option::as_ref)
    }

    pub fn outcome(&self) -> IncidentOutcome {
        IncidentOutcome::of(&self.following, &self.key)
    }

    /// Whether the evidence is still to be requested.
    pub fn wants_analysis(&self) -> bool {
        has_analysis(self.key.kind) && matches!(self.analysis, Loadable::Idle)
    }

    pub fn start_analysis(&mut self) {
        self.analysis = Loadable::Loading;
    }

    /// Takes the targeted fetch of the incident for `key`; any other reply is dropped.
    pub fn set_record(
        &mut self,
        key: &IncidentLink,
        result: Result<Vec<ReachabilityEventRecord>, Failure>,
    ) {
        if &self.key != key {
            return;
        }
        let key = self.key.clone();
        self.record = Loadable::from_result(
            result.map(|records| records.into_iter().find(|r| EventKey::of(r) == key)),
        );
    }

    /// Takes the records following the incident for `key`; any other reply is dropped.
    pub fn set_following(
        &mut self,
        key: &IncidentLink,
        result: Result<Vec<ReachabilityEventRecord>, Failure>,
    ) {
        if &self.key == key {
            if let Ok(records) = result {
                self.following = records;
            }
        }
    }

    /// Takes the evidence for `key`; any other reply is dropped.
    pub fn set_analysis(
        &mut self,
        key: &IncidentLink,
        result: Result<Option<IncidentAnalysis>, Failure>,
    ) {
        if &self.key == key {
            self.analysis = Loadable::from_result(result);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn down(ts: i64) -> ReachabilityEventRecord {
        ReachabilityEventRecord {
            event: ReachabilityEvent::EndpointDown {
                target_id: "t".into(),
                consecutive_failures: 3,
                blamed_hop: None,
                ts_unix_ms: ts,
            },
            summary: "down".into(),
        }
    }

    fn recovered(target: &str, ts: i64, down_for_ms: u64) -> ReachabilityEventRecord {
        ReachabilityEventRecord {
            event: ReachabilityEvent::EndpointRecovered {
                target_id: target.into(),
                down_for_ms,
                ts_unix_ms: ts,
            },
            summary: "up".into(),
        }
    }

    fn key(ts: i64) -> IncidentLink {
        EventKey::of(&down(ts))
    }

    #[test]
    fn an_outage_pairs_with_the_next_recovery_of_the_same_target() {
        let records = [
            recovered("t", 900, 5),
            recovered("other", 1_500, 1),
            recovered("t", 3_000, 2_000),
            recovered("t", 2_000, 1_000),
        ];
        assert_eq!(
            IncidentOutcome::of(&records, &key(1_000)),
            IncidentOutcome::Resolved {
                recovered_at: 2_000,
                down_for_ms: 1_000
            }
        );
    }

    #[test]
    fn an_outage_without_a_later_recovery_is_ongoing() {
        let records = [recovered("t", 900, 5), recovered("other", 1_500, 1)];
        assert_eq!(
            IncidentOutcome::of(&records, &key(1_000)),
            IncidentOutcome::Ongoing
        );
    }

    #[test]
    fn other_kinds_have_no_outcome() {
        let loss = EventKey {
            kind: ReachabilityEventKind::PacketLoss,
            ..key(1_000)
        };
        assert_eq!(
            IncidentOutcome::of(&[recovered("t", 2_000, 1)], &loss),
            IncidentOutcome::NotAnOutage
        );
    }

    #[test]
    fn a_fetch_that_misses_the_incident_means_it_is_not_stored() {
        let mut detail = IncidentDetail::loading(key(1_000));
        detail.set_record(&key(1_000), Ok(vec![down(2_000)]));
        assert_eq!(detail.record(), &Loadable::Ready(None));
        detail.set_record(&key(1_000), Ok(vec![down(1_000)]));
        assert!(detail.found_record().is_some());
    }

    #[test]
    fn replies_for_another_incident_are_dropped() {
        let mut detail = IncidentDetail::loading(key(1_000));
        detail.set_record(&key(2_000), Ok(vec![down(2_000)]));
        assert!(detail.record().is_loading());
        detail.set_analysis(&key(2_000), Ok(None));
        assert_eq!(detail.analysis(), &Loadable::Idle);
        detail.set_following(&key(2_000), Ok(vec![recovered("t", 3_000, 1)]));
        assert_eq!(detail.outcome(), IncidentOutcome::Ongoing);
    }

    #[test]
    fn evidence_is_only_requested_for_kinds_that_record_it() {
        let mut detail = IncidentDetail::loading(key(1_000));
        assert!(detail.wants_analysis());
        detail.start_analysis();
        assert!(!detail.wants_analysis());
        let path = IncidentDetail::loading(EventKey {
            kind: ReachabilityEventKind::PathChanged,
            ..key(1_000)
        });
        assert!(!path.wants_analysis());
    }
}
