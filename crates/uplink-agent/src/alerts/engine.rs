//! Rule evaluation: turns raw `AlertInput`s into fire/resolve lifecycle
//! [`Transition`]s, per `uplink_proto::alerts::RuleKind`.
//!
//! One [`AlertEngine`] per agent process, fed every `AlertInput` any
//! pillar's `AlertSink` emits (see `crates/uplink-collectors/src/service.rs`
//! and `docs/architecture/contracts.md`), wired by the later integration
//! step. `evaluate` is pure - it owns per-rule debounce state but does no
//! I/O; [`crate::alerts::lifecycle::LifecycleManager`] turns a `Transition`
//! into a persisted alert row plus `Action`s to dispatch.
//!
//! ## Which `RuleKind`s pair a `Resolved` with their `Fired` (`pairs_with_resolve`)
//!
//! - [`RuleKind::MetricThreshold`] - always paired (duration + hysteresis
//!   state machine below).
//! - [`RuleKind::Reachability`] - only `EndpointDown`/`EndpointRecovered` are
//!   paired; every other kind (`HighLatency`, `PacketLoss`, `PathChanged`,
//!   `HopFailure`, `HopsSilentDestinationReachable`) is a discrete,
//!   fire-only occurrence (there is no natural "resolved" counterpart in the
//!   raw event stream for e.g. a single hop failure). A rule that selects
//!   `EndpointDown` also gets its recovery, selected or not: without it the
//!   alert could never clear.
//! - [`RuleKind::NetworkActivity`] - `NewAppConnection` is fire-only (a first
//!   connection only ever happens once); `BandwidthThresholdCrossed` is
//!   paired, using the event's own `above` flag as the open/closed state.
//! - [`RuleKind::InstallChange`] - always fire-only (an install/update/
//!   uninstall/failure is a point-in-time occurrence).
//!
//! `pairs_with_resolve` matters to
//! [`crate::alerts::lifecycle::LifecycleManager`]'s dedup logic: only paired
//! transitions block further fires while "open" (see its module docs).
//!
//! ## Dedup keys
//!
//! `rule`, then what the rule watches, then the condition, joined by `|`.
//! Kinds that pair share a key; every other kind has its own, so one never
//! uses up another's cooldown:
//!
//! - metric: `rule`
//! - reachability: `rule|target|` + `down`, `latency`, `loss`, `path`, `hop`
//!   or `silent`
//! - network: `rule|app` for a first connection, `rule|app|Direction` for
//!   bandwidth
//! - installs: `rule|package|` + `installed`, `updated`, `uninstalled` or
//!   `failed`
//!
//! Keys are saved with the alerts, so changing one needs a store migration.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use parking_lot::RwLock;
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use uplink_collectors::reachability::common::incident_summary_named;

use crate::alerts::lifecycle::OpenAlert;
use crate::alerts::wording::Wording;
use uplink_proto::alerts::{
    AlertInput, Comparison, ExclusionField, ExclusionPattern, Rule, RuleActivity, RuleKind,
    Severity,
};
use uplink_proto::installs::{InstallChangeKind, InstallEvent, PackageSourceKind};
use uplink_proto::network::{ActivityEvent, ActivityKind};
use uplink_proto::query::UnixMs;
use uplink_proto::reachability::{ReachabilityEvent, ReachabilityEventKind};

/// One fire/resolve verdict from a single rule for a single dedup context.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Transition {
    pub rule_id: String,
    pub severity: Severity,
    pub kind: TransitionKind,
    /// Whether this rule kind ever emits a matching `Resolved` for this
    /// `dedup_key` (see module docs) - `false` means every `Fired` for this
    /// key is its own occurrence, only cooldown-gated, never "still open".
    pub pairs_with_resolve: bool,
    /// Rule + context identity used for dedup/cooldown (becomes
    /// `AlertContext::dedup_key`).
    pub dedup_key: String,
    pub summary: String,
    pub details: BTreeMap<String, String>,
    pub ts_unix_ms: UnixMs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransitionKind {
    Fired,
    Resolved,
}

/// Per-`MetricThreshold`-rule duration + hysteresis bookkeeping. Keyed by
/// `rule.id` - this `RuleKind` has no extra dimension, so `dedup_key ==
/// rule_id` for it.
#[derive(Debug, Default, Clone, Copy)]
struct ThresholdState {
    /// Set the first time the raw value breaches `threshold`, cleared as
    /// soon as it stops breaching before `for_ms` has elapsed - this is what
    /// stops a single brief spike (or a `for_ms`-scale flap) from firing.
    breached_since_unix_ms: Option<UnixMs>,
    /// Once fired, only the hysteresis-adjusted resolve test is checked
    /// (not the raw breach test) until it resolves - this is what stops
    /// oscillation *around* the threshold from flapping fire/resolve.
    firing: bool,
}

/// A single [`ExclusionPattern`] with its regex already compiled - built once per rule set change, never per event.
struct CompiledExclusion {
    field: ExclusionField,
    regex: Regex,
}

/// Compiles every `NetworkActivity`/`InstallChange` rule's `exclude`
/// patterns, keyed by rule id. `UpsertRule` already refuses an invalid
/// pattern (`crate::alerts::service`), so a compile failure here only means
/// a rule was persisted or injected before that validation existed; such a
/// pattern is skipped rather than panicking mid-evaluation.
fn compile_exclusions(rules: &[Rule]) -> HashMap<String, Vec<CompiledExclusion>> {
    let mut compiled = HashMap::new();
    for rule in rules {
        let patterns: &[ExclusionPattern] = match &rule.kind {
            RuleKind::NetworkActivity { exclude, .. } => exclude,
            RuleKind::InstallChange { exclude, .. } => exclude,
            _ => continue,
        };
        if patterns.is_empty() {
            continue;
        }
        let mut rule_exclusions = Vec::with_capacity(patterns.len());
        for pattern in patterns {
            match RegexBuilder::new(&pattern.pattern)
                .case_insensitive(true)
                .build()
            {
                Ok(regex) => rule_exclusions.push(CompiledExclusion {
                    field: pattern.field,
                    regex,
                }),
                Err(err) => {
                    tracing::warn!(
                        rule_id = %rule.id,
                        pattern = %pattern.pattern,
                        %err,
                        "alert exclusion pattern failed to compile, ignoring it"
                    );
                }
            }
        }
        if !rule_exclusions.is_empty() {
            compiled.insert(rule.id.clone(), rule_exclusions);
        }
    }
    compiled
}

