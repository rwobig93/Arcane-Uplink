//! [`HopPathAnalyzer`]: the [`PathAnalyzer`] implementation.
//!
//! Per target it keeps rolling per-hop statistics, a baseline path, the
//! current failure streak and a pending route-change candidate, and turns
//! every ingested [`ProbeRun`] into raw [`ReachabilityEvent`]s:
//!
//! - **Drop localisation** - when the destination stops answering, loss
//!   begins at the hop after the highest TTL that still answered in any failed
//!   traced run of the streak. Silent intermediate hops followed by answering
//!   hops are ignored: that is ICMP rate limiting or control-plane
//!   deprioritisation on transit routers, not a forwarding failure.
//! - **Persistence** - `EndpointDown`/`HopFailure` fire only after
//!   `ProbeThresholds::consecutive_failures` consecutive failed runs;
//!   `PathChanged` only after the same number of consecutive divergent runs.
//! - **ECMP tolerance** - an observed hop matches the baseline if its address
//!   was seen at the same TTL or one TTL either side (unequal-length ECMP
//!   branches); up to [`AnalyzerConfig::ecmp_tolerance`] of compared hops may
//!   still differ, and such runs are merged into the baseline as additional
//!   branches.
//! - **Silent hops, reachable destination** - every intermediate hop silent
//!   while the destination answers is reported once as
//!   `HopsSilentDestinationReachable` (usually a firewall dropping inbound
//!   ICMP time-exceeded) and never as a path failure or path change.
//!
//! [`incident_summary`] renders events as "the problem starts at hop N (ASN, org)".

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::IpAddr;

use uplink_proto::query::UnixMs;
use uplink_proto::reachability::{
    HopEnrichment, HopLabel, HopRef, HopStat, PingSummary, ProbeFailureKind, ProbeRun,
    ReachabilityEvent, Target, TargetState,
};

use super::path::PathAnalyzer;

/// Tuning for [`HopPathAnalyzer`]. Persistence thresholds come from each
/// target's `ProbeThresholds`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnalyzerConfig {
    /// Runs kept per hop for rolling statistics and per failure streak.
    pub window: usize,
    /// Fraction (0..1) of compared hops allowed to differ from the baseline
    /// before a run counts as a route change.
    pub ecmp_tolerance: f64,
    /// Healthy traced runs merged into the first baseline before path changes
    /// are evaluated.
    pub baseline_runs: u32,
    /// A hop is the loss onset only if the loss persisting from it to the
    /// destination is at least this share of the destination's loss.
    pub loss_persistence_ratio: f64,
    /// Minimum silent intermediate hops for the "hops silent, destination
    /// reachable" pattern.
    pub min_silent_hops: usize,
}

impl Default for AnalyzerConfig {
    fn default() -> Self {
        Self {
            window: 10,
            ecmp_tolerance: 0.25,
            baseline_runs: 3,
            loss_persistence_ratio: 0.5,
            min_silent_hops: 2,
        }
    }
}

/// Where an outage begins.
#[derive(Debug, Clone, PartialEq)]
pub struct DropLocation {
    /// First TTL past the last answering hop.
    pub ttl: u8,
    /// The last hop that still answered, if any did.
    pub last_responsive: Option<HopRef>,
}

/// Whether a run reached its destination: any ping reply, or a trace reply
/// from the destination address.
pub fn destination_reached(
    ping: &PingSummary,
    hops: &[HopStat],
    destination: Option<IpAddr>,
) -> bool {
    ping.received > 0
        || destination.is_some_and(|dest| {
            hops.iter()
                .any(|hop| responded(hop) && hop.address == Some(dest))
        })
}

/// Localises an outage from the traces of consecutive failed runs (oldest
/// first). `None` when no trace ran; TTL 1 when nothing answered at all.
pub fn localise_outage<'a>(
    traces: impl IntoIterator<Item = &'a [HopStat]>,
) -> Option<DropLocation> {
    let mut traced = false;
    let mut last: Option<&HopStat> = None;
    for hops in traces {
        if hops.is_empty() {
            continue;
        }
        traced = true;
        for hop in hops.iter().filter(|hop| responded(hop)) {
            if last.is_none_or(|best| hop.ttl >= best.ttl) {
                last = Some(hop);
            }
        }
    }
    if !traced {
        return None;
    }
    Some(match last {
        None => DropLocation {
            ttl: 1,
            last_responsive: None,
        },
        Some(hop) => DropLocation {
            ttl: hop.ttl.saturating_add(1),
            last_responsive: Some(hop_ref(hop)),
        },
    })
}

