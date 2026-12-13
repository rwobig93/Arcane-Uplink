//! Incident records: identity, merging history with live appends, and the hop or path change
//! an incident names.
//!
//! Every record carries the agent-built `summary`; nothing here formats incident text.

use std::collections::HashSet;
use std::net::IpAddr;

use uplink_proto::query::{EventQuery, UnixMs};
use uplink_proto::reachability::{
    Event, HopLabel, HopRef, ProbeRun, ReachabilityEvent, ReachabilityEventKind,
    ReachabilityEventRecord, ReadCommand, TargetState,
};

/// The summarised incident carried by a live `Events` topic message, or `None` for the legacy
/// summary-less `Reachability` payload (still decodable, no longer emitted). `None` means the
/// caller must refetch history for the agent-built summary instead of rendering a bare event.
pub fn live_incident_record(event: &Event) -> Option<&ReachabilityEventRecord> {
    match event {
        Event::Incident(record) => Some(record),
        Event::Reachability(_) | Event::Run(_) => None,
    }
}

/// Readable name of an event, as shown in the log and exports.
pub fn event_kind_of(event: &ReachabilityEvent) -> &'static str {
    crate::copy::reachability_event_label(event.kind())
}

/// Stable identity of a record. Events carry no agent id, so the key is the discriminant,
/// target and timestamp - unique in practice because the engine emits at most one event of a
/// kind per target per millisecond. It is also exactly what names an incident report.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EventKey {
    pub kind: ReachabilityEventKind,
    pub target_id: String,
    pub ts_unix_ms: UnixMs,
}

impl EventKey {
    pub fn of(record: &ReachabilityEventRecord) -> Self {
        Self {
            kind: record.event.kind(),
            target_id: record.event.target_id().to_owned(),
            ts_unix_ms: record.event.ts_unix_ms(),
        }
    }
}

/// Merges live-appended records into a history list, newest first, without duplicates.
pub fn merge_event_records(
    history: &[ReachabilityEventRecord],
    live: &[ReachabilityEventRecord],
) -> Vec<ReachabilityEventRecord> {
    let mut seen: HashSet<EventKey> = history.iter().map(EventKey::of).collect();
    let mut merged = history.to_vec();
    for record in live {
        if seen.insert(EventKey::of(record)) {
            merged.push(record.clone());
        }
    }
    merged.sort_by_key(|r| std::cmp::Reverse(r.event.ts_unix_ms()));
    merged
}

/// The hop an event blames, when it names one.
pub fn blamed_hop_of(event: &ReachabilityEvent) -> Option<&HopRef> {
    match event {
        ReachabilityEvent::EndpointDown { blamed_hop, .. } => blamed_hop.as_ref(),
        ReachabilityEvent::PacketLoss { from_hop, .. } => from_hop.as_ref(),
        ReachabilityEvent::HopFailure { hop, .. } => Some(hop),
        _ => None,
    }
}

/// How a hop is recognised across incidents: by address when it answered, otherwise by its
/// position on one target's path, since a silent hop has no address to match on.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum HopIdentity {
    Address(IpAddr),
    TargetHop { target_id: String, ttl: u8 },
}

impl HopIdentity {
    pub fn of(target_id: &str, hop: &HopRef) -> Self {
        match hop.address {
            Some(address) => Self::Address(address),
            None => Self::TargetHop {
                target_id: target_id.to_owned(),
                ttl: hop.ttl,
            },
        }
    }

    /// The blame history request for this hop.
    pub fn blame_history_command(&self, query: EventQuery) -> ReadCommand {
        match self {
            Self::Address(address) => ReadCommand::HopBlameHistory {
                target_id: None,
                address: Some(*address),
                ttl: None,
                query,
            },
            Self::TargetHop { target_id, ttl } => ReadCommand::HopBlameHistory {
                target_id: Some(target_id.clone()),
                address: None,
                ttl: Some(*ttl),
                query,
            },
        }
    }
}

/// The hop an incident names only while the target is still in that incident. A blame outlives
/// its incident in the event log, so the live target state and latest run decide whether it
/// still applies; the badge, graph halo and hop table all read this one result.
pub struct ActiveCause;

