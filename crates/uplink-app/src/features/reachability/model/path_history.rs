//! Route change history of one target: the recorded `PathChanged` events, newest first, and
//! the hop-by-hop pairing of the previous and new path the dialog lists.

use std::collections::HashSet;
use std::net::IpAddr;

use uplink_core::reports::{RouteComparison, RouteHop};
use uplink_proto::reachability::{HopLabel, ReachabilityEventRecord};

use super::incident_events::PathChange;
use crate::features::reachability::client::Failure;
use crate::features::reachability::Loadable;
use crate::kit::pager::PagerState;

/// Route changes shown per dialog page.
pub const PAGE_SIZE: usize = 10;

/// One side of a hop row: the address seen at a TTL and what was known about it then.
#[derive(Debug, Clone, PartialEq)]
pub struct HopEntry {
    pub address: Option<IpAddr>,
    pub label: Option<HopLabel>,
}

/// The previous and new path at one TTL. A side is `None` when its path was shorter.
#[derive(Debug, Clone, PartialEq)]
pub struct HopPair {
    pub ttl: u8,
    pub before: Option<HopEntry>,
    pub after: Option<HopEntry>,
    pub differs: bool,
}

/// How a route change altered the path, for one-line summaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PathSummary {
    pub before_hops: usize,
    pub after_hops: usize,
    /// Lowest TTL whose address differs, `None` when the paths match hop for hop.
    pub first_differing_ttl: Option<u8>,
}

fn entry(
    addresses: &[Option<IpAddr>],
    labels: &[Option<HopLabel>],
    index: usize,
) -> Option<HopEntry> {
    let address = *addresses.get(index)?;
    Some(HopEntry {
        address,
        label: labels.get(index).cloned().flatten(),
    })
}

/// One recorded path as core route hops, labels reduced to the operator and country.
fn route(addresses: &[Option<IpAddr>], labels: &[Option<HopLabel>]) -> Vec<RouteHop> {
    addresses
        .iter()
        .enumerate()
        .map(|(index, address)| {
            let label = labels.get(index).and_then(Option::as_ref);
            let operator = label
                .map(|label| {
                    let mut words = Vec::new();
                    if let Some(asn) = label.asn {
                        words.push(format!("AS{asn}"));
                    }
                    words.extend(label.as_name.clone());
                    words.join(" ")
                })
                .filter(|operator| !operator.is_empty());
            RouteHop {
                address: address.map(|address| address.to_string()),
                operator,
                country: label.and_then(|label| label.country.clone()),
                rtt_avg_ms: None,
            }
        })
        .collect()
}

impl PathChange {
    /// The core comparison, so the dialog and the incident report agree on what
    /// counts as a route change.
    fn comparison(&self) -> RouteComparison {
        RouteComparison::compare(
            route(&self.baseline, &self.baseline_labels),
            route(&self.observed, &self.observed_labels),
        )
    }

    /// One row per TTL across the longer of the two paths. `differs` follows the
    /// core verdict; the per-hop entries still carry every address for display.
    pub fn pairs(&self) -> Vec<HopPair> {
        self.comparison()
            .rows
            .iter()
            .map(|row| {
                let index = usize::from(row.ttl) - 1;
                HopPair {
                    ttl: row.ttl,
                    differs: row.change.is_change(),
                    before: entry(&self.baseline, &self.baseline_labels, index),
                    after: entry(&self.observed, &self.observed_labels, index),
                }
            })
            .collect()
    }

    pub fn summary(&self) -> PathSummary {
        let summary = self.comparison().summary;
        PathSummary {
            before_hops: summary.before_hops,
            after_hops: summary.after_hops,
            first_differing_ttl: summary.first_differing_ttl,
        }
    }
}

/// The `PathChanged` events of `target_id` in `records`, newest first.
pub fn from_records(records: &[ReachabilityEventRecord], target_id: &str) -> Vec<PathChange> {
    let mut changes: Vec<PathChange> = records
        .iter()
        .filter(|r| r.event.target_id() == target_id)
        .filter_map(|r| PathChange::from_event(&r.event))
        .collect();
    changes.sort_by_key(|c| std::cmp::Reverse(c.ts_unix_ms));
    changes
}

/// State of the route history dialog.
#[derive(Debug)]
pub struct PathHistory {
    open: bool,
    target_id: Option<String>,
    changes: Loadable<Vec<PathChange>>,
    pager: PagerState,
    /// Timestamps of the expanded entries; every entry starts collapsed.
    expanded: HashSet<i64>,
}