/// Evaluates `Rule`s against incoming `AlertInput`s. Cheap to share via
/// `Arc` - all mutable state is behind `parking_lot::RwLock` (matching
/// `uplink_core::collector::CollectorRegistry`'s pattern).
pub struct AlertEngine {
    /// Shared so evaluating an input clones a pointer, not the rule set.
    rules: RwLock<Arc<[Rule]>>,
    threshold_state: RwLock<HashMap<String, ThresholdState>>,
    /// `BandwidthThresholdCrossed` dedup_key -> last observed `above`, so a
    /// repeated crossing signal for an already-open/closed state doesn't
    /// re-fire (the collector may emit this on every sample, not just on
    /// the edge).
    bandwidth_state: RwLock<HashMap<String, bool>>,
    /// Bandwidth alerts restored at start, by dedup key, that no crossing has
    /// mentioned since. The collector reports crossings only and starts from
    /// "below", so it says nothing about an app that went quiet meanwhile.
    unconfirmed: RwLock<HashMap<String, OpenAlert>>,
    /// Compiled `NetworkActivity`/`InstallChange` exclusion patterns, keyed
    /// by rule id - rebuilt whenever the rule set changes,
    /// never recompiled while evaluating an event.
    exclusions: RwLock<HashMap<String, Vec<CompiledExclusion>>>,
    /// Metric rule id -> (series it matched, timestamp of the latest matching
    /// sample). In memory only; an edit that changes the series drops the
    /// entry so a stale match never vouches for a new reading name.
    last_matched: RwLock<HashMap<String, (String, UnixMs)>>,
    /// Series an enabled metric rule reads; producers skip the rest.
    watched: watch::Sender<Arc<HashSet<String>>>,
}

fn watched_series_of(rules: &[Rule]) -> Arc<HashSet<String>> {
    Arc::new(
        rules
            .iter()
            .filter(|rule| rule.enabled)
            .filter_map(|rule| match &rule.kind {
                RuleKind::MetricThreshold { series, .. } => Some(series.clone()),
                _ => None,
            })
            .collect(),
    )
}

impl AlertEngine {
    pub fn new(rules: Vec<Rule>) -> Self {
        let exclusions = compile_exclusions(&rules);
        let watched = watch::channel(watched_series_of(&rules)).0;
        Self {
            watched,
            rules: RwLock::new(rules.into()),
            threshold_state: RwLock::new(HashMap::new()),
            bandwidth_state: RwLock::new(HashMap::new()),
            unconfirmed: RwLock::new(HashMap::new()),
            exclusions: RwLock::new(exclusions),
            last_matched: RwLock::new(HashMap::new()),
        }
    }

    /// Receiver of the series that an enabled metric rule reads.
    pub fn watched_series(&self) -> watch::Receiver<Arc<HashSet<String>>> {
        self.watched.subscribe()
    }

    /// For every metric rule (enabled or not), when a sample of its series
    /// last arrived; `None` if none has since the service started.
    pub fn rule_activity(&self) -> Vec<RuleActivity> {
        let matched = self.last_matched.read();
        self.rules
            .read()
            .iter()
            .filter(|rule| matches!(rule.kind, RuleKind::MetricThreshold { .. }))
            .map(|rule| RuleActivity {
                rule_id: rule.id.clone(),
                last_matched_unix_ms: matched.get(&rule.id).map(|(_, ts)| *ts),
            })
            .collect()
    }

    fn record_metric_match(&self, rules: &[Rule], series: &str, ts_unix_ms: UnixMs) {
        let mut matched = self.last_matched.write();
        for rule in rules {
            if let RuleKind::MetricThreshold { series: wanted, .. } = &rule.kind {
                if wanted != series {
                    continue;
                }
                match matched.get_mut(&rule.id) {
                    Some((known, ts)) => {
                        if known != series {
                            *known = series.to_owned();
                        }
                        *ts = ts_unix_ms;
                    }
                    None => {
                        matched.insert(rule.id.clone(), (series.to_owned(), ts_unix_ms));
                    }
                }
            }
        }
    }

    /// Replaces the rule set (e.g. after `ConfigureCommand::UpsertRule` /
    /// `DeleteRule` - IPC wiring is the later integration step's job).
    /// Debounce state survives only for enabled rules that still read the
    /// same condition; [`Self::still_open`] tells which open alerts do.
    pub fn set_rules(&self, rules: Vec<Rule>) {
        let rules: Arc<[Rule]> = rules.into();
        let previous = Arc::clone(&self.rules.read());
        self.threshold_state.write().retain(|rule_id, _| {
            let find = |rules: &[Rule]| rules.iter().find(|r| r.id == *rule_id).cloned();
            match (find(&previous), find(&rules)) {
                (Some(old), Some(new)) => new.enabled && Self::reads_the_same(&old, &new),
                _ => false,
            }
        });
        self.bandwidth_state.write().retain(|key, _| {
            rules
                .iter()
                .any(|rule| rule.enabled && Self::subject(&rule.id, key).is_some())
        });
        *self.exclusions.write() = compile_exclusions(&rules);
        self.last_matched.write().retain(|rule_id, (series, _)| {
            rules.iter().any(|rule| {
                rule.id == *rule_id
                    && matches!(&rule.kind, RuleKind::MetricThreshold { series: wanted, .. } if wanted == series)
            })
        });
        self.watched.send_replace(watched_series_of(&rules));
        *self.rules.write() = rules;
    }

    pub fn rules(&self) -> Vec<Rule> {
        self.rules.read().to_vec()
    }

    pub fn rule(&self, rule_id: &str) -> Option<Rule> {
        self.rules.read().iter().find(|r| r.id == rule_id).cloned()
    }

    /// Whether two versions of a metric rule compare the same reading in the
    /// same direction.
    fn reads_the_same(old: &Rule, new: &Rule) -> bool {
        match (&old.kind, &new.kind) {
            (
                RuleKind::MetricThreshold {
                    series: old_series,
                    comparison: old_comparison,
                    ..
                },
                RuleKind::MetricThreshold {
                    series, comparison, ..
                },
            ) => old_series == series && old_comparison == comparison,
            _ => false,
        }
    }

