//! Layout of one run's hops as a left-to-right path graph.
//!
//! Hops are grouped by `ttl` so equal-cost multi-path branches (several `HopStat`s sharing a
//! ttl) sit as parallel nodes at the same distance instead of a forced single chain. Each ttl
//! group is centred vertically so branch counts never overlap, and every node is connected to
//! every node of the adjacent group (a synthetic origin feeds ttl 1), so every edge has a
//! defined source and target across ECMP fan-out and fan-in.

use std::collections::BTreeMap;
use std::net::IpAddr;

use uplink_proto::reachability::{HopRef, HopStat};

use super::incident_events::PathChange;

pub const X_SPACING: f32 = 220.0;
pub const Y_SPACING: f32 = 110.0;
pub const ORIGIN_NODE_ID: &str = "origin";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HopSeverity {
    Unknown,
    Ok,
    Warning,
    Danger,
}

/// Loss-driven severity of one hop. A hop with no reply address is `Unknown`, never a
/// fabricated ok or danger.
pub fn hop_severity(hop: &HopStat) -> HopSeverity {
    if hop.address.is_none() {
        HopSeverity::Unknown
    } else if hop.loss_pct >= 50.0 {
        HopSeverity::Danger
    } else if hop.loss_pct > 0.0 {
        HopSeverity::Warning
    } else {
        HopSeverity::Ok
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HopDiff {
    Added,
    Removed,
    Changed,
    Unchanged,
}

impl HopDiff {
    pub fn label(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Removed => "removed",
            Self::Changed => "changed",
            Self::Unchanged => "unchanged",
        }
    }
}

fn diff_for(ttl: u8, address: Option<IpAddr>, change: Option<&PathChange>) -> Option<HopDiff> {
    let change = change?;
    let index = usize::from(ttl).checked_sub(1)?;
    let baseline = change.baseline.get(index).copied().flatten();
    let observed = change.observed.get(index).copied().flatten();
    // This node is not the observed hop the change diffed at this ttl.
    if observed != address {
        return None;
    }
    Some(match (baseline, observed) {
        (None, Some(_)) => HopDiff::Added,
        (Some(_), None) => HopDiff::Removed,
        (b, o) if b != o => HopDiff::Changed,
        _ => HopDiff::Unchanged,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct PathNode {
    pub id: String,
    /// 0 for the origin.
    pub ttl: u8,
    pub address: Option<IpAddr>,
    /// `None` for the origin.
    pub hop: Option<HopStat>,
    pub severity: HopSeverity,
    pub blamed: bool,
    pub diff: Option<HopDiff>,
    pub x: f32,
    pub y: f32,
}

impl PathNode {
    pub fn is_origin(&self) -> bool {
        self.id == ORIGIN_NODE_ID
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PathEdge {
    pub id: String,
    pub source: String,
    pub target: String,
    pub severity: HopSeverity,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct PathLayout {
    pub nodes: Vec<PathNode>,
    pub edges: Vec<PathEdge>,
}

impl PathLayout {
    pub fn node(&self, id: &str) -> Option<&PathNode> {
        self.nodes.iter().find(|n| n.id == id)
    }
}

/// Whether a node at `ttl` with `address` is the blamed hop: same ttl, and the same address
/// unless the blame names none.
pub fn is_blamed(blamed: Option<&HopRef>, ttl: u8, address: Option<IpAddr>) -> bool {
    blamed.is_some_and(|b| b.ttl == ttl && (b.address.is_none() || b.address == address))
}

pub fn compute_path_layout(
    hops: &[HopStat],
    blamed_hop: Option<&HopRef>,
    path_change: Option<&PathChange>,
) -> PathLayout {
    let mut groups: BTreeMap<u8, Vec<&HopStat>> = BTreeMap::new();
    for hop in hops {
        groups.entry(hop.ttl).or_default().push(hop);
    }

    let mut layout = PathLayout {
        nodes: vec![PathNode {
            id: ORIGIN_NODE_ID.to_owned(),
            ttl: 0,
            address: None,
            hop: None,
            severity: HopSeverity::Ok,
            blamed: false,
            diff: None,
            x: 0.0,
            y: 0.0,
        }],
        edges: Vec::new(),
    };
    let mut previous: Vec<usize> = vec![0];

    for (group_index, (ttl, group)) in groups.into_iter().enumerate() {
        let first = layout.nodes.len();
        let centre = (group.len() as f32 - 1.0) / 2.0;
        for (hop_index, hop) in group.into_iter().enumerate() {
            layout.nodes.push(PathNode {
                id: format!("{ttl}:{hop_index}"),
                ttl,
                address: hop.address,
                hop: Some(hop.clone()),
                severity: hop_severity(hop),
                blamed: is_blamed(blamed_hop, ttl, hop.address),
                diff: diff_for(ttl, hop.address, path_change),
                x: (group_index as f32 + 1.0) * X_SPACING,
                y: (hop_index as f32 - centre) * Y_SPACING,
            });
        }
        let current: Vec<usize> = (first..layout.nodes.len()).collect();
        for &source in &previous {
            for &target in &current {
                let (s, t) = (&layout.nodes[source], &layout.nodes[target]);
                layout.edges.push(PathEdge {
                    id: format!("{}->{}", s.id, t.id),
                    source: s.id.clone(),
                    target: t.id.clone(),
                    severity: t.severity,
                });
            }
        }
        previous = current;
    }
    layout
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::net::Ipv4Addr;

    use super::*;

    fn ip(a: u8, b: u8) -> Option<IpAddr> {
        Some(IpAddr::V4(Ipv4Addr::new(10, 0, a, b)))
    }

    fn hop(ttl: u8, address: Option<IpAddr>, loss_pct: f64) -> HopStat {
        HopStat {
            ttl,
            address,
            sent: 10,
            received: 10,
            loss_pct,
            rtt_min_ms: Some(1.0),
            rtt_avg_ms: Some(2.0),
            rtt_max_ms: Some(3.0),
            jitter_ms: Some(0.5),
            last_rtt_ms: Some(4.0),
            enrichment: None,
        }
    }

    /// 30 hops with ECMP branches (two parallel next-hops) at ttl 5 and 6.
    fn ecmp_fixture() -> Vec<HopStat> {
        let mut hops = Vec::new();
        for ttl in 1..=30u8 {
            hops.push(hop(ttl, ip(ttl, 1), 0.0));
            if ttl == 5 || ttl == 6 {
                hops.push(hop(ttl, ip(ttl, 2), 0.0));
            }
        }
        hops
    }

    fn change(baseline: Vec<Option<IpAddr>>, observed: Vec<Option<IpAddr>>) -> PathChange {
        PathChange {
            target_id: "t1".into(),
            baseline,
            observed,
            baseline_labels: Vec::new(),
            observed_labels: Vec::new(),
            ts_unix_ms: 0,
        }
    }

    #[test]
    fn severity_is_unknown_for_a_hop_with_no_reply() {
        assert_eq!(hop_severity(&hop(1, None, 0.0)), HopSeverity::Unknown);
    }

    #[test]
    fn severity_is_ok_for_a_fully_responding_hop() {
        assert_eq!(hop_severity(&hop(1, ip(0, 1), 0.0)), HopSeverity::Ok);
    }

    #[test]
    fn severity_is_warning_for_partial_loss() {
        assert_eq!(hop_severity(&hop(1, ip(0, 1), 20.0)), HopSeverity::Warning);
    }

    #[test]
    fn severity_is_danger_for_majority_loss() {
        assert_eq!(hop_severity(&hop(1, ip(0, 1), 80.0)), HopSeverity::Danger);
    }

    #[test]
    fn lays_out_30_hops_with_ecmp_branches_without_overlap_or_dangling_edges() {
        let layout = compute_path_layout(&ecmp_fixture(), None, None);
        // origin + 28 single-hop ttls + 2 ECMP ttls * 2 branches
        assert_eq!(layout.nodes.len(), 33);
        let positions: HashSet<_> = layout
            .nodes
            .iter()
            .map(|n| (n.x.to_bits(), n.y.to_bits()))
            .collect();
        assert_eq!(positions.len(), layout.nodes.len());
        let ids: HashSet<_> = layout.nodes.iter().map(|n| n.id.as_str()).collect();
        for edge in &layout.edges {
            assert!(ids.contains(edge.source.as_str()));
            assert!(ids.contains(edge.target.as_str()));
        }
    }

    #[test]
    fn renders_ecmp_branches_as_parallel_nodes_at_the_same_distance() {
        let layout = compute_path_layout(&ecmp_fixture(), None, None);
        let ttl5: Vec<_> = layout.nodes.iter().filter(|n| n.ttl == 5).collect();
        assert_eq!(ttl5.len(), 2);
        let xs: HashSet<_> = ttl5.iter().map(|n| n.x.to_bits()).collect();
        let ys: HashSet<_> = ttl5.iter().map(|n| n.y.to_bits()).collect();
        assert_eq!(xs.len(), 1, "same distance");
        assert_eq!(ys.len(), 2, "distinct branches");
    }

    #[test]
    fn connects_every_node_of_a_ttl_group_to_every_node_of_the_next() {
        let layout = compute_path_layout(
            &[
                hop(1, ip(0, 1), 0.0),
                hop(2, ip(0, 21), 0.0),
                hop(2, ip(0, 22), 0.0),
            ],
            None,
            None,
        );
        assert_eq!(layout.edges.iter().filter(|e| e.source == "1:0").count(), 2);
        assert!(layout
            .edges
            .iter()
            .any(|e| e.source == ORIGIN_NODE_ID && e.target == "1:0"));
    }

    #[test]
    fn highlights_the_blamed_hop_by_ttl_and_address() {
        let blamed = HopRef {
            ttl: 4,
            address: ip(4, 1),
            enrichment: None,
        };
        let layout = compute_path_layout(
            &[hop(3, ip(3, 1), 0.0), hop(4, ip(4, 1), 0.0)],
            Some(&blamed),
            None,
        );
        assert!(layout.nodes.iter().find(|n| n.ttl == 4).unwrap().blamed);
        assert!(!layout.nodes.iter().find(|n| n.ttl == 3).unwrap().blamed);
    }

    #[test]
    fn marks_a_changed_hop_from_the_engine_baseline_and_observed_arrays() {
        let layout = compute_path_layout(
            &[hop(1, ip(9, 9), 0.0)],
            None,
            Some(&change(vec![ip(1, 1)], vec![ip(9, 9)])),
        );
        assert_eq!(
            layout.nodes.iter().find(|n| n.ttl == 1).unwrap().diff,
            Some(HopDiff::Changed)
        );
    }

    #[test]
    fn marks_an_added_hop_when_the_baseline_had_none_at_that_ttl() {
        let layout = compute_path_layout(
            &[hop(1, ip(9, 9), 0.0)],
            None,
            Some(&change(vec![None], vec![ip(9, 9)])),
        );
        assert_eq!(
            layout.nodes.iter().find(|n| n.ttl == 1).unwrap().diff,
            Some(HopDiff::Added)
        );
    }

    #[test]
    fn marks_unchanged_when_baseline_and_observed_agree() {
        let layout = compute_path_layout(
            &[hop(1, ip(5, 5), 0.0)],
            None,
            Some(&change(vec![ip(5, 5)], vec![ip(5, 5)])),
        );
        assert_eq!(
            layout.nodes.iter().find(|n| n.ttl == 1).unwrap().diff,
            Some(HopDiff::Unchanged)
        );
    }
}