impl Default for PathHistory {
    fn default() -> Self {
        Self {
            open: false,
            target_id: None,
            changes: Loadable::Idle,
            pager: PagerState::new(PAGE_SIZE),
            expanded: HashSet::new(),
        }
    }
}

impl PathHistory {
    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn changes(&self) -> &Loadable<Vec<PathChange>> {
        &self.changes
    }

    pub fn pager(&self) -> &PagerState {
        &self.pager
    }

    /// Opens the dialog for `target_id` and waits for its records.
    pub fn open(&mut self, target_id: String) {
        self.open = true;
        self.target_id = Some(target_id);
        self.changes = Loadable::Loading;
        self.pager.reset();
        self.pager.set_total(0);
        self.expanded.clear();
    }

    pub fn is_expanded(&self, ts_unix_ms: i64) -> bool {
        self.expanded.contains(&ts_unix_ms)
    }

    pub fn toggle(&mut self, ts_unix_ms: i64) {
        if !self.expanded.remove(&ts_unix_ms) {
            self.expanded.insert(ts_unix_ms);
        }
    }

    pub fn close(&mut self) {
        *self = Self::default();
    }

    /// Takes a reply for `target_id`; one for a target the dialog no longer shows is dropped.
    pub fn set_result(
        &mut self,
        target_id: &str,
        result: Result<Vec<ReachabilityEventRecord>, Failure>,
    ) {
        if !self.open || self.target_id.as_deref() != Some(target_id) {
            return;
        }
        self.changes =
            Loadable::from_result(result.map(|records| from_records(&records, target_id)));
        let total = self.changes.ready().map_or(0, Vec::len);
        self.pager.reset();
        self.pager.set_total(total);
        self.expanded.clear();
    }

    pub fn go_to_page(&mut self, page: usize) {
        self.pager.go_to(page);
    }