/// TTL where packet loss that persists to the destination begins. Hops whose
/// own loss is not carried by every later hop (rate limiting) are skipped;
/// falls back to the destination hop when only the destination loses.
pub fn localise_loss_onset(
    hops: &[HopStat],
    destination_loss_pct: f64,
    destination: Option<IpAddr>,
    persistence_ratio: f64,
) -> Option<u8> {
    if destination_loss_pct <= 0.0 {
        return None;
    }
    let dest_ttl = destination_ttl(hops, destination);
    let floor = destination_loss_pct * persistence_ratio;
    let mut suffix_min = destination_loss_pct;
    let mut onset = None;
    for hop in hops
        .iter()
        .rev()
        .filter(|hop| responded(hop) && dest_ttl.is_none_or(|dest| hop.ttl < dest))
    {
        suffix_min = suffix_min.min(hop.loss_pct);
        if suffix_min < floor {
            break;
        }
        onset = Some(hop.ttl);
    }
    onset.or(dest_ttl)
}

/// Every intermediate hop silent while the destination answers.
pub fn hops_silent_destination_reachable(run: &ProbeRun, min_silent_hops: usize) -> bool {
    if !run.destination_reached || run.hops.is_empty() {
        return false;
    }
    let dest_ttl = destination_ttl(&run.hops, run.resolved_address);
    let intermediate: Vec<&HopStat> = run
        .hops
        .iter()
        .filter(|hop| dest_ttl.is_none_or(|dest| hop.ttl < dest))
        .filter(|hop| hop.address.is_none() || hop.address != run.resolved_address)
        .collect();
    intermediate.len() >= min_silent_hops.max(1) && intermediate.iter().all(|hop| !responded(hop))
}

/// "hop 5 (AS7922, Comcast)", falling back to rDNS, then the address.
pub fn describe_hop(hop: &HopRef) -> String {
    let mut parts = Vec::new();
    if let Some(enrichment) = &hop.enrichment {
        if let Some(asn) = enrichment.asn {
            parts.push(format!("AS{asn}"));
        }
        if let Some(name) = &enrichment.as_name {
            parts.push(name.clone());
        }
        if parts.is_empty() {
            if let Some(rdns) = &enrichment.rdns {
                parts.push(rdns.clone());
            }
        }
    }
    if parts.is_empty() {
        parts.push(
            hop.address
                .map_or_else(|| "no reply".to_string(), |address| address.to_string()),
        );
    }
    format!("hop {} ({})", hop.ttl, parts.join(", "))
}

/// One-line incident summary that refers to the target by its id; see
/// [`incident_summary_named`].
pub fn incident_summary(event: &ReachabilityEvent) -> String {
    incident_summary_named(event, event.target_id())
}

/// One-line incident summary that refers to the target as `name`.
pub fn incident_summary_named(event: &ReachabilityEvent, name: &str) -> String {
    match event {
        ReachabilityEvent::EndpointDown {
            consecutive_failures,
            blamed_hop,
            ..
        } => {
            let location = blamed_hop.as_ref().map_or_else(
                || "the failing hop is unknown".to_string(),
                |hop| format!("the problem starts at {}", describe_hop(hop)),
            );
            format!("{name} did not respond for {consecutive_failures} checks in a row; {location}")
        }
        ReachabilityEvent::EndpointRecovered { down_for_ms, .. } => {
            format!("{name} responded again after {} seconds", down_for_ms / 1_000)
        }
        ReachabilityEvent::HighLatency {
            rtt_ms,
            threshold_ms,
            ..
        } => format!(
            "{name} took {rtt_ms:.1} ms to respond, above the limit of {threshold_ms:.1} ms"
        ),
        ReachabilityEvent::PacketLoss {
            loss_pct,
            threshold_pct,
            from_hop,
            ..
        } => {
            let summary = format!(
                "{name} lost {loss_pct:.1}% of packets, above the limit of {threshold_pct:.1}%"
            );
            match from_hop {
                Some(hop) => format!("{summary}; the problem starts at {}", describe_hop(hop)),
                None => summary,
            }
        }
        ReachabilityEvent::PathChanged {
            baseline, observed, ..
        } => {
            let first_change = baseline
                .iter()
                .zip(observed)
                .position(|(before, after)| before.is_some() && after.is_some() && before != after)
                .map_or(String::new(), |index| format!(", first at hop {}", index + 1));
            format!(
                "{name} now takes a different route ({} -> {} hops{first_change})",
                baseline.len(),
                observed.len()
            )
        }
        ReachabilityEvent::HopFailure {
            hop,
            consecutive_failures,
            ..
        } => format!(
            "{name}: the problem starts at {} ({consecutive_failures} checks in a row failed)",
            describe_hop(hop)
        ),
        ReachabilityEvent::HopsSilentDestinationReachable { .. } => format!(
            "{name} is reachable, but every hop on the way is silent. A firewall is probably dropping the replies"
        ),
    }
}

fn responded(hop: &HopStat) -> bool {
    hop.received > 0
}

fn hop_ref(hop: &HopStat) -> HopRef {
    HopRef {
        ttl: hop.ttl,
        address: hop.address,
        enrichment: hop.enrichment.clone(),
    }
}

/// TTL of the destination's first trace reply.
fn destination_ttl(hops: &[HopStat], destination: Option<IpAddr>) -> Option<u8> {
    let dest = destination?;
    hops.iter()
        .filter(|hop| responded(hop) && hop.address == Some(dest))
        .map(|hop| hop.ttl)
        .min()
}

