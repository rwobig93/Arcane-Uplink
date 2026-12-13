//! One hop explained: its live numbers, whether and why it is the likely cause of the current
//! incident, and the past incidents that blamed it.
//!
//! The reasoning is derived from measured data only; the wording of each [`Finding`] lives in
//! `crate::copy`.

use std::net::IpAddr;

use uplink_proto::reachability::{
    AnalysisCaveat, HopBlameRecord, HopRef, HopStat, IncidentAnalysis,
};

use super::incident_detail::has_analysis;
use super::incident_events::{EventKey, HopIdentity};
use super::path_layout::is_blamed;
use crate::features::reachability::client::Failure;
use crate::features::reachability::Loadable;
use crate::kit::pager::PagerState;

/// Past incidents shown per dialog page.
pub const PAGE_SIZE: usize = 8;
/// Loss at or above this is worth explaining.
const LOSS_NOTABLE_PCT: f64 = 5.0;
/// A round-trip time this much higher than the previous hop's is a jump.
const RTT_JUMP_MS: f64 = 30.0;
/// A hop is slower than when healthy at this multiple and at least [`RTT_HEALTHY_MARGIN_MS`] more.
const RTT_HEALTHY_FACTOR: f64 = 2.0;
const RTT_HEALTHY_MARGIN_MS: f64 = 10.0;

/// Which hop of which target a dialog shows; replies for any other are stale.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HopKey {
    pub target_id: String,
    pub ttl: u8,
    pub address: Option<IpAddr>,
}

impl HopKey {
    /// How the agent recognises this hop across incidents.
    pub fn identity(&self) -> HopIdentity {
        HopIdentity::of(
            &self.target_id,
            &HopRef {
                ttl: self.ttl,
                address: self.address,
                enrichment: None,
            },
        )
    }
}

/// The incident a target is in right now, with the hop it blames.
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveIncident {
    pub key: EventKey,
    pub cause: Option<HopRef>,
}

/// One line of reasoning about a hop.
#[derive(Debug, Clone, PartialEq)]
pub enum Finding {
    NoData,
    IsCause,
    NotCause,
    NoActiveIncident,
    SilentLaterHopsAnswer,
    SilentNothingAnswers,
    LossNotAtTarget { here_pct: f64, target_pct: f64 },
    LossReachesTarget { here_pct: f64, target_pct: f64 },
    LossAtTarget { loss_pct: f64 },
    RttJump { previous_ttl: u8, delta_ms: f64 },
    RttAboveHealthy { now_ms: f64, healthy_ms: f64 },
    SkippedAsRateLimited,
    Healthy,
}

pub struct HopVerdict;

impl HopVerdict {
    /// What the numbers say about `hop` on `path`. `cause` is the hop the target's current
    /// incident blames and `incident_active` whether the target is in an incident at all;
    /// `analysis` adds the healthy baseline and the hops the verdict skipped.
    pub fn assess(
        hop: &HopStat,
        path: &[HopStat],
        cause: Option<&HopRef>,
        incident_active: bool,
        analysis: Option<&IncidentAnalysis>,
    ) -> Vec<Finding> {
        if hop.sent == 0 {
            return vec![Finding::NoData];
        }
        let mut findings = vec![if is_blamed(cause, hop.ttl, hop.address) {
            Finding::IsCause
        } else if incident_active {
            Finding::NotCause
        } else {
            Finding::NoActiveIncident
        }];
        let explained = findings.len();
        let target = path.iter().max_by_key(|h| h.ttl);
        let is_target = target.is_some_and(|t| t.ttl == hop.ttl);

        if hop.received == 0 {
            let later_answers = path.iter().any(|h| h.ttl > hop.ttl && h.received > 0);
            findings.push(if later_answers {
                Finding::SilentLaterHopsAnswer
            } else {
                Finding::SilentNothingAnswers
            });
        } else {
            if hop.loss_pct >= LOSS_NOTABLE_PCT {
                findings.push(match target.filter(|_| !is_target) {
                    None => Finding::LossAtTarget {
                        loss_pct: hop.loss_pct,
                    },
                    Some(t) if t.loss_pct < LOSS_NOTABLE_PCT => Finding::LossNotAtTarget {
                        here_pct: hop.loss_pct,
                        target_pct: t.loss_pct,
                    },
                    Some(t) => Finding::LossReachesTarget {
                        here_pct: hop.loss_pct,
                        target_pct: t.loss_pct,
                    },
                });
            }
            findings.extend(Self::rtt_findings(hop, path, analysis));
        }
        if analysis.is_some_and(|a| {
            a.caveats.iter().any(|c| {
                matches!(c, AnalysisCaveat::RateLimitedHopsSkipped { ttls } if ttls.contains(&hop.ttl))
            })
        }) {
            findings.push(Finding::SkippedAsRateLimited);
        }
        if findings.len() == explained {
            findings.push(Finding::Healthy);
        }
        findings
    }