    /// The changes on the current page.
    pub fn page(&self) -> &[PathChange] {
        let (start, end) = self.pager.range();
        self.changes
            .ready()
            .map_or(&[], |changes| &changes[start..end])
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use uplink_proto::reachability::ReachabilityEvent;

    use super::*;

    fn ip(last: u8) -> Option<IpAddr> {
        Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, last)))
    }

    fn changed(target: &str, ts: i64, before: &[u8], after: &[u8]) -> ReachabilityEventRecord {
        ReachabilityEventRecord {
            event: ReachabilityEvent::PathChanged {
                target_id: target.into(),
                baseline: before.iter().map(|b| ip(*b)).collect(),
                observed: after.iter().map(|b| ip(*b)).collect(),
                baseline_labels: Vec::new(),
                observed_labels: Vec::new(),
                ts_unix_ms: ts,
            },
            summary: String::new(),
        }
    }

    fn recovered(target: &str, ts: i64) -> ReachabilityEventRecord {
        ReachabilityEventRecord {
            event: ReachabilityEvent::EndpointRecovered {
                target_id: target.into(),
                down_for_ms: 1,
                ts_unix_ms: ts,
            },
            summary: String::new(),
        }
    }

    fn label(rdns: Option<&str>, asn: Option<u32>) -> Option<HopLabel> {
        Some(HopLabel {
            rdns: rdns.map(Into::into),
            asn,
            ..HopLabel::default()
        })
    }

    #[test]
    fn keeps_only_path_changes_of_the_target_newest_first() {
        let records = [
            changed("t1", 1000, &[1], &[2]),
            recovered("t1", 5000),
            changed("t2", 9000, &[1], &[3]),
            changed("t1", 3000, &[2], &[4]),
        ];
        let stamps: Vec<_> = from_records(&records, "t1")
            .iter()
            .map(|c| c.ts_unix_ms)
            .collect();
        assert_eq!(stamps, [3000, 1000]);
    }

    #[test]
    fn summary_reports_the_first_differing_ttl_and_both_lengths() {
        let record = changed("t1", 1, &[1, 2, 3], &[1, 9, 8, 7]);
        let change = PathChange::from_event(&record.event).unwrap();
        assert_eq!(
            change.summary(),
            PathSummary {
                before_hops: 3,
                after_hops: 4,
                first_differing_ttl: Some(2),
            }
        );
    }

    #[test]
    fn an_identical_path_has_no_differing_ttl() {
        let record = changed("t1", 1, &[1, 2], &[1, 2]);
        let change = PathChange::from_event(&record.event).unwrap();
        assert_eq!(change.summary().first_differing_ttl, None);
    }

    #[test]
    fn unequal_lengths_leave_the_shorter_side_empty_and_count_as_differing() {
        let record = changed("t1", 1, &[1, 2], &[1]);
        let pairs = PathChange::from_event(&record.event).unwrap().pairs();
        assert_eq!(pairs.len(), 2);
        assert!(!pairs[0].differs);
        assert!(pairs[1].before.is_some() && pairs[1].after.is_none());
        assert!(pairs[1].differs);
    }

    #[test]
    fn silent_hops_on_both_sides_do_not_differ() {
        let change = PathChange {
            target_id: "t1".into(),
            baseline: vec![ip(1), None],
            observed: vec![ip(1), None],
            baseline_labels: Vec::new(),
            observed_labels: Vec::new(),
            ts_unix_ms: 1,
        };
        assert!(change.pairs().iter().all(|p| !p.differs));
        assert_eq!(change.summary().first_differing_ttl, None);
    }

    #[test]
    fn a_one_ttl_shift_and_a_silent_versus_answered_hop_are_not_route_changes() {
        let shifted = PathChange::from_event(&changed("t1", 1, &[1, 2, 3], &[1, 3, 2]).event)
            .unwrap();
        assert!(shifted.pairs().iter().all(|p| !p.differs));
        assert_eq!(shifted.summary().first_differing_ttl, None);
        let silent = PathChange {
            target_id: "t1".into(),
            baseline: vec![ip(1), ip(2)],
            observed: vec![ip(1), None],
            baseline_labels: Vec::new(),
            observed_labels: Vec::new(),
            ts_unix_ms: 1,
        };
        assert!(silent.pairs().iter().all(|p| !p.differs));
    }

    #[test]
    fn labels_line_up_with_their_ttl_and_legacy_rows_have_none() {
        let change = PathChange {
            target_id: "t1".into(),
            baseline: vec![ip(1), ip(2)],
            observed: vec![ip(1), ip(3)],
            baseline_labels: vec![None, label(Some("old.example"), None)],
            observed_labels: vec![label(None, Some(64500))],
            ts_unix_ms: 1,
        };
        let pairs = change.pairs();
        assert_eq!(pairs[0].before.as_ref().unwrap().label, None);
        assert_eq!(
            pairs[0].after.as_ref().unwrap().label,
            label(None, Some(64500))
        );
        assert_eq!(
            pairs[1].before.as_ref().unwrap().label,
            label(Some("old.example"), None)
        );
        assert_eq!(
            pairs[1].after.as_ref().unwrap().label,
            None,
            "a label vector shorter than the path leaves later hops unlabelled"
        );
    }

    #[test]
    fn a_reply_for_another_target_is_ignored() {
        let mut history = PathHistory::default();
        history.open("t1".into());
        history.set_result("t2", Ok(vec![changed("t2", 1, &[1], &[2])]));
        assert!(history.changes().is_loading());
        history.set_result("t1", Ok(vec![changed("t1", 1, &[1], &[2])]));
        assert_eq!(history.page().len(), 1);
    }

    #[test]
    fn entries_start_collapsed_and_toggle() {
        let mut history = PathHistory::default();
        history.open("t1".into());
        assert!(!history.is_expanded(5));
        history.toggle(5);
        assert!(history.is_expanded(5));
        history.toggle(5);
        assert!(!history.is_expanded(5));
    }

    #[test]
    fn expansion_resets_on_open_close_and_new_result() {
        let mut history = PathHistory::default();
        history.open("t1".into());
        history.toggle(5);
        history.set_result("t1", Ok(vec![changed("t1", 5, &[1], &[2])]));
        assert!(!history.is_expanded(5));
        history.toggle(5);
        history.open("t1".into());
        assert!(!history.is_expanded(5));
        history.toggle(5);
        history.close();
        assert!(!history.is_expanded(5));
    }

    #[test]
    fn expansion_survives_paging() {
        let mut history = PathHistory::default();
        history.open("t1".into());
        let records: Vec<_> = (0..PAGE_SIZE as i64 + 3)
            .map(|i| changed("t1", i, &[1], &[2]))
            .collect();
        history.set_result("t1", Ok(records));
        history.toggle(1);
        history.go_to_page(1);
        history.go_to_page(0);
        assert!(history.is_expanded(1));
    }

    #[test]
    fn pages_hold_the_page_size_newest_first() {
        let mut history = PathHistory::default();
        history.open("t1".into());
        let records: Vec<_> = (0..PAGE_SIZE as i64 + 3)
            .map(|i| changed("t1", i, &[1], &[2]))
            .collect();
        history.set_result("t1", Ok(records));
        assert_eq!(history.page().len(), PAGE_SIZE);
        assert_eq!(history.page()[0].ts_unix_ms, PAGE_SIZE as i64 + 2);
        history.go_to_page(1);
        assert_eq!(history.page().len(), 3);
    }
}
