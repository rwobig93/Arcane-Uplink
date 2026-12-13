//! Before/after comparison of a route change.
//!
//! [`RouteComparison::compare`] pairs the two routes TTL by TTL, like the
//! app's route history dialog, and then softens the verdict the same way the
//! reachability engine does when it decides a route changed: an address found
//! one TTL earlier or later on the other route is a shifted hop ("moved"), not
//! a new one. Load-balanced routes shift like that all the time, so a report
//! must not call it a change the engine itself ignored. A hop that answered on
//! one side only is reported as such and is not counted as a change either.

use super::diagram::{DiagramNode, NodeState};
use super::narrative::millis;

/// One hop of one route.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RouteHop {
    /// `None` when the hop did not answer.
    pub address: Option<String>,
    /// "AS64500 Example", when the hop was enriched.
    pub operator: Option<String>,
    /// ISO 3166-1 alpha-2 country code, when known.
    pub country: Option<String>,
    pub rtt_avg_ms: Option<f64>,
}

impl RouteHop {
    /// Operator, else address, else "no reply".
    pub fn label(&self) -> String {
        self.operator
            .clone()
            .or_else(|| self.address.clone())
            .unwrap_or_else(|| "no reply".to_string())
    }

    /// "AS64500 Example (192.0.2.1)", the address alone, or "no reply".
    pub fn describe(&self) -> String {
        match (&self.operator, &self.address) {
            (Some(operator), Some(address)) => format!("{operator} ({address})"),
            (Some(operator), None) => operator.clone(),
            (None, Some(address)) => address.clone(),
            (None, None) => "no reply".to_string(),
        }
    }

    /// The round-trip time as text, "-" when unknown.
    pub fn rtt_text(&self) -> String {
        self.rtt_avg_ms.map_or_else(|| "-".to_string(), millis)
    }
}

/// How one TTL differs between the routes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RouteChangeKind {
    Same,
    /// The address sits one TTL earlier or later on the other route.
    Moved,
    Changed,
    /// Only the new route reaches this TTL.
    Added,
    /// Only the old route reached this TTL.
    Removed,
    /// One side did not answer here, so nothing can be compared.
    Unanswered,
}

impl RouteChangeKind {
    pub fn label(self) -> &'static str {
        match self {
            RouteChangeKind::Same => "same",
            RouteChangeKind::Moved => "moved",
            RouteChangeKind::Changed => "changed",
            RouteChangeKind::Added => "added",
            RouteChangeKind::Removed => "removed",
            RouteChangeKind::Unanswered => "no reply",
        }
    }

    /// Whether this row counts as a real difference between the routes.
    pub fn is_change(self) -> bool {
        matches!(
            self,
            RouteChangeKind::Changed | RouteChangeKind::Added | RouteChangeKind::Removed
        )
    }
}

/// One TTL across both routes.
#[derive(Debug, Clone, PartialEq)]
pub struct RouteRow {
    pub ttl: u8,
    pub before: Option<RouteHop>,
    pub after: Option<RouteHop>,
    pub change: RouteChangeKind,
}

/// The change at a glance.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RouteSummary {
    pub before_hops: usize,
    pub after_hops: usize,
    /// Lowest TTL that really differs, `None` when hops only moved.
    pub first_differing_ttl: Option<u8>,
    pub changed_count: usize,
    /// Distinct operators in route order.
    pub operators_before: Vec<String>,
    pub operators_after: Vec<String>,
    /// Distinct countries in route order.
    pub countries_before: Vec<String>,
    pub countries_after: Vec<String>,
    /// Only set when both routes carry country data.
    pub countries_changed: bool,
}

/// Which route of a comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RouteSide {
    Before,
    After,
}

/// Both routes of a route change, paired hop by hop.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RouteComparison {
    pub before: Vec<RouteHop>,
    pub after: Vec<RouteHop>,
    pub rows: Vec<RouteRow>,
    pub summary: RouteSummary,
}