    /// The part of `dedup_key` after `rule_id`; `None` for another rule's key.
    fn subject<'a>(rule_id: &str, dedup_key: &'a str) -> Option<&'a str> {
        dedup_key.strip_prefix(rule_id)?.strip_prefix('|')
    }

    /// Whether an enabled rule still watches what `alert` is about.
    fn covers(&self, alert: &OpenAlert) -> bool {
        let Some(rule) = self.rule(&alert.rule_id).filter(|rule| rule.enabled) else {
            return false;
        };
        let subject = Self::subject(&rule.id, &alert.dedup_key);
        match &rule.kind {
            RuleKind::MetricThreshold { .. } => alert.dedup_key == rule.id,
            RuleKind::Reachability { target_id, kinds } => {
                let target = alert.details.get("target");
                kinds.contains(&ReachabilityEventKind::EndpointDown)
                    && target.is_some()
                    && (target_id.is_none() || target_id.as_ref() == target)
            }
            RuleKind::NetworkActivity {
                app_identity_id,
                kinds,
                ..
            } => {
                let app = subject.and_then(|subject| subject.rsplit_once('|'));
                kinds.contains(&ActivityKind::BandwidthThresholdCrossed)
                    && app.is_some_and(|(app, _direction)| {
                        app_identity_id
                            .as_deref()
                            .is_none_or(|filter| filter == app)
                    })
                    && !alert
                        .details
                        .get("app")
                        .is_some_and(|name| self.excluded(&rule.id, name, None))
            }
            RuleKind::InstallChange { .. } => false,
        }
    }

    /// Whether `alert` can still clear by itself under the current rules.
    pub fn still_open(&self, alert: &OpenAlert) -> bool {
        let reading_replaced = || {
            alert.dedup_key == alert.rule_id
                && !self
                    .threshold_state
                    .read()
                    .get(&alert.rule_id)
                    .is_some_and(|state| state.firing)
        };
        self.covers(alert) && !reading_replaced()
    }

    /// Continues the condition of an alert left open by an earlier run:
    /// it does not fire again, and its end resolves. `false` when no enabled
    /// rule covers it any more.
    pub fn restore(&self, alert: &OpenAlert) -> bool {
        if !self.covers(alert) {
            return false;
        }
        match self.rule(&alert.rule_id).map(|rule| rule.kind) {
            Some(RuleKind::MetricThreshold { .. }) => {
                self.threshold_state.write().insert(
                    alert.rule_id.clone(),
                    ThresholdState {
                        breached_since_unix_ms: None,
                        firing: true,
                    },
                );
            }
            Some(RuleKind::NetworkActivity { .. }) => {
                self.bandwidth_state
                    .write()
                    .insert(alert.dedup_key.clone(), true);
                self.unconfirmed
                    .write()
                    .insert(alert.dedup_key.clone(), alert.clone());
            }
            _ => {}
        }
        true
    }

    /// Drops the state of an alert closed by something other than its
    /// condition, so the condition can fire again.
    pub fn forget(&self, alert: &OpenAlert) {
        self.threshold_state.write().remove(&alert.dedup_key);
        self.bandwidth_state.write().remove(&alert.dedup_key);
        self.unconfirmed.write().remove(&alert.dedup_key);
    }

    pub fn has_unconfirmed(&self) -> bool {
        !self.unconfirmed.read().is_empty()
    }

    /// Resolves the restored bandwidth alerts whose app has not been reported
    /// above its limit since the start.
    pub fn resolve_unconfirmed(&self, ts_unix_ms: UnixMs) -> Vec<Transition> {
        let unconfirmed = std::mem::take(&mut *self.unconfirmed.write());
        let mut out = Vec::new();
        for alert in unconfirmed.into_values() {
            self.bandwidth_state
                .write()
                .insert(alert.dedup_key.clone(), false);
            let Some(rule) = self.rule(&alert.rule_id) else {
                continue;
            };
            let app = alert.details.get("app").cloned().unwrap_or_default();
            out.push(Transition {
                summary: Self::bandwidth_cleared_summary(&app),
                details: BTreeMap::from([("app".to_string(), app)]),
                rule_id: rule.id,
                severity: rule.severity,
                kind: TransitionKind::Resolved,
                pairs_with_resolve: true,
                dedup_key: alert.dedup_key,
                ts_unix_ms,
            });
        }
        out
    }

    /// Evaluates every enabled rule against `input`, returning zero or more
    /// transitions (a single input can match at most one rule kind, but
    /// several rules of that kind).
    pub fn evaluate(&self, input: &AlertInput) -> Vec<Transition> {
        self.evaluate_named(input, None)
    }

    /// [`Self::evaluate`] with the display name of the reachability target
    /// `input` concerns, used in incident summaries; "A monitored target"
    /// stands in when it is `None`.
    pub fn evaluate_named(&self, input: &AlertInput, target_name: Option<&str>) -> Vec<Transition> {
        let rules = Arc::clone(&self.rules.read());
        if let AlertInput::Metric {
            series, ts_unix_ms, ..
        } = input
        {
            self.record_metric_match(&rules, series, *ts_unix_ms);
        }
        let mut out = Vec::new();
        for rule in rules.iter().filter(|r| r.enabled) {
            let transition = match (&rule.kind, input) {
                (
                    RuleKind::MetricThreshold {
                        series,
                        comparison,
                        threshold,
                        hysteresis,
                        for_ms,
                    },
                    AlertInput::Metric {
                        series: sample_series,
                        value,
                        ts_unix_ms,
                    },
                ) if sample_series == series => self.evaluate_threshold(
                    rule,
                    *comparison,
                    *threshold,
                    *hysteresis,
                    *for_ms,
                    series,
                    *value,
                    *ts_unix_ms,
                ),
                (RuleKind::Reachability { target_id, kinds }, AlertInput::Reachability(event)) => {
                    Self::evaluate_reachability(
                        rule,
                        target_id.as_deref(),
                        kinds,
                        event,
                        target_name,
                    )
                }
                (
                    RuleKind::NetworkActivity {
                        app_identity_id,
                        kinds,
                        ..
                    },
                    AlertInput::Network(event),
                ) => self.evaluate_network(rule, app_identity_id.as_deref(), kinds, event),
                (RuleKind::InstallChange { kinds, source, .. }, AlertInput::Install(event)) => {
                    self.evaluate_install(rule, kinds, source.as_ref(), event)
                }
                _ => None,
            };
            if let Some(transition) = transition {
                out.push(transition);
            }
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate_threshold(
        &self,
        rule: &Rule,
        comparison: Comparison,
        threshold: f64,
        hysteresis: f64,
        for_ms: u64,
        series: &str,
        value: f64,
        ts_unix_ms: UnixMs,
    ) -> Option<Transition> {
        let breached = match comparison {
            Comparison::Above => value > threshold,
            Comparison::Below => value < threshold,
        };

        let mut states = self.threshold_state.write();
        let state = states.entry(rule.id.clone()).or_default();

        if !state.firing {
            if breached {
                // A start after this sample comes from a clock that was ahead.
                let started = state
                    .breached_since_unix_ms
                    .map_or(ts_unix_ms, |since| since.min(ts_unix_ms));
                state.breached_since_unix_ms = Some(started);
                let elapsed_ms = ts_unix_ms.saturating_sub(started) as u64;
                if elapsed_ms >= for_ms {
                    state.firing = true;
                    let mut details = BTreeMap::new();
                    details.insert("value".to_string(), value.to_string());
                    details.insert("threshold".to_string(), threshold.to_string());
                    return Some(Transition {
                        rule_id: rule.id.clone(),
                        severity: rule.severity,
                        kind: TransitionKind::Fired,
                        pairs_with_resolve: true,
                        dedup_key: rule.id.clone(),
                        summary: Self::threshold_summary(
                            rule, comparison, series, threshold, for_ms, value,
                        ),
                        details,
                        ts_unix_ms,
                    });
                }
                None
            } else {
                state.breached_since_unix_ms = None;
                None
            }
        } else {
            let resolved = match comparison {
                Comparison::Above => value <= threshold - hysteresis,
                Comparison::Below => value >= threshold + hysteresis,
            };
            if resolved {
                state.firing = false;
                state.breached_since_unix_ms = None;
                let mut details = BTreeMap::new();
                details.insert("value".to_string(), value.to_string());
                Some(Transition {
                    rule_id: rule.id.clone(),
                    severity: rule.severity,
                    kind: TransitionKind::Resolved,
                    pairs_with_resolve: true,
                    dedup_key: rule.id.clone(),
                    summary: format!(
                        "{} is back to normal ({})",
                        rule.name,
                        Wording::value(series, value)
                    ),
                    details,
                    ts_unix_ms,
                })
            } else {
                None
            }
        }
    }

    fn evaluate_reachability(
        rule: &Rule,
        target_filter: Option<&str>,
        kinds: &[uplink_proto::reachability::ReachabilityEventKind],
        event: &ReachabilityEvent,
        target_name: Option<&str>,
    ) -> Option<Transition> {
        let selected = match event {
            ReachabilityEvent::EndpointRecovered { .. } => {
                kinds.contains(&ReachabilityEventKind::EndpointDown)
            }
            _ => kinds.contains(&event.kind()),
        };
        if !selected {
            return None;
        }
        let target_id = event.target_id();
        if let Some(filter) = target_filter {
            if filter != target_id {
                return None;
            }
        }
        let ts_unix_ms = event.ts_unix_ms();
        let mut details = BTreeMap::new();
        details.insert("target".to_string(), target_id.to_string());

        let (transition_kind, pairs_with_resolve, condition) = match event {
            ReachabilityEvent::EndpointDown {
                consecutive_failures,
                ..
            } => {
                details.insert(
                    "consecutive_failures".to_string(),
                    consecutive_failures.to_string(),
                );
                (TransitionKind::Fired, true, "down")
            }
            ReachabilityEvent::EndpointRecovered { down_for_ms, .. } => {
                details.insert("down_for_ms".to_string(), down_for_ms.to_string());
                (TransitionKind::Resolved, true, "down")
            }
            ReachabilityEvent::HighLatency {
                rtt_ms,
                threshold_ms,
                ..
            } => {
                details.insert("rtt_ms".to_string(), rtt_ms.to_string());
                details.insert("threshold_ms".to_string(), threshold_ms.to_string());
                (TransitionKind::Fired, false, "latency")
            }
            ReachabilityEvent::PacketLoss {
                loss_pct,
                threshold_pct,
                ..
            } => {
                details.insert("loss_pct".to_string(), loss_pct.to_string());
                details.insert("threshold_pct".to_string(), threshold_pct.to_string());
                (TransitionKind::Fired, false, "loss")
            }
            ReachabilityEvent::HopFailure {
                hop,
                consecutive_failures,
                ..
            } => {
                details.insert("hop_ttl".to_string(), hop.ttl.to_string());
                details.insert(
                    "consecutive_failures".to_string(),
                    consecutive_failures.to_string(),
                );
                (TransitionKind::Fired, false, "hop")
            }
            ReachabilityEvent::PathChanged { .. } => (TransitionKind::Fired, false, "path"),
            ReachabilityEvent::HopsSilentDestinationReachable { .. } => {
                (TransitionKind::Fired, false, "silent")
            }
        };
        let summary = incident_summary_named(event, target_name.unwrap_or(UNKNOWN_TARGET));

        Some(Transition {
            rule_id: rule.id.clone(),
            severity: rule.severity,
            kind: transition_kind,
            pairs_with_resolve,
            dedup_key: format!("{}|{target_id}|{condition}", rule.id),
            summary,
            details,
            ts_unix_ms,
        })
    }

    /// Whether `rule_id`'s compiled exclusion patterns match `name` (an
    /// app's display name / a package's name, always checked against
    /// [`ExclusionField::Name`]) or `secondary` (an app's exe path /
    /// a package's publisher, checked against `Path`/`Publisher` - whichever
    /// one the rule's own `RuleKind` uses, per `UpsertRule` validation).
    fn excluded(&self, rule_id: &str, name: &str, secondary: Option<&str>) -> bool {
        let cache = self.exclusions.read();
        let Some(patterns) = cache.get(rule_id) else {
            return false;
        };
        patterns.iter().any(|exclusion| match exclusion.field {
            ExclusionField::Name => exclusion.regex.is_match(name),
            ExclusionField::Path | ExclusionField::Publisher => {
                secondary.is_some_and(|value| exclusion.regex.is_match(value))
            }
        })
    }

    fn evaluate_network(
        &self,
        rule: &Rule,
        app_filter: Option<&str>,
        kinds: &[uplink_proto::network::ActivityKind],
        event: &ActivityEvent,
    ) -> Option<Transition> {
        let kind = event.kind();
        if !kinds.contains(&kind) {
            return None;
        }
        match event {
            ActivityEvent::NewAppConnection {
                app, ts_unix_ms, ..
            } => {
                if let Some(filter) = app_filter {
                    if filter != app.app_identity_id {
                        return None;
                    }
                }
                if self.excluded(&rule.id, &app.display_name, app.exe_path.as_deref()) {
                    return None;
                }
                let dedup_key = format!("{}|{}", rule.id, app.app_identity_id);
                let mut details = BTreeMap::new();
                details.insert("app".to_string(), app.display_name.clone());
                Some(Transition {
                    rule_id: rule.id.clone(),
                    severity: rule.severity,
                    kind: TransitionKind::Fired,
                    pairs_with_resolve: false,
                    dedup_key,
                    summary: format!(
                        "{} connected to the network for the first time",
                        app.display_name
                    ),
                    details,
                    ts_unix_ms: *ts_unix_ms,
                })
            }
            ActivityEvent::BandwidthThresholdCrossed {
                app,
                direction,
                observed_bps,
                threshold_bps,
                above,
                ts_unix_ms,
                source,
                ..
            } => {
                if *source == uplink_proto::network::ThresholdSource::EventWatch {
                    return None;
                }
                if let Some(filter) = app_filter {
                    if filter != app.app_identity_id {
                        return None;
                    }
                }
                // An exclusion added while the app is above its limit must
                // not keep the open alert from clearing.
                if *above && self.excluded(&rule.id, &app.display_name, app.exe_path.as_deref()) {
                    return None;
                }
                let dedup_key = format!("{}|{}|{direction:?}", rule.id, app.app_identity_id);
                self.unconfirmed.write().remove(&dedup_key);
                let mut states = self.bandwidth_state.write();
                let was_above = states.get(&dedup_key).copied().unwrap_or(false);
                states.insert(dedup_key.clone(), *above);
                drop(states);
                if *above == was_above {
                    return None;
                }
                let mut details = BTreeMap::new();
                details.insert("app".to_string(), app.display_name.clone());
                details.insert("observed_bps".to_string(), observed_bps.to_string());
                let transition_kind = if *above {
                    TransitionKind::Fired
                } else {
                    TransitionKind::Resolved
                };
                Some(Transition {
                    rule_id: rule.id.clone(),
                    severity: rule.severity,
                    kind: transition_kind,
                    pairs_with_resolve: true,
                    dedup_key,
                    summary: if *above {
                        format!(
                            "{} is using more bandwidth than your limit ({})",
                            app.display_name,
                            Wording::rate(*threshold_bps as f64)
                        )
                    } else {
                        Self::bandwidth_cleared_summary(&app.display_name)
                    },
                    details,
                    ts_unix_ms: *ts_unix_ms,
                })
            }
        }
    }

    fn bandwidth_cleared_summary(app: &str) -> String {
        format!("{app} is back under your bandwidth limit")
    }

    fn threshold_summary(
        rule: &Rule,
        comparison: Comparison,
        series: &str,
        threshold: f64,
        for_ms: u64,
        value: f64,
    ) -> String {
        let duration = if for_ms == 0 {
            String::new()
        } else {
            format!(" for {}", Wording::duration(for_ms))
        };
        format!(
            "{}: {} is {} your limit of {}{duration}",
            rule.name,
            Wording::value(series, value),
            comparison_verb(comparison),
            Wording::value(series, threshold),
        )
    }

    fn install_summary(change: InstallChangeKind, package: &str) -> String {
        match change {
            InstallChangeKind::Failed => format!("Install failed: {package}"),
            other => format!("{} package {package}", change_verb(other)),
        }
    }

    fn evaluate_install(
        &self,
        rule: &Rule,
        kinds: &[InstallChangeKind],
        source_filter: Option<&PackageSourceKind>,
        event: &InstallEvent,
    ) -> Option<Transition> {
        let change = event.kind.change();
        if !kinds.contains(&change) {
            return None;
        }
        // Filters on the package's authoritative source, not on whichever
        // source *detected* the change (`event.detected_by`) - see
        // `PackageRecord::source`'s doc comment.
        if let Some(filter) = source_filter {
            if &event.package.source != filter {
                return None;
            }
        }
        if self.excluded(
            &rule.id,
            &event.package.name,
            event.package.publisher.as_deref(),
        ) {
            return None;
        }
        let condition = match change {
            InstallChangeKind::Installed => "installed",
            InstallChangeKind::Updated => "updated",
            InstallChangeKind::Uninstalled => "uninstalled",
            InstallChangeKind::Failed => "failed",
        };
        let dedup_key = format!("{}|{}|{condition}", rule.id, event.package.key.0);
        let mut details = BTreeMap::new();
        details.insert("package".to_string(), event.package.name.clone());
        details.insert(
            "source".to_string(),
            Wording::install_source(&event.package.source),
        );
        if let Some(version) = &event.package.version {
            details.insert("version".to_string(), version.clone());
        }
        Some(Transition {
            rule_id: rule.id.clone(),
            severity: rule.severity,
            kind: TransitionKind::Fired,
            pairs_with_resolve: false,
            dedup_key,
            summary: Self::install_summary(change, &event.package.name),
            details,
            ts_unix_ms: event.ts_unix_ms,
        })
    }
}

/// Stands in for a reachability target without a stored name, so no summary shows its id.
const UNKNOWN_TARGET: &str = "A monitored target";

fn comparison_verb(comparison: Comparison) -> &'static str {
    match comparison {
        Comparison::Above => "above",
        Comparison::Below => "below",
    }
}