/// Per-TTL responder of one trace, index 0 = TTL 1.
fn observed_path(hops: &[HopStat]) -> Vec<Option<IpAddr>> {
    let max = hops.iter().map(|hop| hop.ttl).max().unwrap_or(0);
    (1..=max)
        .map(|ttl| {
            hops.iter()
                .find(|hop| hop.ttl == ttl && responded(hop))
                .and_then(|hop| hop.address)
        })
        .collect()
}

/// The label for one hop address: the enrichment of the triggering run, with
/// any field it lacks (a missed reverse lookup, say) filled from the first
/// earlier enrichment of the same address. `None` when nothing was ever known.
fn label_for(
    address: IpAddr,
    current: Option<&HopEnrichment>,
    earlier: [&HashMap<IpAddr, HopEnrichment>; 2],
) -> Option<HopLabel> {
    let mut label = current.map(HopLabel::from);
    for known in earlier.into_iter().filter_map(|map| map.get(&address)) {
        let known = HopLabel::from(known);
        let label = label.get_or_insert_with(HopLabel::default);
        label.rdns = label.rdns.take().or(known.rdns);
        label.asn = label.asn.or(known.asn);
        label.as_name = label.as_name.take().or(known.as_name);
        label.country = label.country.take().or(known.country);
    }
    label
}

/// Rolling window of one TTL's per-run statistics.
#[derive(Debug, Clone, Default)]
struct HopWindow {
    samples: VecDeque<HopStat>,
}

impl HopWindow {
    fn push(&mut self, hop: &HopStat, capacity: usize) {
        while self.samples.len() >= capacity {
            self.samples.pop_front();
        }
        self.samples.push_back(hop.clone());
    }

    fn aggregate(&self, ttl: u8) -> HopStat {
        let sent: u32 = self.samples.iter().map(|hop| hop.sent).sum();
        let received: u32 = self.samples.iter().map(|hop| hop.received).sum();
        let loss_pct = if sent == 0 {
            0.0
        } else {
            f64::from(sent - received.min(sent)) * 100.0 / f64::from(sent)
        };
        let answered: Vec<&HopStat> = self.samples.iter().filter(|hop| responded(hop)).collect();
        let rtt_min_ms = answered
            .iter()
            .filter_map(|hop| hop.rtt_min_ms)
            .reduce(f64::min);
        let rtt_max_ms = answered
            .iter()
            .filter_map(|hop| hop.rtt_max_ms)
            .reduce(f64::max);
        let weighted: Vec<(f64, u32)> = answered
            .iter()
            .filter_map(|hop| hop.rtt_avg_ms.map(|avg| (avg, hop.received)))
            .collect();
        let weight: u32 = weighted.iter().map(|(_, count)| count).sum();
        let rtt_avg_ms = (weight > 0).then(|| {
            weighted
                .iter()
                .map(|(avg, count)| avg * f64::from(*count))
                .sum::<f64>()
                / f64::from(weight)
        });
        let averages: Vec<f64> = weighted.iter().map(|(avg, _)| *avg).collect();
        let jitter_ms = (averages.len() >= 2).then(|| {
            averages
                .windows(2)
                .map(|pair| (pair[1] - pair[0]).abs())
                .sum::<f64>()
                / (averages.len() - 1) as f64
        });
        let latest = self.samples.iter().rev().find(|hop| hop.address.is_some());
        HopStat {
            ttl,
            address: latest.and_then(|hop| hop.address),
            sent,
            received,
            loss_pct,
            rtt_min_ms,
            rtt_avg_ms,
            rtt_max_ms,
            jitter_ms,
            // Newest answered sample in the window, so the "Last" column
            // tracks the most recent reply rather than the window average.
            last_rtt_ms: self.samples.iter().rev().find_map(|hop| hop.last_rtt_ms),
            enrichment: latest.and_then(|hop| hop.enrichment.clone()),
        }
    }
}

/// The "normal" hop set of a target: every address seen per TTL (ECMP
/// branches included) with counts.
#[derive(Debug, Clone, Default)]
struct Baseline {
    hops: BTreeMap<u8, BTreeMap<IpAddr, u32>>,
    enrichment: HashMap<IpAddr, HopEnrichment>,
    destination_ttl: Option<u8>,
    runs: u32,
}

impl Baseline {
    fn learn(&mut self, hops: &[HopStat], destination: Option<IpAddr>) {
        for hop in hops.iter().filter(|hop| responded(hop)) {
            let Some(address) = hop.address else {
                continue;
            };
            *self
                .hops
                .entry(hop.ttl)
                .or_default()
                .entry(address)
                .or_default() += 1;
            if let Some(enrichment) = &hop.enrichment {
                self.enrichment.insert(address, enrichment.clone());
            }
        }
        if let Some(ttl) = destination_ttl(hops, destination) {
            self.destination_ttl = Some(ttl);
        }
        self.runs = self.runs.saturating_add(1);
    }