impl ActiveCause {
    /// `records` may be in any order. A recovery newer than the blaming event ends the incident.
    pub fn resolve<'a>(
        records: &'a [ReachabilityEventRecord],
        target_id: &str,
        state: TargetState,
        latest_run: Option<&ProbeRun>,
    ) -> Option<&'a HopRef> {
        Self::resolve_record(records, target_id, state, latest_run)
            .and_then(|r| blamed_hop_of(&r.event))
    }

    /// The incident record behind [`Self::resolve`], whether or not it names a hop.
    pub fn resolve_record<'a>(
        records: &'a [ReachabilityEventRecord],
        target_id: &str,
        state: TargetState,
        latest_run: Option<&ProbeRun>,
    ) -> Option<&'a ReachabilityEventRecord> {
        if !matches!(state, TargetState::Down | TargetState::Degraded) {
            return None;
        }
        let own = || records.iter().filter(|r| r.event.target_id() == target_id);
        let recovered_at = own()
            .filter(|r| matches!(r.event, ReachabilityEvent::EndpointRecovered { .. }))
            .map(|r| r.event.ts_unix_ms())
            .max();
        let open = |r: &&ReachabilityEventRecord| {
            recovered_at.is_none_or(|recovered| r.event.ts_unix_ms() > recovered)
        };
        let newest = |blames: fn(&ReachabilityEvent) -> bool| {
            own()
                .filter(open)
                .filter(|r| blames(&r.event))
                .max_by_key(|r| r.event.ts_unix_ms())
        };
        match state {
            TargetState::Down => newest(|e| {
                matches!(
                    e,
                    ReachabilityEvent::EndpointDown { .. } | ReachabilityEvent::HopFailure { .. }
                )
            }),
            _ => own()
                .filter(open)
                .filter(|r| {
                    matches!(
                        r.event,
                        ReachabilityEvent::PacketLoss { threshold_pct, .. }
                            if latest_run.is_some_and(|run| run.ping.loss_pct >= threshold_pct)
                    )
                })
                .max_by_key(|r| r.event.ts_unix_ms()),
        }
    }
}

/// The baseline and observed hops of a `PathChanged` event, rendered directly by the path graph
/// and the route history rather than diffed against a client-side baseline. The label vectors
/// run parallel to the address vectors and are empty for events recorded without them.
#[derive(Debug, Clone, PartialEq)]
pub struct PathChange {
    pub target_id: String,
    pub baseline: Vec<Option<IpAddr>>,
    pub observed: Vec<Option<IpAddr>>,
    pub baseline_labels: Vec<Option<HopLabel>>,
    pub observed_labels: Vec<Option<HopLabel>>,
    pub ts_unix_ms: UnixMs,
}

impl PathChange {
    /// The change a `PathChanged` event records, `None` for any other event.
    pub fn from_event(event: &ReachabilityEvent) -> Option<Self> {
        match event {
            ReachabilityEvent::PathChanged {
                target_id,
                baseline,
                observed,
                baseline_labels,
                observed_labels,
                ts_unix_ms,
            } => Some(Self {
                target_id: target_id.clone(),
                baseline: baseline.clone(),
                observed: observed.clone(),
                baseline_labels: baseline_labels.clone(),
                observed_labels: observed_labels.clone(),
                ts_unix_ms: *ts_unix_ms,
            }),
            _ => None,
        }
    }
}

/// The most recent `PathChanged` for a target in records ordered newest first.
pub fn latest_path_change(
    records: &[ReachabilityEventRecord],
    target_id: &str,
) -> Option<PathChange> {
    records
        .iter()
        .filter(|r| r.event.target_id() == target_id)
        .find_map(|r| PathChange::from_event(&r.event))
}

/// Records one feed keeps: what a single history query returns, so a long session of live
/// appends shows the same depth as a fresh load.
pub const FEED_LIMIT: usize = crate::features::reachability::client::EVENTS_LIMIT as usize;

/// History for one query (a target or all of them, over a range) plus live appends since it
/// was loaded, newest first and capped at the query limit. A new query drops the appends: they
/// belong to the previous one.
#[derive(Debug, Clone, Default)]
pub struct IncidentFeed {
    target: Option<String>,
    /// Keys of exactly the retained records.
    seen: HashSet<EventKey>,
    merged: Vec<ReachabilityEventRecord>,
}