impl RouteComparison {
    /// Compares two routes, each indexed by TTL - 1.
    pub fn compare(before: Vec<RouteHop>, after: Vec<RouteHop>) -> Self {
        let len = before.len().max(after.len());
        let rows: Vec<RouteRow> = (0..len)
            .map(|index| {
                let old = before.get(index);
                let new = after.get(index);
                RouteRow {
                    ttl: u8::try_from(index + 1).unwrap_or(u8::MAX),
                    change: classify(&before, &after, index),
                    before: old.cloned(),
                    after: new.cloned(),
                }
            })
            .collect();
        let countries_before = distinct(before.iter().filter_map(|hop| hop.country.as_deref()));
        let countries_after = distinct(after.iter().filter_map(|hop| hop.country.as_deref()));
        let countries_changed = !countries_before.is_empty()
            && !countries_after.is_empty()
            && sorted(&countries_before) != sorted(&countries_after);
        let summary = RouteSummary {
            before_hops: before.len(),
            after_hops: after.len(),
            first_differing_ttl: rows
                .iter()
                .find(|row| row.change.is_change())
                .map(|row| row.ttl),
            changed_count: rows.iter().filter(|row| row.change.is_change()).count(),
            operators_before: distinct(before.iter().filter_map(|hop| hop.operator.as_deref())),
            operators_after: distinct(after.iter().filter_map(|hop| hop.operator.as_deref())),
            countries_before,
            countries_after,
            countries_changed,
        };
        Self {
            before,
            after,
            rows,
            summary,
        }
    }

    /// One route as diagram nodes; hops that really differ are marked changed
    /// in both colour and text.
    pub fn diagram_nodes(&self, side: RouteSide) -> Vec<DiagramNode> {
        self.rows
            .iter()
            .filter_map(|row| {
                let hop = match side {
                    RouteSide::Before => row.before.as_ref()?,
                    RouteSide::After => row.after.as_ref()?,
                };
                let changed = row.change.is_change();
                let operator = hop.operator.clone().unwrap_or_else(|| {
                    if hop.address.is_some() {
                        String::new()
                    } else {
                        "no reply".to_string()
                    }
                });
                let state = if changed {
                    NodeState::Changed
                } else if hop.address.is_none() {
                    NodeState::Silent
                } else {
                    NodeState::Replied
                };
                Some(DiagramNode {
                    ttl: row.ttl,
                    operator: match (changed, operator.is_empty()) {
                        (true, true) => "Changed".to_string(),
                        (true, false) => format!("Changed: {operator}"),
                        (false, _) => operator,
                    },
                    address: hop.address.clone(),
                    state,
                })
            })
            .collect()
    }

    /// Plain sentences on what changed and why it matters.
    pub fn context(&self) -> Vec<String> {
        let summary = &self.summary;
        let mut lines = Vec::new();
        let length = if summary.before_hops == summary.after_hops {
            format!("The route still has {} hops", summary.after_hops)
        } else {
            format!(
                "The route now has {} hops instead of {}",
                summary.after_hops, summary.before_hops
            )
        };
        match summary.first_differing_ttl {
            Some(ttl) => {
                let row = self.rows.iter().find(|row| row.ttl == ttl);
                let side = |hop: Option<&RouteHop>| {
                    hop.map_or_else(|| "none".to_string(), RouteHop::describe)
                };
                let (from, to) = row.map_or_else(
                    || ("none".to_string(), "none".to_string()),
                    |row| (side(row.before.as_ref()), side(row.after.as_ref())),
                );
                lines.push(format!(
                    "{length}; the first difference is at hop {ttl} ({from} -> {to})."
                ));
            }
            None if self
                .rows
                .iter()
                .any(|row| row.change == RouteChangeKind::Moved) =>
            {
                lines.push(format!(
                    "{length}; no hop changed beyond a one-hop shift, which is normal on load-balanced routes."
                ));
            }
            None => lines.push(format!("{length}; no answering hop changed its address.")),
        }
        if summary.changed_count > 1 {
            lines.push(format!(
                "{} hops differ between the two routes.",
                summary.changed_count
            ));
        }
        if summary.before_hops.abs_diff(summary.after_hops) > 1 {
            lines.push(
                "The hop count changed by more than one, so traffic most likely crosses a different part of the network now."
                    .to_string(),
            );
        }
        if !summary.operators_before.is_empty()
            && !summary.operators_after.is_empty()
            && sorted(&summary.operators_before) != sorted(&summary.operators_after)
        {
            lines.push(format!(
                "Networks before: {}. Networks after: {}.",
                summary.operators_before.join(", "),
                summary.operators_after.join(", ")
            ));
        }
        if summary.countries_changed {
            lines.push(format!(
                "The countries on the route changed from {} to {}.",
                summary.countries_before.join(", "),
                summary.countries_after.join(", ")
            ));
        }
        lines
    }
}