    fn matches(&self, ttl: u8, address: IpAddr) -> bool {
        [ttl.checked_sub(1), Some(ttl), ttl.checked_add(1)]
            .into_iter()
            .flatten()
            .any(|candidate| {
                self.hops
                    .get(&candidate)
                    .is_some_and(|seen| seen.contains_key(&address))
            })
    }

    fn diverges(&self, hops: &[HopStat], destination: Option<IpAddr>, tolerance: f64) -> bool {
        if let (Some(base), Some(observed)) =
            (self.destination_ttl, destination_ttl(hops, destination))
        {
            if base.abs_diff(observed) > 1 {
                return true;
            }
        }
        let compared: Vec<(u8, IpAddr)> = hops
            .iter()
            .filter(|hop| responded(hop))
            .filter_map(|hop| hop.address.map(|address| (hop.ttl, address)))
            .filter(|(_, address)| Some(*address) != destination)
            .collect();
        if compared.is_empty() {
            return false;
        }
        let unmatched = compared
            .iter()
            .filter(|(ttl, address)| !self.matches(*ttl, *address))
            .count();
        unmatched as f64 / compared.len() as f64 > tolerance
    }

    /// Most frequently seen address at `ttl`.
    fn primary(&self, ttl: u8) -> Option<IpAddr> {
        self.hops
            .get(&ttl)?
            .iter()
            .max_by_key(|(_, count)| **count)
            .map(|(address, _)| *address)
    }

    fn hop_ref(&self, ttl: u8) -> HopRef {
        let address = self.primary(ttl);
        HopRef {
            ttl,
            address,
            enrichment: address.and_then(|address| self.enrichment.get(&address).cloned()),
        }
    }

    fn representative(&self) -> Vec<Option<IpAddr>> {
        let max = self.hops.keys().copied().max().unwrap_or(0);
        (1..=max).map(|ttl| self.primary(ttl)).collect()
    }
}

#[derive(Debug, Clone, Default)]
struct TargetAnalysis {
    runs: u32,
    failure_threshold: u32,
    destination: Option<IpAddr>,
    consecutive_failures: u32,
    down_since: Option<UnixMs>,
    down_reported: bool,
    streak_traces: VecDeque<Vec<HopStat>>,
    reported_hop_failure: Option<u8>,
    degraded: bool,
    silent_hops_reported: bool,
    rolling: BTreeMap<u8, HopWindow>,
    baseline: Baseline,
    candidate: Baseline,
}

impl TargetAnalysis {
    fn ingest(
        &mut self,
        config: &AnalyzerConfig,
        target: &Target,
        run: &ProbeRun,
    ) -> Vec<ReachabilityEvent> {
        let mut events = Vec::new();
        let local_problem = run.failure.as_ref().is_some_and(|failure| {
            matches!(
                failure.kind,
                ProbeFailureKind::PermissionDenied | ProbeFailureKind::UnsupportedProtocol
            )
        });
        if local_problem {
            // A local capability problem says nothing about the path.
            return events;
        }
        self.runs = self.runs.saturating_add(1);
        self.failure_threshold = target.thresholds.consecutive_failures.max(1);
        if run.resolved_address.is_some() {
            self.destination = run.resolved_address;
        }
        let capacity = config.window.max(1);
        for hop in &run.hops {
            self.rolling.entry(hop.ttl).or_default().push(hop, capacity);
        }
        if run.destination_reached {
            self.on_success(config, target, run, &mut events);
        } else {
            self.on_failure(config, target, run, &mut events);
        }
        events
    }

    fn on_failure(
        &mut self,
        config: &AnalyzerConfig,
        target: &Target,
        run: &ProbeRun,
        events: &mut Vec<ReachabilityEvent>,
    ) {
        if self.consecutive_failures == 0 {
            self.down_since = Some(run.started_unix_ms);
            self.streak_traces.clear();
            self.reported_hop_failure = None;
        }
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        self.degraded = false;
        self.candidate = Baseline::default();
        if !run.hops.is_empty() {
            while self.streak_traces.len() >= config.window.max(1) {
                self.streak_traces.pop_front();
            }
            self.streak_traces.push_back(run.hops.clone());
        }
        if self.consecutive_failures < self.failure_threshold {
            return;
        }
        let blamed = localise_outage(self.streak_traces.iter().map(Vec::as_slice))
            .map(|location| self.blame(&location));
        if !self.down_reported {
            self.down_reported = true;
            events.push(ReachabilityEvent::EndpointDown {
                target_id: target.id.clone(),
                consecutive_failures: self.consecutive_failures,
                blamed_hop: blamed.clone(),
                ts_unix_ms: run.finished_unix_ms,
            });
        }
        if let Some(hop) = blamed {
            if !self.is_destination_hop(&hop) && self.reported_hop_failure != Some(hop.ttl) {
                self.reported_hop_failure = Some(hop.ttl);
                events.push(ReachabilityEvent::HopFailure {
                    target_id: target.id.clone(),
                    hop,
                    consecutive_failures: self.consecutive_failures,
                    ts_unix_ms: run.finished_unix_ms,
                });
            }
        }
    }