impl IncidentFeed {
    /// Starts a new query for `target` (`None` is every target).
    pub fn reset(&mut self, target: Option<String>) {
        *self = Self {
            target,
            ..Self::default()
        };
    }

    pub fn target(&self) -> Option<&str> {
        self.target.as_deref()
    }

    pub fn set_history(&mut self, history: Vec<ReachabilityEventRecord>) {
        let mut merged = merge_event_records(&history, &self.merged);
        merged.truncate(FEED_LIMIT);
        self.seen = merged.iter().map(EventKey::of).collect();
        self.merged = merged;
    }

    /// Inserts a live record at its place by time when it belongs to the query, is new and is
    /// not older than every retained record of a full feed; returns whether it did.
    pub fn append(&mut self, record: &ReachabilityEventRecord) -> bool {
        if self
            .target
            .as_deref()
            .is_some_and(|t| t != record.event.target_id())
        {
            return false;
        }
        let key = EventKey::of(record);
        if self.seen.contains(&key) {
            return false;
        }
        let ts = record.event.ts_unix_ms();
        let at = self.merged.partition_point(|r| r.event.ts_unix_ms() >= ts);
        if at >= FEED_LIMIT {
            return false;
        }
        self.merged.insert(at, record.clone());
        self.seen.insert(key);
        if self.merged.len() > FEED_LIMIT {
            if let Some(dropped) = self.merged.pop() {
                self.seen.remove(&EventKey::of(&dropped));
            }
        }
        true
    }