    fn rtt_findings(
        hop: &HopStat,
        path: &[HopStat],
        analysis: Option<&IncidentAnalysis>,
    ) -> Vec<Finding> {
        let mut findings = Vec::new();
        let Some(now_ms) = hop.rtt_avg_ms else {
            return findings;
        };
        let previous = path
            .iter()
            .filter(|h| h.ttl < hop.ttl && h.rtt_avg_ms.is_some())
            .max_by_key(|h| h.ttl);
        if let Some((previous_ttl, before)) = previous.and_then(|h| Some((h.ttl, h.rtt_avg_ms?))) {
            if now_ms - before >= RTT_JUMP_MS {
                findings.push(Finding::RttJump {
                    previous_ttl,
                    delta_ms: now_ms - before,
                });
            }
        }
        let healthy = analysis
            .and_then(|a| a.hops.iter().find(|h| h.ttl == hop.ttl))
            .and_then(|h| h.rtt_healthy_ms);
        if let Some(healthy_ms) = healthy {
            if now_ms >= healthy_ms * RTT_HEALTHY_FACTOR
                && now_ms - healthy_ms >= RTT_HEALTHY_MARGIN_MS
            {
                findings.push(Finding::RttAboveHealthy { now_ms, healthy_ms });
            }
        }
        findings
    }
}

/// State of the hop dialog.
#[derive(Debug)]
pub struct HopDetail {
    key: HopKey,
    stats: Option<HopStat>,
    path: Vec<HopStat>,
    incident: Option<ActiveIncident>,
    analysis: Loadable<Option<IncidentAnalysis>>,
    history: Loadable<Vec<HopBlameRecord>>,
    pager: PagerState,
}

impl HopDetail {
    /// Opens the dialog for `key` over the hops on screen, waiting for its history and, when
    /// the target is in an incident that records evidence, that evidence.
    pub fn new(key: HopKey, path: Vec<HopStat>, incident: Option<ActiveIncident>) -> Self {
        let stats = path
            .iter()
            .find(|h| h.ttl == key.ttl && h.address == key.address)
            .or_else(|| path.iter().find(|h| h.ttl == key.ttl))
            .cloned();
        let analysis = match &incident {
            Some(active) if has_analysis(active.key.kind) => Loadable::Loading,
            _ => Loadable::Idle,
        };
        Self {
            key,
            stats,
            path,
            incident,
            analysis,
            history: Loadable::Loading,
            pager: PagerState::new(PAGE_SIZE),
        }
    }

    /// Takes the target's incident into a dialog opened before it was known; returns whether
    /// its evidence is now to be requested.
    pub fn adopt_incident(&mut self, incident: ActiveIncident) -> bool {
        let wants = has_analysis(incident.key.kind);
        self.incident = Some(incident);
        if wants {
            self.analysis = Loadable::Loading;
        }
        wants
    }

    pub fn key(&self) -> &HopKey {
        &self.key
    }

    pub fn stats(&self) -> Option<&HopStat> {
        self.stats.as_ref()
    }

    pub fn incident(&self) -> Option<&ActiveIncident> {
        self.incident.as_ref()
    }

    pub fn analysis(&self) -> &Loadable<Option<IncidentAnalysis>> {
        &self.analysis
    }

    pub fn history(&self) -> &Loadable<Vec<HopBlameRecord>> {
        &self.history
    }

    pub fn pager(&self) -> &PagerState {
        &self.pager
    }

    /// The evidence of the active incident, when it was recorded.
    pub fn evidence(&self) -> Option<&IncidentAnalysis> {
        self.analysis.ready().and_then(Option::as_ref)
    }