    fn on_success(
        &mut self,
        config: &AnalyzerConfig,
        target: &Target,
        run: &ProbeRun,
        events: &mut Vec<ReachabilityEvent>,
    ) {
        if self.down_reported {
            let down_for_ms = self
                .down_since
                .map_or(0, |since| run.started_unix_ms.saturating_sub(since));
            events.push(ReachabilityEvent::EndpointRecovered {
                target_id: target.id.clone(),
                down_for_ms: u64::try_from(down_for_ms).unwrap_or(0),
                ts_unix_ms: run.finished_unix_ms,
            });
        }
        self.consecutive_failures = 0;
        self.down_since = None;
        self.down_reported = false;
        self.streak_traces.clear();
        self.reported_hop_failure = None;

        let mut degraded = false;
        if let (Some(threshold), Some(rtt)) = (target.thresholds.latency_ms, run.ping.rtt_avg_ms) {
            if rtt > threshold {
                degraded = true;
                events.push(ReachabilityEvent::HighLatency {
                    target_id: target.id.clone(),
                    rtt_ms: rtt,
                    threshold_ms: threshold,
                    ts_unix_ms: run.finished_unix_ms,
                });
            }
        }
        if let Some(threshold) = target.thresholds.loss_pct {
            let loss = run.ping.loss_pct;
            if loss > 0.0 && loss >= threshold {
                degraded = true;
                let from_hop = localise_loss_onset(
                    &run.hops,
                    loss,
                    run.resolved_address,
                    config.loss_persistence_ratio,
                )
                .and_then(|ttl| run.hops.iter().find(|hop| hop.ttl == ttl))
                .map(hop_ref);
                events.push(ReachabilityEvent::PacketLoss {
                    target_id: target.id.clone(),
                    loss_pct: loss,
                    threshold_pct: threshold,
                    from_hop,
                    ts_unix_ms: run.finished_unix_ms,
                });
            }
        }
        self.degraded = degraded;

        if run.hops.is_empty() {
            return;
        }
        if hops_silent_destination_reachable(run, config.min_silent_hops) {
            if !self.silent_hops_reported {
                self.silent_hops_reported = true;
                events.push(ReachabilityEvent::HopsSilentDestinationReachable {
                    target_id: target.id.clone(),
                    ts_unix_ms: run.finished_unix_ms,
                });
            }
            return;
        }
        self.silent_hops_reported = false;
        self.track_path(config, target, run, events);
    }

    fn track_path(
        &mut self,
        config: &AnalyzerConfig,
        target: &Target,
        run: &ProbeRun,
        events: &mut Vec<ReachabilityEvent>,
    ) {
        let destination = run.resolved_address;
        let baseline_runs = config.baseline_runs.max(1);
        if self.baseline.runs < baseline_runs {
            self.baseline.learn(&run.hops, destination);
            return;
        }
        if !self
            .baseline
            .diverges(&run.hops, destination, config.ecmp_tolerance)
        {
            self.candidate = Baseline::default();
            self.baseline.learn(&run.hops, destination);
            return;
        }
        self.candidate.learn(&run.hops, destination);
        if self.candidate.runs < self.failure_threshold {
            return;
        }
        let baseline = self.baseline.representative();
        let observed = observed_path(&run.hops);
        let baseline_labels = baseline
            .iter()
            .map(|address| {
                let address = (*address)?;
                label_for(
                    address,
                    None,
                    [&self.baseline.enrichment, &self.candidate.enrichment],
                )
            })
            .collect();
        let observed_labels = observed
            .iter()
            .enumerate()
            .map(|(index, address)| {
                let address = (*address)?;
                let ttl = u8::try_from(index + 1).ok()?;
                let current = run
                    .hops
                    .iter()
                    .find(|hop| hop.ttl == ttl && responded(hop))
                    .and_then(|hop| hop.enrichment.as_ref());
                label_for(
                    address,
                    current,
                    [&self.candidate.enrichment, &self.baseline.enrichment],
                )
            })
            .collect();
        events.push(ReachabilityEvent::PathChanged {
            target_id: target.id.clone(),
            baseline,
            observed,
            baseline_labels,
            observed_labels,
            ts_unix_ms: run.finished_unix_ms,
        });
        let mut replacement = std::mem::take(&mut self.candidate);
        replacement.runs = replacement.runs.max(baseline_runs);
        self.baseline = replacement;
    }

    /// Names the blamed TTL from the baseline (a silent hop has no address in
    /// the failing run itself).
    fn blame(&self, location: &DropLocation) -> HopRef {
        let known = self.baseline.hop_ref(location.ttl);
        if known.address.is_some() {
            return known;
        }
        HopRef {
            ttl: location.ttl,
            address: None,
            enrichment: None,
        }
    }