    /// History and appends merged, newest first.
    pub fn records(&self) -> &[ReachabilityEventRecord] {
        &self.merged
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    fn record(event: ReachabilityEvent) -> ReachabilityEventRecord {
        record_with(event, "summary")
    }

    fn record_with(event: ReachabilityEvent, summary: &str) -> ReachabilityEventRecord {
        ReachabilityEventRecord {
            event,
            summary: summary.into(),
        }
    }

    fn ip(last: u8) -> Option<IpAddr> {
        Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, last)))
    }

    fn hop(ttl: u8, last: u8) -> HopRef {
        HopRef {
            ttl,
            address: ip(last),
            enrichment: None,
        }
    }

    fn endpoint_down(ts: i64, target: &str) -> ReachabilityEvent {
        ReachabilityEvent::EndpointDown {
            target_id: target.into(),
            consecutive_failures: 3,
            blamed_hop: Some(hop(5, 5)),
            ts_unix_ms: ts,
        }
    }

    fn endpoint_recovered(ts: i64, target: &str) -> ReachabilityEvent {
        ReachabilityEvent::EndpointRecovered {
            target_id: target.into(),
            down_for_ms: 1000,
            ts_unix_ms: ts,
        }
    }

    #[test]
    fn names_event_kinds_in_plain_words() {
        assert_eq!(event_kind_of(&endpoint_down(1, "t1")), "Target went down");
        assert_eq!(
            event_kind_of(&endpoint_recovered(1, "t1")),
            "Target recovered"
        );
    }

    #[test]
    fn dedupes_identical_records_from_history_and_a_later_fetch() {
        let history = [record(endpoint_down(1000, "t1"))];
        let refetched = [
            record(endpoint_down(1000, "t1")),
            record(endpoint_recovered(2000, "t1")),
        ];
        let merged = merge_event_records(&history, &refetched);
        assert_eq!(merged.len(), 2);
        let keys: HashSet<_> = merged.iter().map(EventKey::of).collect();
        assert_eq!(keys.len(), 2);
    }

    #[test]
    fn sorts_merged_records_newest_first() {
        let merged = merge_event_records(
            &[record(endpoint_down(1000, "t1"))],
            &[record(endpoint_recovered(3000, "t1"))],
        );
        let kinds: Vec<_> = merged.iter().map(|r| event_kind_of(&r.event)).collect();
        assert_eq!(kinds, ["Target recovered", "Target went down"]);
    }

    #[test]
    fn does_not_drop_a_history_record_absent_from_a_newer_narrower_fetch() {
        let merged = merge_event_records(&[record(endpoint_down(1000, "t1"))], &[]);
        assert_eq!(merged.len(), 1);
    }

    #[test]
    fn returns_the_summarised_record_streamed_by_the_events_topic() {
        let incident = record_with(
            endpoint_down(1000, "t1"),
            "t1 unreachable; loss begins at hop 5",
        );
        let event = Event::Incident(Box::new(incident.clone()));
        assert_eq!(live_incident_record(&event), Some(&incident));
    }

    #[test]
    fn returns_none_for_the_legacy_summary_less_payload_so_the_caller_refetches() {
        let event = Event::Reachability(endpoint_down(1000, "t1"));
        assert_eq!(live_incident_record(&event), None);
    }

    #[test]
    fn extracts_the_blamed_hop_from_endpoint_down() {
        assert_eq!(blamed_hop_of(&endpoint_down(1, "t1")), Some(&hop(5, 5)));
    }

    #[test]
    fn returns_none_for_an_event_that_names_no_hop() {
        assert_eq!(blamed_hop_of(&endpoint_recovered(1, "t1")), None);
    }

    fn hop_failure(ts: i64, target: &str, ttl: u8) -> ReachabilityEvent {
        ReachabilityEvent::HopFailure {
            target_id: target.into(),
            hop: hop(ttl, ttl),
            consecutive_failures: 4,
            ts_unix_ms: ts,
        }
    }

    fn packet_loss(ts: i64, target: &str, threshold: f64) -> ReachabilityEvent {
        ReachabilityEvent::PacketLoss {
            target_id: target.into(),
            loss_pct: 40.0,
            threshold_pct: threshold,
            from_hop: Some(hop(3, 3)),
            ts_unix_ms: ts,
        }
    }

    fn run_with_loss(loss_pct: f64) -> ProbeRun {
        crate::features::reachability::model::runs_history::test_support::run(
            1,
            loss_pct,
            Vec::new(),
        )
    }

    #[test]
    fn a_down_target_names_the_newest_blame_ignoring_other_targets() {
        let records = [
            record(endpoint_down(2000, "t1")),
            record(hop_failure(1000, "t1", 9)),
            record(endpoint_down(5000, "t2")),
        ];
        let cause = |id| ActiveCause::resolve(&records, id, TargetState::Down, None);
        assert_eq!(cause("t1"), Some(&hop(5, 5)));
        assert_eq!(cause("t3"), None);
    }

    #[test]
    fn a_recovery_newer_than_the_blame_ends_the_cause() {
        let records = [
            record(endpoint_recovered(3000, "t1")),
            record(endpoint_down(2000, "t1")),
        ];
        assert_eq!(
            ActiveCause::resolve(&records, "t1", TargetState::Down, None),
            None
        );
        let again = [record(endpoint_down(4000, "t1")), records[0].clone()];
        assert_eq!(
            ActiveCause::resolve(&again, "t1", TargetState::Down, None),
            Some(&hop(5, 5))
        );
    }

    #[test]
    fn an_up_or_unknown_target_has_no_cause() {
        let records = [record(endpoint_down(2000, "t1"))];
        for state in [TargetState::Up, TargetState::Unknown] {
            assert_eq!(ActiveCause::resolve(&records, "t1", state, None), None);
        }
    }

    #[test]
    fn a_degraded_target_keeps_a_loss_cause_only_while_loss_stays_over_the_threshold() {
        let records = [record(packet_loss(2000, "t1", 20.0))];
        let degraded = |loss| {
            ActiveCause::resolve(
                &records,
                "t1",
                TargetState::Degraded,
                Some(&run_with_loss(loss)),
            )
        };
        assert_eq!(degraded(35.0), Some(&hop(3, 3)));
        assert_eq!(degraded(5.0), None);
        assert_eq!(
            ActiveCause::resolve(&records, "t1", TargetState::Degraded, None),
            None
        );
    }

    #[test]
    fn a_down_target_does_not_take_a_loss_blame() {
        let records = [record(packet_loss(2000, "t1", 20.0))];
        assert_eq!(
            ActiveCause::resolve(&records, "t1", TargetState::Down, None),
            None
        );
    }

    #[test]
    fn returns_the_most_recent_path_change_for_a_target() {
        let change = ReachabilityEvent::PathChanged {
            target_id: "t1".into(),
            baseline: vec![ip(1)],
            observed: vec![ip(2)],
            baseline_labels: Vec::new(),
            observed_labels: Vec::new(),
            ts_unix_ms: 1000,
        };
        assert_eq!(
            latest_path_change(&[record(change)], "t1"),
            Some(PathChange {
                target_id: "t1".into(),
                baseline: vec![ip(1)],
                observed: vec![ip(2)],
                baseline_labels: Vec::new(),
                observed_labels: Vec::new(),
                ts_unix_ms: 1000,
            })
        );
    }

    #[test]
    fn returns_none_when_no_path_change_exists_for_the_target() {
        assert_eq!(
            latest_path_change(&[record(endpoint_down(1, "t1"))], "t1"),
            None
        );
    }

    #[test]
    fn a_feed_appends_live_records_for_its_target_once() {
        let mut feed = IncidentFeed::default();
        feed.reset(Some("t1".into()));
        feed.set_history(vec![record(endpoint_down(1000, "t1"))]);
        assert!(
            !feed.append(&record(endpoint_down(1000, "t1"))),
            "already in history"
        );
        assert!(
            !feed.append(&record(endpoint_down(2000, "t2"))),
            "other target"
        );
        assert!(feed.append(&record(endpoint_recovered(3000, "t1"))));
        assert!(!feed.append(&record(endpoint_recovered(3000, "t1"))));
        assert_eq!(feed.records().len(), 2);
        assert_eq!(feed.records()[0].event.ts_unix_ms(), 3000);

        feed.reset(None);
        assert!(
            feed.records().is_empty(),
            "a new query drops the old appends"
        );
        assert!(feed.append(&record(endpoint_down(2000, "t2"))));
    }

    fn timestamps(feed: &IncidentFeed) -> Vec<i64> {
        feed.records()
            .iter()
            .map(|r| r.event.ts_unix_ms())
            .collect()
    }

    #[test]
    fn a_feed_keeps_at_most_the_query_limit_newest_first() {
        let mut feed = IncidentFeed::default();
        feed.reset(Some("t1".into()));
        feed.set_history(
            (0..FEED_LIMIT as i64)
                .map(|i| record(endpoint_down(i * 10, "t1")))
                .collect(),
        );
        // Hours of live records for a flapping target, one every few seconds.
        let live = 5_000_i64;
        for i in 0..live {
            assert!(feed.append(&record(endpoint_recovered(100_000 + i * 3_000, "t1"))));
        }
        assert_eq!(feed.records().len(), FEED_LIMIT);
        assert_eq!(feed.seen.len(), FEED_LIMIT, "keys track what is retained");
        let ts = timestamps(&feed);
        assert_eq!(ts[0], 100_000 + (live - 1) * 3_000);
        assert!(ts.windows(2).all(|pair| pair[0] > pair[1]), "newest first");

        assert!(
            !feed.append(&record(endpoint_down(5, "t1"))),
            "older than everything a full feed keeps"
        );
        let newest = record(endpoint_recovered(100_000 + (live - 1) * 3_000, "t1"));
        assert!(
            !feed.append(&newest),
            "a retained record is not added twice"
        );
        assert_eq!(feed.records().len(), FEED_LIMIT);
    }

    #[test]
    fn a_live_append_lands_in_sorted_position() {
        let mut feed = IncidentFeed::default();
        feed.reset(None);
        feed.set_history(vec![
            record(endpoint_down(3000, "t1")),
            record(endpoint_down(1000, "t2")),
        ]);
        assert!(feed.append(&record(endpoint_recovered(2000, "t1"))));
        assert!(feed.append(&record(endpoint_recovered(4000, "t2"))));
        assert!(feed.append(&record(endpoint_recovered(500, "t2"))));
        assert_eq!(timestamps(&feed), [4000, 3000, 2000, 1000, 500]);
    }

    #[test]
    fn history_arriving_after_live_records_merges_without_duplicates() {
        let mut feed = IncidentFeed::default();
        feed.reset(Some("t1".into()));
        assert!(feed.append(&record(endpoint_recovered(3000, "t1"))));
        feed.set_history(vec![
            record(endpoint_recovered(3000, "t1")),
            record(endpoint_down(1000, "t1")),
        ]);
        assert_eq!(timestamps(&feed), [3000, 1000]);
        assert!(!feed.append(&record(endpoint_down(1000, "t1"))));
    }
}