/// The verdict for one TTL.
fn classify(before: &[RouteHop], after: &[RouteHop], index: usize) -> RouteChangeKind {
    let address = |hops: &[RouteHop], index: usize| -> Option<String> {
        hops.get(index).and_then(|hop| hop.address.clone())
    };
    // Mirrors the engine's tolerance: the same address one TTL either side.
    let near = |hops: &[RouteHop], wanted: &str| {
        [index.checked_sub(1), Some(index), index.checked_add(1)]
            .into_iter()
            .flatten()
            .any(|at| address(hops, at).as_deref() == Some(wanted))
    };
    match (before.get(index), after.get(index)) {
        (Some(old), Some(new)) => match (&old.address, &new.address) {
            (old, new) if old == new => RouteChangeKind::Same,
            (Some(_), None) | (None, Some(_)) => RouteChangeKind::Unanswered,
            (_, Some(new)) if near(before, new) => RouteChangeKind::Moved,
            _ => RouteChangeKind::Changed,
        },
        (Some(old), None) => match &old.address {
            None => RouteChangeKind::Unanswered,
            Some(old) if near(after, old) => RouteChangeKind::Moved,
            Some(_) => RouteChangeKind::Removed,
        },
        (None, Some(new)) => match &new.address {
            None => RouteChangeKind::Unanswered,
            Some(new) if near(before, new) => RouteChangeKind::Moved,
            Some(_) => RouteChangeKind::Added,
        },
        (None, None) => RouteChangeKind::Same,
    }
}

/// Distinct values in first-seen order.
fn distinct<'a>(values: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for value in values {
        if !seen.iter().any(|known| known == value) {
            seen.push(value.to_string());
        }
    }
    seen
}