    fn is_destination_hop(&self, hop: &HopRef) -> bool {
        (hop.address.is_some() && hop.address == self.destination)
            || self.baseline.destination_ttl == Some(hop.ttl)
    }

    fn state(&self) -> TargetState {
        if self.runs == 0 {
            TargetState::Unknown
        } else if self.consecutive_failures >= self.failure_threshold.max(1) {
            TargetState::Down
        } else if self.consecutive_failures > 0 || self.degraded {
            TargetState::Degraded
        } else {
            TargetState::Up
        }
    }
}

/// Stateful [`PathAnalyzer`] over every configured target.
#[derive(Debug, Clone, Default)]
pub struct HopPathAnalyzer {
    config: AnalyzerConfig,
    targets: HashMap<String, TargetAnalysis>,
}

impl HopPathAnalyzer {
    pub fn new(config: AnalyzerConfig) -> Self {
        Self {
            config,
            targets: HashMap::new(),
        }
    }

    pub fn config(&self) -> &AnalyzerConfig {
        &self.config
    }

    /// Rolling per-hop statistics over the last [`AnalyzerConfig::window`]
    /// traced runs, by TTL.
    pub fn rolling_hops(&self, target_id: &str) -> Vec<HopStat> {
        self.targets.get(target_id).map_or_else(Vec::new, |state| {
            state
                .rolling
                .iter()
                .map(|(ttl, window)| window.aggregate(*ttl))
                .collect()
        })
    }

    /// Most common responder per TTL of the baseline path (index 0 = TTL 1).
    pub fn baseline_path(&self, target_id: &str) -> Vec<Option<IpAddr>> {
        self.targets
            .get(target_id)
            .map_or_else(Vec::new, |state| state.baseline.representative())
    }
}

impl PathAnalyzer for HopPathAnalyzer {
    fn ingest(&mut self, target: &Target, run: &ProbeRun) -> Vec<ReachabilityEvent> {
        let config = self.config;
        self.targets
            .entry(target.id.clone())
            .or_default()
            .ingest(&config, target, run)
    }

    fn state(&self, target_id: &str) -> TargetState {
        self.targets
            .get(target_id)
            .map_or(TargetState::Unknown, TargetAnalysis::state)
    }

    fn consecutive_failures(&self, target_id: &str) -> u32 {
        self.targets
            .get(target_id)
            .map_or(0, |state| state.consecutive_failures)
    }

    fn forget(&mut self, target_id: &str) {
        self.targets.remove(target_id);
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use uplink_proto::reachability::{ProbeMode, ProbeProtocol};

    use super::*;

    fn ip(last: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(10, 0, last, 1))
    }

    fn hop(ttl: u8, address: Option<IpAddr>, received: u32) -> HopStat {
        HopStat {
            ttl,
            address,
            sent: 3,
            received,
            loss_pct: f64::from(3 - received) * 100.0 / 3.0,
            rtt_min_ms: (received > 0).then_some(1.0),
            rtt_avg_ms: (received > 0).then_some(f64::from(ttl)),
            rtt_max_ms: (received > 0).then_some(2.0),
            jitter_ms: None,
            last_rtt_ms: (received > 0).then_some(f64::from(ttl)),
            enrichment: None,
        }
    }

    /// The rolling window must carry the newest *answered* sample's discrete
    /// RTT, not recompute one from the window's averages.
    #[test]
    fn rolling_aggregate_reports_the_newest_last_rtt() {
        let mut window = HopWindow::default();
        for last in [Some(5.0), Some(9.0)] {
            window.push(
                &HopStat {
                    last_rtt_ms: last,
                    ..hop(2, Some(ip(2)), 3)
                },
                4,
            );
        }
        // A fully-lost newer sample has no RTT of its own to report.
        window.push(
            &HopStat {
                last_rtt_ms: None,
                ..hop(2, Some(ip(2)), 0)
            },
            4,
        );
        assert_eq!(window.aggregate(2).last_rtt_ms, Some(9.0));
    }

    fn run(hops: Vec<HopStat>, ping_received: u32) -> ProbeRun {
        let destination = Some(ip(9));
        let ping = PingSummary {
            sent: 10,
            received: ping_received,
            loss_pct: f64::from(10 - ping_received) * 10.0,
            rtt_avg_ms: (ping_received > 0).then_some(20.0),
            ..PingSummary::default()
        };
        ProbeRun {
            target_id: "t".into(),
            started_unix_ms: 0,
            finished_unix_ms: 1,
            resolved_address: destination,
            protocol: ProbeProtocol::Icmp,
            mode: ProbeMode::Degraded,
            destination_reached: destination_reached(&ping, &hops, destination),
            ping,
            hops,
            failure: None,
        }
    }