fn change_verb(kind: InstallChangeKind) -> &'static str {
    match kind {
        InstallChangeKind::Installed => "Installed",
        InstallChangeKind::Updated => "Updated",
        InstallChangeKind::Uninstalled => "Removed",
        InstallChangeKind::Failed => "Install failed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_proto::alerts::{Comparison, RuleKind, Severity};

    fn threshold_rule() -> Rule {
        Rule {
            id: "cpu-high".into(),
            name: "CPU hot".into(),
            enabled: true,
            severity: Severity::Warning,
            kind: RuleKind::MetricThreshold {
                series: "resources.cpu.total_pct".into(),
                comparison: Comparison::Above,
                threshold: 90.0,
                hysteresis: 5.0,
                for_ms: 60_000,
            },
            channels: vec!["desktop".into()],
            cooldown_secs: 300,
        }
    }

    #[test]
    fn watched_series_follow_enabled_metric_rules() {
        let engine = AlertEngine::new(Vec::new());
        let watched = engine.watched_series();
        assert!(watched.borrow().is_empty(), "no rules, no series");

        engine.set_rules(vec![threshold_rule()]);
        assert!(watched.borrow().contains("resources.cpu.total_pct"));

        let mut disabled = threshold_rule();
        disabled.enabled = false;
        engine.set_rules(vec![disabled]);
        assert!(
            watched.borrow().is_empty(),
            "a disabled rule watches nothing"
        );

        engine.set_rules(vec![network_rule(vec![])]);
        assert!(
            watched.borrow().is_empty(),
            "only metric rules watch series"
        );
    }

    fn metric(value: f64, ts: i64) -> AlertInput {
        AlertInput::Metric {
            series: "resources.cpu.total_pct".into(),
            value,
            ts_unix_ms: ts,
        }
    }

    #[test]
    fn metric_rules_record_when_their_reading_last_matched() {
        let engine = AlertEngine::new(vec![threshold_rule()]);
        let activity = |engine: &AlertEngine| engine.rule_activity()[0].last_matched_unix_ms;
        assert_eq!(activity(&engine), None);

        engine.evaluate(&AlertInput::Metric {
            series: "resources.cpu.total_pcr".into(),
            value: 1.0,
            ts_unix_ms: 5,
        });
        assert_eq!(activity(&engine), None, "a different reading never matches");

        engine.evaluate(&metric(1.0, 10));
        engine.evaluate(&metric(1.0, 20));
        assert_eq!(activity(&engine), Some(20));

        let mut renamed = threshold_rule();
        if let RuleKind::MetricThreshold { series, .. } = &mut renamed.kind {
            *series = "resources.memory.used_bytes".into();
        }
        engine.set_rules(vec![renamed]);
        assert_eq!(activity(&engine), None, "a new reading starts unmatched");
    }

    #[test]
    fn does_not_fire_before_the_duration_elapses() {
        let engine = AlertEngine::new(vec![threshold_rule()]);
        assert!(engine.evaluate(&metric(95.0, 0)).is_empty());
        assert!(engine.evaluate(&metric(95.0, 59_000)).is_empty());
    }

    #[test]
    fn fires_once_the_duration_elapses_and_resolves_past_the_hysteresis_margin() {
        let engine = AlertEngine::new(vec![threshold_rule()]);
        assert!(engine.evaluate(&metric(95.0, 0)).is_empty());
        let fired = engine.evaluate(&metric(95.0, 60_000));
        assert_eq!(fired.len(), 1);
        assert_eq!(
            fired[0].summary,
            "CPU hot: 95% is above your limit of 90% for 1 minute"
        );
        assert_eq!(fired[0].kind, TransitionKind::Fired);
        assert!(fired[0].pairs_with_resolve);

        // Still above the raw threshold but not past the hysteresis-adjusted
        // floor (90 - 5 = 85) - must not resolve yet.
        assert!(engine.evaluate(&metric(87.0, 65_000)).is_empty());

        let resolved = engine.evaluate(&metric(84.0, 70_000));
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].kind, TransitionKind::Resolved);
        assert_eq!(resolved[0].summary, "CPU hot is back to normal (84%)");
    }

    #[test]
    fn the_duration_starts_again_when_the_clock_goes_back() {
        let engine = AlertEngine::new(vec![threshold_rule()]);
        assert!(engine.evaluate(&metric(95.0, 1_000_000_000)).is_empty());
        assert!(engine.evaluate(&metric(95.0, 1_000)).is_empty());
        assert!(engine.evaluate(&metric(95.0, 60_999)).is_empty());
        assert_eq!(engine.evaluate(&metric(95.0, 61_000)).len(), 1);
    }

    #[test]
    fn rapid_oscillation_around_the_threshold_does_not_flap() {
        let engine = AlertEngine::new(vec![threshold_rule()]);
        // Breach, then drop back below threshold before `for_ms` elapses,
        // repeatedly - none of this should ever fire.
        for tick in 0..20i64 {
            let ts = tick * 1_000;
            let value = if tick % 2 == 0 { 95.0 } else { 80.0 };
            assert!(engine.evaluate(&metric(value, ts)).is_empty());
        }

        // Breach and hold for the full duration: exactly one fire.
        let start = 20_000;
        assert!(engine.evaluate(&metric(95.0, start)).is_empty());
        let fired = engine.evaluate(&metric(95.0, start + 60_000));
        assert_eq!(fired.len(), 1);

        // Oscillating within the hysteresis band (threshold - hysteresis =
        // 85) while firing must not produce repeated fire/resolve pairs.
        for tick in 0..10i64 {
            let ts = start + 60_000 + tick * 1_000;
            let value = if tick % 2 == 0 { 92.0 } else { 89.0 };
            assert!(engine.evaluate(&metric(value, ts)).is_empty());
        }
    }

    #[test]
    fn reachability_endpoint_down_and_recovered_are_paired() {
        let rule = Rule {
            id: "endpoint-down".into(),
            name: "Endpoint down".into(),
            enabled: true,
            severity: Severity::Critical,
            kind: RuleKind::Reachability {
                target_id: None,
                kinds: vec![
                    uplink_proto::reachability::ReachabilityEventKind::EndpointDown,
                    uplink_proto::reachability::ReachabilityEventKind::EndpointRecovered,
                ],
            },
            channels: vec!["desktop".into()],
            cooldown_secs: 60,
        };
        let engine = AlertEngine::new(vec![rule]);

        let down = engine.evaluate(&AlertInput::Reachability(ReachabilityEvent::EndpointDown {
            target_id: "t1".into(),
            consecutive_failures: 3,
            blamed_hop: None,
            ts_unix_ms: 1_000,
        }));
        assert_eq!(down.len(), 1);
        assert_eq!(down[0].kind, TransitionKind::Fired);
        assert!(down[0].pairs_with_resolve);

        let up = engine.evaluate(&AlertInput::Reachability(
            ReachabilityEvent::EndpointRecovered {
                target_id: "t1".into(),
                down_for_ms: 5_000,
                ts_unix_ms: 6_000,
            },
        ));
        assert_eq!(up.len(), 1);
        assert_eq!(up[0].kind, TransitionKind::Resolved);
        assert_eq!(up[0].dedup_key, down[0].dedup_key);
    }

    #[test]
    fn a_down_only_rule_still_resolves_and_every_condition_has_its_own_key() {
        use uplink_proto::reachability::HopRef;

        let rule = |kinds: Vec<ReachabilityEventKind>| Rule {
            id: "r".into(),
            name: "R".into(),
            enabled: true,
            severity: Severity::Critical,
            kind: RuleKind::Reachability {
                target_id: None,
                kinds,
            },
            channels: vec![],
            cooldown_secs: 0,
        };
        let target_id = || "t1".to_string();
        let events = [
            ReachabilityEvent::EndpointDown {
                target_id: target_id(),
                consecutive_failures: 3,
                blamed_hop: None,
                ts_unix_ms: 1,
            },
            ReachabilityEvent::EndpointRecovered {
                target_id: target_id(),
                down_for_ms: 5,
                ts_unix_ms: 1,
            },
            ReachabilityEvent::HighLatency {
                target_id: target_id(),
                rtt_ms: 2.0,
                threshold_ms: 1.0,
                ts_unix_ms: 1,
            },
            ReachabilityEvent::PacketLoss {
                target_id: target_id(),
                loss_pct: 50.0,
                threshold_pct: 10.0,
                from_hop: None,
                ts_unix_ms: 1,
            },
            ReachabilityEvent::PathChanged {
                target_id: target_id(),
                baseline: vec![],
                observed: vec![],
                baseline_labels: vec![],
                observed_labels: vec![],
                ts_unix_ms: 1,
            },
            ReachabilityEvent::HopFailure {
                target_id: target_id(),
                hop: HopRef {
                    ttl: 2,
                    address: None,
                    enrichment: None,
                },
                consecutive_failures: 3,
                ts_unix_ms: 1,
            },
            ReachabilityEvent::HopsSilentDestinationReachable {
                target_id: target_id(),
                ts_unix_ms: 1,
            },
        ];
        let engine = AlertEngine::new(vec![rule(events.iter().map(|e| e.kind()).collect())]);
        let keys: Vec<String> = events
            .iter()
            .map(|event| {
                engine
                    .evaluate(&AlertInput::Reachability(event.clone()))
                    .remove(0)
                    .dedup_key
            })
            .collect();
        assert_eq!(
            keys,
            [
                "r|t1|down",
                "r|t1|down",
                "r|t1|latency",
                "r|t1|loss",
                "r|t1|path",
                "r|t1|hop",
                "r|t1|silent",
            ]
        );

        let engine = AlertEngine::new(vec![rule(vec![ReachabilityEventKind::EndpointDown])]);
        let recovered = engine.evaluate(&AlertInput::Reachability(events[1].clone()));
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].kind, TransitionKind::Resolved);
    }

    #[test]
    fn install_change_fires_once_per_event_without_a_resolve() {
        use uplink_proto::installs::{PackageKey, PackageRecord, TimestampPrecision};

        let rule = Rule {
            id: "new-install".into(),
            name: "New install".into(),
            enabled: true,
            severity: Severity::Info,
            kind: RuleKind::InstallChange {
                kinds: vec![InstallChangeKind::Installed],
                source: None,
                exclude: vec![],
            },
            channels: vec!["desktop".into()],
            cooldown_secs: 0,
        };
        let engine = AlertEngine::new(vec![rule]);

        let event = InstallEvent {
            package: PackageRecord::new(
                PackageKey::source_name(&PackageSourceKind::Winget, "some.app"),
                "Some App",
                PackageSourceKind::Winget,
            ),
            kind: uplink_proto::installs::InstallEventKind::Installed,
            ts_unix_ms: 1_000,
            precision: TimestampPrecision::Detected,
            detected_by: PackageSourceKind::Winget,
        };

        let fired = engine.evaluate(&AlertInput::Install(Box::new(event)));
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].summary, "Installed package Some App");
        assert_eq!(fired[0].details["source"], "winget");
        assert_eq!(fired[0].kind, TransitionKind::Fired);
        assert!(!fired[0].pairs_with_resolve);
    }

    #[test]
    fn failed_installs_read_plainly_and_name_the_source_without_debug_text() {
        use uplink_proto::installs::{PackageKey, PackageRecord, TimestampPrecision};

        let rule = Rule {
            id: "failed".into(),
            name: "Failed installs".into(),
            enabled: true,
            severity: Severity::Warning,
            kind: RuleKind::InstallChange {
                kinds: vec![InstallChangeKind::Failed],
                source: None,
                exclude: vec![],
            },
            channels: vec!["desktop".into()],
            cooldown_secs: 0,
        };
        let engine = AlertEngine::new(vec![rule]);
        let event = InstallEvent {
            package: PackageRecord::new(
                PackageKey::source_name(&PackageSourceKind::WindowsRegistry, "Tool"),
                "Tool",
                PackageSourceKind::WindowsRegistry,
            ),
            kind: uplink_proto::installs::InstallEventKind::Failed {
                reason: "disk full".into(),
            },
            ts_unix_ms: 1_000,
            precision: TimestampPrecision::Detected,
            detected_by: PackageSourceKind::WindowsRegistry,
        };
        let fired = engine.evaluate(&AlertInput::Install(Box::new(event)));
        assert_eq!(fired[0].summary, "Install failed: Tool");
        assert_eq!(fired[0].details["source"], "Windows Registry");
    }

    #[test]
    fn network_summaries_read_plainly() {
        let engine = AlertEngine::new(vec![network_rule(vec![])]);
        let mut back = bandwidth_crossed(app("Firefox", None), 1_000);
        engine.evaluate(&back);
        if let AlertInput::Network(ActivityEvent::BandwidthThresholdCrossed { above, .. }) =
            &mut back
        {
            *above = false;
        }
        let resolved = engine.evaluate(&back);
        assert_eq!(
            resolved[0].summary,
            "Firefox is back under your bandwidth limit"
        );
    }

    #[test]
    fn reachability_summaries_use_the_incident_summary() {
        use uplink_proto::reachability::{HopRef, ReachabilityEventKind};

        let rule = Rule {
            id: "down".into(),
            name: "Down".into(),
            enabled: true,
            severity: Severity::Critical,
            kind: RuleKind::Reachability {
                target_id: None,
                kinds: vec![ReachabilityEventKind::EndpointDown],
            },
            channels: vec![],
            cooldown_secs: 0,
        };
        let event = ReachabilityEvent::EndpointDown {
            target_id: "t1".into(),
            consecutive_failures: 3,
            blamed_hop: Some(HopRef {
                ttl: 4,
                address: Some([10, 0, 0, 4].into()),
                enrichment: None,
            }),
            ts_unix_ms: 1,
        };
        let engine = AlertEngine::new(vec![rule]);
        let input = AlertInput::Reachability(event.clone());
        let fired = engine.evaluate(&input);
        assert_eq!(
            fired[0].summary,
            incident_summary_named(&event, "A monitored target")
        );
        assert!(!fired[0].summary.contains("t1"));
        assert!(fired[0].summary.contains("the problem starts at hop 4"));

        let named = engine.evaluate_named(&input, Some("Home router"));
        assert_eq!(
            named[0].summary,
            incident_summary_named(&event, "Home router")
        );
        assert!(named[0].summary.contains("Home router"));
        assert!(!named[0].summary.contains("t1"));
    }

    /// `app_identity_id` is derived from `display_name` so distinct test
    /// apps get distinct dedup keys - `evaluate_network`'s
    /// `BandwidthThresholdCrossed` handling only re-fires on an `above`
    /// edge *per app*, so two different apps must not collide on one id.
    fn app(display_name: &str, exe_path: Option<&str>) -> uplink_proto::network::AppRef {
        uplink_proto::network::AppRef {
            app_identity_id: display_name.into(),
            display_name: display_name.into(),
            exe_path: exe_path.map(Into::into),
            pid: None,
            services: vec![],
            systemd_unit: None,
            system_process: false,
        }
    }

    fn bandwidth_crossed(app: uplink_proto::network::AppRef, ts_unix_ms: i64) -> AlertInput {
        AlertInput::Network(ActivityEvent::BandwidthThresholdCrossed {
            app,
            direction: uplink_proto::network::Direction::Outbound,
            observed_bps: 1_000_000.0,
            threshold_bps: 500_000,
            above: true,
            ts_unix_ms,
            source: uplink_proto::network::ThresholdSource::Rule,
        })
    }

    fn network_rule(exclude: Vec<uplink_proto::alerts::ExclusionPattern>) -> Rule {
        Rule {
            id: "bandwidth".into(),
            name: "Bandwidth".into(),
            enabled: true,
            severity: Severity::Warning,
            kind: RuleKind::NetworkActivity {
                app_identity_id: None,
                kinds: vec![uplink_proto::network::ActivityKind::BandwidthThresholdCrossed],
                exclude,
            },
            channels: vec!["desktop".into()],
            cooldown_secs: 0,
        }
    }

    #[test]
    fn network_activity_name_exclusion_suppresses_the_matching_app_but_not_others() {
        use uplink_proto::alerts::{ExclusionField, ExclusionPattern};

        let rule = network_rule(vec![ExclusionPattern {
            field: ExclusionField::Name,
            pattern: "chrome".into(),
        }]);
        let engine = AlertEngine::new(vec![rule]);

        assert!(engine
            .evaluate(&bandwidth_crossed(app("Google Chrome", None), 1_000))
            .is_empty());
        let fired = engine.evaluate(&bandwidth_crossed(app("Firefox", None), 2_000));
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].kind, TransitionKind::Fired);
        assert_eq!(
            fired[0].summary,
            "Firefox is using more bandwidth than your limit (500 KB/s)"
        );
    }

    #[test]
    fn event_watch_crossings_never_fire_bandwidth_rules() {
        let engine = AlertEngine::new(vec![network_rule(vec![])]);
        let AlertInput::Network(ActivityEvent::BandwidthThresholdCrossed {
            app,
            direction,
            observed_bps,
            threshold_bps,
            above,
            ts_unix_ms,
            ..
        }) = bandwidth_crossed(app("Firefox", None), 1_000)
        else {
            unreachable!()
        };
        let watch = AlertInput::Network(ActivityEvent::BandwidthThresholdCrossed {
            app,
            direction,
            observed_bps,
            threshold_bps,
            above,
            ts_unix_ms,
            source: uplink_proto::network::ThresholdSource::EventWatch,
        });
        assert!(engine.evaluate(&watch).is_empty());
    }

    #[test]
    fn network_activity_path_exclusion_matches_the_exe_path_case_insensitively() {
        use uplink_proto::alerts::{ExclusionField, ExclusionPattern};

        let rule = network_rule(vec![ExclusionPattern {
            field: ExclusionField::Path,
            pattern: r"^c:\\windows\\".into(),
        }]);
        let engine = AlertEngine::new(vec![rule]);

        assert!(engine
            .evaluate(&bandwidth_crossed(
                app("System", Some(r"C:\Windows\System32\svchost.exe")),
                1_000,
            ))
            .is_empty());
        let fired = engine.evaluate(&bandwidth_crossed(
            app("My App", Some(r"C:\Program Files\MyApp\app.exe")),
            2_000,
        ));
        assert_eq!(fired.len(), 1);

        // An app with no exe path never matches a `Path` exclusion.
        let fired = engine.evaluate(&bandwidth_crossed(app("Unknown", None), 3_000));
        assert_eq!(fired.len(), 1);
    }

    #[test]
    fn install_change_name_and_publisher_exclusions_suppress_matching_packages() {
        use uplink_proto::alerts::{ExclusionField, ExclusionPattern};
        use uplink_proto::installs::{PackageKey, PackageRecord, TimestampPrecision};

        let rule = Rule {
            id: "install".into(),
            name: "Install".into(),
            enabled: true,
            severity: Severity::Info,
            kind: RuleKind::InstallChange {
                kinds: vec![InstallChangeKind::Installed],
                source: None,
                exclude: vec![
                    ExclusionPattern {
                        field: ExclusionField::Name,
                        pattern: "helper".into(),
                    },
                    ExclusionPattern {
                        field: ExclusionField::Publisher,
                        pattern: "^contoso$".into(),
                    },
                ],
            },
            channels: vec!["desktop".into()],
            cooldown_secs: 0,
        };
        let engine = AlertEngine::new(vec![rule]);

        let event = |name: &str, publisher: Option<&str>| {
            let mut package = PackageRecord::new(
                PackageKey::source_name(&PackageSourceKind::Winget, name),
                name,
                PackageSourceKind::Winget,
            );
            package.publisher = publisher.map(Into::into);
            InstallEvent {
                package,
                kind: uplink_proto::installs::InstallEventKind::Installed,
                ts_unix_ms: 1_000,
                precision: TimestampPrecision::Detected,
                detected_by: PackageSourceKind::Winget,
            }
        };

        // Name exclusion.
        assert!(engine
            .evaluate(&AlertInput::Install(Box::new(event("Update Helper", None))))
            .is_empty());
        // Publisher exclusion (case-insensitive, anchored).
        assert!(engine
            .evaluate(&AlertInput::Install(Box::new(event(
                "Some App",
                Some("CONTOSO")
            ))))
            .is_empty());
        // Neither field matches - fires normally.
        let fired = engine.evaluate(&AlertInput::Install(Box::new(event(
            "Other App",
            Some("Fabrikam"),
        ))));
        assert_eq!(fired.len(), 1);
    }
}