    pub fn findings(&self) -> Vec<Finding> {
        let Some(stats) = &self.stats else {
            return vec![Finding::NoData];
        };
        HopVerdict::assess(
            stats,
            &self.path,
            self.incident.as_ref().and_then(|i| i.cause.as_ref()),
            self.incident.is_some(),
            self.evidence(),
        )
    }

    /// Takes the evidence reply for `key`; one for another hop is dropped.
    pub fn set_analysis(
        &mut self,
        key: &HopKey,
        result: Result<Option<IncidentAnalysis>, Failure>,
    ) {
        if &self.key == key {
            self.analysis = Loadable::from_result(result);
        }
    }

    /// Takes the blame history reply for `key`; one for another hop is dropped.
    pub fn set_history(&mut self, key: &HopKey, result: Result<Vec<HopBlameRecord>, Failure>) {
        if &self.key != key {
            return;
        }
        self.history = Loadable::from_result(result);
        self.pager.reset();
        self.pager
            .set_total(self.history.ready().map_or(0, Vec::len));
    }

    pub fn go_to_page(&mut self, page: usize) {
        self.pager.go_to(page);
    }

    /// The past incidents on the current page.
    pub fn page(&self) -> &[HopBlameRecord] {
        let (start, end) = self.pager.range();
        self.history
            .ready()
            .map_or(&[], |records| &records[start..end])
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use uplink_proto::reachability::{HopEvidence, HopRole, ReachabilityEventKind};

    use super::*;

    fn ip(last: u8) -> Option<IpAddr> {
        Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, last)))
    }

    fn stat(ttl: u8, answered: bool, loss: f64, rtt: Option<f64>) -> HopStat {
        HopStat {
            ttl,
            address: answered.then(|| ip(ttl)).flatten(),
            sent: 10,
            received: if answered { 10 } else { 0 },
            loss_pct: loss,
            rtt_min_ms: rtt,
            rtt_avg_ms: rtt,
            rtt_max_ms: rtt,
            jitter_ms: None,
            last_rtt_ms: rtt,
            enrichment: None,
        }
    }

    fn blamed(ttl: u8) -> HopRef {
        HopRef {
            ttl,
            address: ip(ttl),
            enrichment: None,
        }
    }

    fn assess(hop: u8, path: &[HopStat], cause: Option<&HopRef>) -> Vec<Finding> {
        let stat = path.iter().find(|h| h.ttl == hop).unwrap();
        HopVerdict::assess(stat, path, cause, cause.is_some(), None)
    }

    #[test]
    fn loss_that_reaches_the_target_makes_the_hop_the_cause() {
        let path = [
            stat(1, true, 0.0, Some(2.0)),
            stat(2, true, 40.0, Some(8.0)),
            stat(3, true, 40.0, Some(10.0)),
        ];
        let findings = assess(2, &path, Some(&blamed(2)));
        assert_eq!(findings[0], Finding::IsCause);
        assert!(findings.contains(&Finding::LossReachesTarget {
            here_pct: 40.0,
            target_pct: 40.0
        }));
    }

    #[test]
    fn loss_that_stops_before_the_target_is_rate_limiting_not_the_cause() {
        let path = [
            stat(1, true, 0.0, Some(2.0)),
            stat(2, true, 60.0, Some(8.0)),
            stat(3, true, 0.0, Some(10.0)),
        ];
        let findings = assess(2, &path, Some(&blamed(3)));
        assert_eq!(findings[0], Finding::NotCause);
        assert!(findings.contains(&Finding::LossNotAtTarget {
            here_pct: 60.0,
            target_pct: 0.0
        }));
    }

    #[test]
    fn a_clean_hop_upstream_of_the_cause_is_healthy() {
        let path = [
            stat(1, true, 0.0, Some(2.0)),
            stat(2, true, 50.0, Some(8.0)),
        ];
        assert_eq!(
            assess(1, &path, Some(&blamed(2))),
            vec![Finding::NotCause, Finding::Healthy]
        );
    }

    #[test]
    fn a_hop_with_no_probes_has_no_data() {
        let mut hop = stat(1, true, 0.0, None);
        hop.sent = 0;
        hop.received = 0;
        assert_eq!(assess(1, &[hop], None), vec![Finding::NoData]);
    }

    #[test]
    fn a_silent_hop_before_answering_hops_is_not_a_fault() {
        let path = [stat(1, false, 100.0, None), stat(2, true, 0.0, Some(9.0))];
        let findings = assess(1, &path, None);
        assert_eq!(
            findings,
            vec![Finding::NoActiveIncident, Finding::SilentLaterHopsAnswer]
        );
    }

    #[test]
    fn a_silent_hop_with_nothing_after_it_answering_says_so() {
        let path = [stat(1, true, 0.0, Some(2.0)), stat(2, false, 100.0, None)];
        assert!(assess(2, &path, None).contains(&Finding::SilentNothingAnswers));
    }

    #[test]
    fn the_target_reports_its_own_loss() {
        let path = [
            stat(1, true, 0.0, Some(2.0)),
            stat(2, true, 30.0, Some(9.0)),
        ];
        assert!(assess(2, &path, None).contains(&Finding::LossAtTarget { loss_pct: 30.0 }));
    }

    #[test]
    fn a_large_round_trip_jump_over_the_previous_hop_is_named() {
        let path = [
            stat(1, true, 0.0, Some(5.0)),
            stat(2, true, 0.0, Some(120.0)),
        ];
        assert!(assess(2, &path, None).contains(&Finding::RttJump {
            previous_ttl: 1,
            delta_ms: 115.0
        }));
    }

    #[test]
    fn evidence_supplies_the_healthy_baseline_and_the_skipped_hops() {
        let path = [stat(1, true, 0.0, Some(60.0))];
        let analysis = IncidentAnalysis {
            basis: uplink_proto::reachability::CauseBasis::LossOnset,
            cause: blamed(2),
            failed_runs: 3,
            streak_started_unix_ms: None,
            destination_loss_pct: None,
            persistence_ratio: None,
            hops: vec![HopEvidence {
                ttl: 1,
                address: ip(1),
                role: HopRole::Upstream,
                answered: true,
                sent: 10,
                received: 10,
                loss_pct: 0.0,
                rtt_avg_ms: Some(60.0),
                rtt_healthy_ms: Some(10.0),
            }],
            caveats: vec![AnalysisCaveat::RateLimitedHopsSkipped { ttls: vec![1] }],
        };
        let findings = HopVerdict::assess(&path[0], &path, None, false, Some(&analysis));
        assert!(findings.contains(&Finding::RttAboveHealthy {
            now_ms: 60.0,
            healthy_ms: 10.0
        }));
        assert!(findings.contains(&Finding::SkippedAsRateLimited));
    }

    fn open() -> HopDetail {
        let key = HopKey {
            target_id: "t".into(),
            ttl: 2,
            address: ip(2),
        };
        let path = vec![
            stat(1, true, 0.0, Some(2.0)),
            stat(2, true, 40.0, Some(8.0)),
        ];
        let incident = ActiveIncident {
            key: EventKey {
                kind: ReachabilityEventKind::EndpointDown,
                target_id: "t".into(),
                ts_unix_ms: 5,
            },
            cause: Some(blamed(2)),
        };
        HopDetail::new(key, path, Some(incident))
    }

    #[test]
    fn replies_for_another_hop_are_dropped() {
        let mut detail = open();
        let other = HopKey {
            ttl: 3,
            ..detail.key().clone()
        };
        detail.set_history(&other, Ok(Vec::new()));
        assert!(detail.history().is_loading());
        let own = detail.key().clone();
        detail.set_history(&own, Ok(Vec::new()));
        assert_eq!(detail.history(), &Loadable::Ready(Vec::new()));
        detail.set_analysis(&other, Ok(None));
        assert!(detail.analysis().is_loading());
    }

    #[test]
    fn an_incident_without_recorded_evidence_leaves_the_analysis_empty() {
        let mut detail = open();
        let key = detail.key().clone();
        detail.set_analysis(&key, Ok(None));
        assert!(detail.evidence().is_none());
        assert_eq!(detail.findings()[0], Finding::IsCause);
    }

    #[test]
    fn a_failed_history_is_kept_as_a_failure() {
        let mut detail = open();
        let key = detail.key().clone();
        detail.set_history(&key, Err(Failure::Denied));
        assert!(detail.history().problem().is_some());
    }
}