    #[test]
    fn outage_localisation_skips_rate_limited_hops() {
        let first = [
            hop(1, Some(ip(1)), 3),
            hop(2, None, 0),
            hop(3, Some(ip(3)), 1),
        ];
        let second = [
            hop(1, Some(ip(1)), 3),
            hop(2, Some(ip(2)), 3),
            hop(3, None, 0),
        ];
        let location = localise_outage([&first[..], &second[..]]).unwrap();
        assert_eq!(location.ttl, 4);
        assert_eq!(location.last_responsive.unwrap().address, Some(ip(3)));
        assert_eq!(
            localise_outage([&[hop(1, None, 0)][..]]).unwrap().ttl,
            1,
            "nothing answering blames hop 1"
        );
        assert_eq!(localise_outage(std::iter::empty()), None);
    }

    #[test]
    fn loss_onset_requires_persistence_to_destination() {
        let mut lossy = hop(2, Some(ip(2)), 1);
        lossy.loss_pct = 66.0;
        let mut dest = hop(4, Some(ip(9)), 3);
        dest.loss_pct = 30.0;
        let hops = [
            hop(1, Some(ip(1)), 3),
            lossy.clone(),
            hop(3, Some(ip(3)), 3),
            dest.clone(),
        ];
        assert_eq!(localise_loss_onset(&hops, 30.0, Some(ip(9)), 0.5), Some(4));
        let mut persistent = hop(3, Some(ip(3)), 2);
        persistent.loss_pct = 33.0;
        let hops = [hop(1, Some(ip(1)), 3), lossy, persistent, dest];
        assert_eq!(localise_loss_onset(&hops, 30.0, Some(ip(9)), 0.5), Some(2));
        assert_eq!(localise_loss_onset(&hops, 0.0, Some(ip(9)), 0.5), None);
    }

    #[test]
    fn silent_intermediate_hops_with_reachable_destination() {
        let silent = run(
            vec![hop(1, None, 0), hop(2, None, 0), hop(3, Some(ip(9)), 3)],
            10,
        );
        assert!(hops_silent_destination_reachable(&silent, 2));
        let one_answers = run(
            vec![
                hop(1, Some(ip(1)), 3),
                hop(2, None, 0),
                hop(3, Some(ip(9)), 3),
            ],
            10,
        );
        assert!(!hops_silent_destination_reachable(&one_answers, 2));
        let unreachable = run(vec![hop(1, None, 0), hop(2, None, 0)], 0);
        assert!(!hops_silent_destination_reachable(&unreachable, 2));
    }

    #[test]
    fn rolling_hops_aggregate_the_window() {
        let mut analyzer = HopPathAnalyzer::new(AnalyzerConfig {
            window: 2,
            ..AnalyzerConfig::default()
        });
        let target = Target::new("t", "10.0.9.1");
        for received in [0, 3, 3] {
            analyzer.ingest(&target, &run(vec![hop(1, Some(ip(1)), received)], 10));
        }
        let rolling = analyzer.rolling_hops("t");
        assert_eq!(rolling.len(), 1);
        assert_eq!((rolling[0].sent, rolling[0].received), (6, 6));
        assert_eq!(rolling[0].jitter_ms, Some(0.0));
        assert_eq!(analyzer.state("t"), TargetState::Up);
        analyzer.forget("t");
        assert_eq!(analyzer.state("t"), TargetState::Unknown);
    }

    fn named(hop: HopStat, rdns: Option<&str>, asn: Option<u32>) -> HopStat {
        HopStat {
            enrichment: Some(HopEnrichment {
                rdns: rdns.map(str::to_string),
                asn,
                as_name: asn.map(|n| format!("AS-{n}")),
                country: asn.map(|_| "NL".to_string()),
                lat: Some(1.0),
                ..HopEnrichment::default()
            }),
            ..hop
        }
    }

    /// Baseline path, observed path, baseline labels and observed labels.
    type PathChangeParts = (
        Vec<Option<IpAddr>>,
        Vec<Option<IpAddr>>,
        Vec<Option<HopLabel>>,
        Vec<Option<HopLabel>>,
    );

    /// Feeds three baseline runs and then divergent runs until a path change
    /// is emitted, returning that event's paths and labels.
    fn path_change_labels(baseline: &[HopStat], divergent: &[Vec<HopStat>]) -> PathChangeParts {
        let mut analyzer = HopPathAnalyzer::default();
        let target = Target::new("t", "10.0.9.1");
        for _ in 0..3 {
            analyzer.ingest(&target, &run(baseline.to_vec(), 10));
        }
        for hops in divergent {
            for event in analyzer.ingest(&target, &run(hops.clone(), 10)) {
                if let ReachabilityEvent::PathChanged {
                    baseline,
                    observed,
                    baseline_labels,
                    observed_labels,
                    ..
                } = event
                {
                    return (baseline, observed, baseline_labels, observed_labels);
                }
            }
        }
        panic!("no path change emitted");
    }

    fn route_b(enriched: bool) -> Vec<HopStat> {
        let b2 = hop(2, Some(ip(22)), 3);
        let b3 = hop(3, Some(ip(23)), 3);
        let dest = hop(4, Some(ip(9)), 3);
        if enriched {
            vec![
                hop(1, Some(ip(1)), 3),
                named(b2, Some("b2.example"), Some(222)),
                named(b3, None, None),
                dest,
            ]
        } else {
            vec![hop(1, Some(ip(1)), 3), b2, b3, dest]
        }
    }