fn sorted(values: &[String]) -> Vec<&String> {
    let mut sorted: Vec<&String> = values.iter().collect();
    sorted.sort();
    sorted
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hop(last: u8) -> RouteHop {
        RouteHop {
            address: Some(format!("10.0.0.{last}")),
            ..RouteHop::default()
        }
    }

    fn silent() -> RouteHop {
        RouteHop::default()
    }

    fn route(lasts: &[u8]) -> Vec<RouteHop> {
        lasts.iter().map(|last| hop(*last)).collect()
    }

    fn changes(comparison: &RouteComparison) -> Vec<RouteChangeKind> {
        comparison.rows.iter().map(|row| row.change).collect()
    }

    use RouteChangeKind::*;

    #[test]
    fn the_first_differing_ttl_and_both_lengths_are_reported() {
        let comparison = RouteComparison::compare(route(&[1, 2, 3]), route(&[1, 9, 8, 7]));
        assert_eq!(comparison.summary.before_hops, 3);
        assert_eq!(comparison.summary.after_hops, 4);
        assert_eq!(comparison.summary.first_differing_ttl, Some(2));
        assert_eq!(changes(&comparison), [Same, Changed, Changed, Added]);
        assert_eq!(comparison.summary.changed_count, 3);
    }

    #[test]
    fn an_identical_route_has_no_difference() {
        let comparison = RouteComparison::compare(route(&[1, 2]), route(&[1, 2]));
        assert_eq!(comparison.summary.first_differing_ttl, None);
        assert_eq!(changes(&comparison), [Same, Same]);
        assert!(comparison.context()[0].contains("no answering hop changed"));
    }

    #[test]
    fn a_one_ttl_shift_is_a_move_not_a_change() {
        // One extra hop in front: everything after it shifts by one TTL.
        let comparison = RouteComparison::compare(route(&[1, 2, 3, 4]), route(&[1, 9, 2, 3, 4]));
        assert_eq!(changes(&comparison), [Same, Changed, Moved, Moved, Moved]);
        assert_eq!(comparison.summary.changed_count, 1);
        assert_eq!(comparison.summary.first_differing_ttl, Some(2));
        // A swap of two neighbours is only a shift.
        let swapped = RouteComparison::compare(route(&[1, 2, 3]), route(&[1, 3, 2]));
        assert_eq!(changes(&swapped), [Same, Moved, Moved]);
        assert_eq!(swapped.summary.first_differing_ttl, None);
        assert!(swapped.context()[0].contains("one-hop shift"));
    }

    #[test]
    fn silent_hops_are_not_changes() {
        let comparison = RouteComparison::compare(
            vec![hop(1), silent(), hop(3)],
            vec![hop(1), silent(), silent()],
        );
        assert_eq!(changes(&comparison), [Same, Same, Unanswered]);
        assert_eq!(comparison.summary.first_differing_ttl, None);
        let shorter = RouteComparison::compare(vec![hop(1), silent()], vec![hop(1)]);
        assert_eq!(changes(&shorter), [Same, Unanswered]);
    }

    #[test]
    fn unequal_lengths_leave_the_shorter_side_empty() {
        let comparison = RouteComparison::compare(route(&[1, 2]), route(&[1]));
        assert_eq!(changes(&comparison), [Same, Removed]);
        assert!(comparison.rows[1].before.is_some() && comparison.rows[1].after.is_none());
        let longer = RouteComparison::compare(route(&[1, 2]), route(&[1, 2, 3, 4]));
        assert_eq!(changes(&longer), [Same, Same, Added, Added]);
        assert!(longer
            .context()
            .iter()
            .any(|line| line.contains("more than one")));
    }

    #[test]
    fn legacy_rows_without_labels_compare_by_address_only() {
        let comparison = RouteComparison::compare(route(&[1, 2]), route(&[1, 3]));
        assert!(comparison.summary.operators_before.is_empty());
        assert!(!comparison.summary.countries_changed);
        let context = comparison.context();
        assert_eq!(
            context,
            ["The route still has 2 hops; the first difference is at hop 2 (10.0.0.2 -> 10.0.0.3)."]
        );
        let nodes = comparison.diagram_nodes(RouteSide::After);
        assert_eq!(nodes[1].operator, "Changed");
        assert_eq!(nodes[1].address.as_deref(), Some("10.0.0.3"));
    }

    #[test]
    fn operators_and_countries_are_compared_when_labelled() {
        let labelled = |last: u8, operator: &str, country: &str| RouteHop {
            operator: Some(operator.into()),
            country: Some(country.into()),
            rtt_avg_ms: Some(f64::from(last)),
            ..hop(last)
        };
        let comparison = RouteComparison::compare(
            vec![
                labelled(1, "AS1 Home", "US"),
                labelled(2, "AS2 Transit", "US"),
            ],
            vec![
                labelled(1, "AS1 Home", "US"),
                labelled(5, "AS5 Other", "DE"),
            ],
        );
        assert_eq!(
            comparison.summary.operators_after,
            ["AS1 Home", "AS5 Other"]
        );
        assert!(comparison.summary.countries_changed);
        let context = comparison.context().join(" ");
        assert!(context.contains("(AS2 Transit (10.0.0.2) -> AS5 Other (10.0.0.5))"));
        assert!(context.contains("Networks after: AS1 Home, AS5 Other."));
        assert!(context.contains("from US to US, DE"));
        let nodes = comparison.diagram_nodes(RouteSide::Before);
        assert_eq!(nodes[1].state, NodeState::Changed);
        assert_eq!(nodes[1].operator, "Changed: AS2 Transit");
        assert_eq!(nodes[0].state, NodeState::Replied);
        assert_eq!(
            comparison.rows[1].after.as_ref().unwrap().rtt_text(),
            "5.0 ms"
        );
    }

    #[test]
    fn the_comparison_is_deterministic() {
        let build = || RouteComparison::compare(route(&[1, 2, 3]), route(&[1, 4, 3, 5]));
        assert_eq!(build(), build());
        assert_eq!(build().context(), build().context());
    }
}