    #[test]
    fn path_change_labels_align_with_both_paths() {
        let baseline = vec![
            named(hop(1, Some(ip(1)), 3), Some("gw.example"), Some(111)),
            hop(2, None, 0),
            named(hop(3, Some(ip(3)), 3), Some("a3.example"), Some(333)),
            hop(4, Some(ip(9)), 3),
        ];
        let divergent = vec![route_b(true); 3];
        let (before, after, before_labels, after_labels) =
            path_change_labels(&baseline, &divergent);
        assert_eq!(before.len(), before_labels.len());
        assert_eq!(after.len(), after_labels.len());
        assert_eq!(before_labels[0].as_ref().unwrap().asn, Some(111));
        assert_eq!(
            before_labels[0].as_ref().unwrap().rdns.as_deref(),
            Some("gw.example")
        );
        assert_eq!(before_labels[1], None, "silent hop has no label");
        assert_eq!(before_labels[2].as_ref().unwrap().asn, Some(333));
        assert_eq!(
            after_labels[0].as_ref().and_then(|l| l.asn),
            Some(111),
            "a shared hop without enrichment in the run reuses the baseline's"
        );
        let b2 = after_labels[1].as_ref().unwrap();
        assert_eq!(b2.rdns.as_deref(), Some("b2.example"));
        assert_eq!(b2.as_name.as_deref(), Some("AS-222"));
        assert_eq!(b2.country.as_deref(), Some("NL"));
    }

    #[test]
    fn path_change_labels_fall_back_to_earlier_enrichment() {
        let baseline = vec![
            hop(1, Some(ip(1)), 3),
            named(hop(2, Some(ip(2)), 3), Some("a2.example"), Some(222)),
            hop(3, Some(ip(3)), 3),
            hop(4, Some(ip(9)), 3),
        ];
        // The first divergent run is enriched; the triggering run is not.
        let divergent = vec![route_b(true), route_b(true), route_b(false)];
        let (_, after, _, after_labels) = path_change_labels(&baseline, &divergent);
        assert_eq!(after_labels.len(), after.len());
        assert_eq!(
            after_labels[1].as_ref().and_then(|l| l.rdns.as_deref()),
            Some("b2.example"),
            "a run without enrichment reuses the candidate window"
        );
    }

    #[test]
    fn path_change_without_any_enrichment_still_emits() {
        let baseline = vec![
            hop(1, Some(ip(1)), 3),
            hop(2, Some(ip(2)), 3),
            hop(3, Some(ip(3)), 3),
            hop(4, Some(ip(9)), 3),
        ];
        let divergent = vec![route_b(false); 3];
        let (before, after, before_labels, after_labels) =
            path_change_labels(&baseline, &divergent);
        assert_eq!(before_labels.len(), before.len());
        assert_eq!(after_labels.len(), after.len());
        assert!(before_labels.iter().all(Option::is_none));
        assert!(after_labels.iter().all(Option::is_none));
    }

    #[test]
    fn permission_problems_do_not_count_as_failures() {
        let mut analyzer = HopPathAnalyzer::default();
        let target = Target::new("t", "10.0.9.1");
        let mut failed = run(Vec::new(), 0);
        failed.failure = Some(uplink_proto::reachability::ProbeFailure {
            kind: ProbeFailureKind::UnsupportedProtocol,
            message: "tcp".into(),
        });
        for _ in 0..5 {
            assert!(analyzer.ingest(&target, &failed).is_empty());
        }
        assert_eq!(analyzer.consecutive_failures("t"), 0);
    }

    #[test]
    fn summaries_name_the_hop() {
        let hop = HopRef {
            ttl: 5,
            address: Some(ip(5)),
            enrichment: Some(HopEnrichment {
                asn: Some(7922),
                as_name: Some("Comcast".into()),
                ..HopEnrichment::default()
            }),
        };
        assert_eq!(describe_hop(&hop), "hop 5 (AS7922, Comcast)");
        let silent = HopRef {
            ttl: 2,
            address: None,
            enrichment: None,
        };
        assert_eq!(describe_hop(&silent), "hop 2 (no reply)");
        let summary = incident_summary(&ReachabilityEvent::HopFailure {
            target_id: "t".into(),
            hop,
            consecutive_failures: 3,
            ts_unix_ms: 0,
        });
        assert!(summary.contains("the problem starts at hop 5 (AS7922, Comcast)"));
        let named = incident_summary_named(
            &ReachabilityEvent::EndpointDown {
                target_id: "t-1".into(),
                consecutive_failures: 3,
                blamed_hop: None,
                ts_unix_ms: 0,
            },
            "Home router",
        );
        assert_eq!(
            named,
            "Home router did not respond for 3 checks in a row; the failing hop is unknown"
        );
    }
}
