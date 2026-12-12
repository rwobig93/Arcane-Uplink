//! Service health monitor: polls the health of every agent component and
//! reports lasting changes as `AgentServiceChanged` degraded and recovered
//! events.
//!
//! [`HealthTracker`] is the pure per-component state machine;
//! [`ServiceHealthMonitor`] samples each [`HealthSource`] every
//! [`POLL_INTERVAL`] and hands transitions to [`AgentServiceEvents`], which
//! owns the event templates. Per component:
//!
//! - degraded after [`BAD_SAMPLES`] consecutive bad samples, recovered after
//!   [`GOOD_SAMPLES`] consecutive good ones;
//! - `Unsupported` (permanent by design on this host) counts as good;
//! - `Starting` and a stopped collector are ignored for [`GRACE_MS`] after
//!   start and after resume; nothing is sampled while paused or once shutdown
//!   begins;
//! - no degraded event before [`STARTUP_DELAY_MS`] after start and after
//!   resume, since collectors report warm-up as degraded; a component that is
//!   good again by then emits nothing, one that is still bad emits once,
//!   dated from its first bad sample;
//! - a reason change while degraded emits nothing; degraded becoming
//!   unavailable for [`BAD_SAMPLES`] samples emits once;
//! - at most one degraded event per [`DAMPING_MS`]: a degradation inside that
//!   window is held back and counted into the next recovered event, or
//!   reported when the window ends if it is still bad.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use tokio::time::{Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;
use uplink_core::collector::{CollectorHealth, CollectorRegistry};

use super::adapters_service::AgentServiceEvents;
use crate::agent_pillar::AgentState;

pub const POLL_INTERVAL: Duration = Duration::from_secs(10);
pub const BAD_SAMPLES: u32 = 3;
pub const GOOD_SAMPLES: u32 = 6;
pub const GRACE_MS: i64 = 60_000;
/// Warm-up of the slowest sources: the first host change scan, the first
/// GeoIP check and the network source start can all take minutes.
pub const STARTUP_DELAY_MS: i64 = 5 * 60_000;
pub const DAMPING_MS: i64 = 30 * 60_000;

/// Collectors report their own lifecycle through these `Unavailable`
/// reasons; they are expected right after a start or resume.
const NOT_RUNNING_REASONS: [&str; 2] = ["not started", "stopped"];

/// Anything that can report the health of named components. Component names
/// must be unique across every source given to one monitor.
pub trait HealthSource: Send + Sync {
    fn readings(&self) -> Vec<(String, CollectorHealth)>;
}

impl HealthSource for CollectorRegistry {
    fn readings(&self) -> Vec<(String, CollectorHealth)> {
        self.health_snapshot()
    }
}

/// One health reading reduced to what the tracker needs; the free-text
/// reason is dropped so a reason change alone is never a transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sample {
    Healthy,
    Starting,
    Stopped,
    Degraded,
    Unavailable,
    /// Not supported on this host by design; never a fault.
    Unsupported,
}

impl Sample {
    pub fn of(health: &CollectorHealth) -> Self {
        match health {
            CollectorHealth::Healthy => Self::Healthy,
            CollectorHealth::Starting => Self::Starting,
            CollectorHealth::Unsupported { .. } => Self::Unsupported,
            CollectorHealth::Degraded { .. } => Self::Degraded,
            CollectorHealth::Unavailable { reason }
                if NOT_RUNNING_REASONS.contains(&reason.as_str()) =>
            {
                Self::Stopped
            }
            CollectorHealth::Unavailable { .. } => Self::Unavailable,
        }
    }
}

/// How bad a degraded component is; also its bounded reason code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Degraded,
    Unavailable,
}

impl Severity {
    pub fn id(self) -> &'static str {
        match self {
            Self::Degraded => "degraded",
            Self::Unavailable => "unavailable",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealthTransition {
    /// The component went bad at `since_ms`. `escalated` marks a degraded
    /// component that has become unavailable.
    Degraded {
        component: String,
        severity: Severity,
        since_ms: i64,
        escalated: bool,
    },
    /// The component is good again. Covers `times` degradations, the first
    /// beginning at `since_ms`, with the last one ending `duration_ms` later;
    /// `severity` is the worst of them.
    Recovered {
        component: String,
        severity: Severity,
        since_ms: i64,
        duration_ms: i64,
        times: u32,
    },
}

#[derive(Debug, Clone, Copy)]
struct Episode {
    since_ms: i64,
    severity: Severity,
    /// A degraded event was emitted for this episode.
    reported: bool,
    /// Only the startup delay held the event back, so a recovery inside the
    /// delay leaves no trace.
    startup_held: bool,
    good: u32,
    good_since_ms: i64,
}

/// Degradations held back by damping that have already recovered.
#[derive(Debug, Clone, Copy)]
struct Flaps {
    times: u32,
    since_ms: i64,
    until_ms: i64,
    severity: Severity,
}

impl Flaps {
    fn add(this: Option<Self>, episode: &Episode) -> Self {
        match this {
            Some(flaps) => Self {
                times: flaps.times + 1,
                since_ms: flaps.since_ms.min(episode.since_ms),
                until_ms: episode.good_since_ms,
                severity: flaps.severity.max(episode.severity),
            },
            None => Self {
                times: 1,
                since_ms: episode.since_ms,
                until_ms: episode.good_since_ms,
                severity: episode.severity,
            },
        }
    }

    fn into_transition(self, component: &str) -> HealthTransition {
        HealthTransition::Recovered {
            component: component.to_owned(),
            severity: self.severity,
            since_ms: self.since_ms,
            duration_ms: self.until_ms - self.since_ms,
            times: self.times,
        }
    }
}

#[derive(Debug, Default)]
struct ComponentState {
    episode: Option<Episode>,
    bad: u32,
    bad_since_ms: i64,
    /// Consecutive unavailable samples, in or out of an episode.
    unavailable: u32,
    /// No degraded event before this instant.
    quiet_until_ms: i64,
    flaps: Option<Flaps>,
}

impl ComponentState {
    fn step(
        &mut self,
        component: &str,
        bad: Option<Severity>,
        now: i64,
        hold_until_ms: i64,
    ) -> Option<HealthTransition> {
        self.unavailable = match bad {
            Some(Severity::Unavailable) => self.unavailable + 1,
            _ => 0,
        };
        match (self.episode, bad) {
            (None, None) => {
                self.bad = 0;
                None
            }
            (None, Some(_)) => self.bad_sample(component, now, hold_until_ms),
            (Some(mut episode), Some(_)) => {
                episode.good = 0;
                let escalates =
                    episode.severity == Severity::Degraded && self.unavailable >= BAD_SAMPLES;
                if escalates {
                    episode.severity = Severity::Unavailable;
                }
                self.episode = Some(episode);
                (escalates && episode.reported).then(|| HealthTransition::Degraded {
                    component: component.to_owned(),
                    severity: Severity::Unavailable,
                    since_ms: episode.since_ms,
                    escalated: true,
                })
            }
            (Some(mut episode), None) => {
                if episode.good == 0 {
                    episode.good_since_ms = now;
                }
                episode.good += 1;
                if episode.good < GOOD_SAMPLES {
                    self.episode = Some(episode);
                    return None;
                }
                self.episode = None;
                self.recovered(component, episode)
            }
        }
    }

    fn bad_sample(
        &mut self,
        component: &str,
        now: i64,
        hold_until_ms: i64,
    ) -> Option<HealthTransition> {
        if self.bad == 0 {
            self.bad_since_ms = now;
        }
        self.bad += 1;
        if self.bad < BAD_SAMPLES {
            return None;
        }
        self.bad = 0;
        let severity = if self.unavailable >= BAD_SAMPLES {
            Severity::Unavailable
        } else {
            Severity::Degraded
        };
        let damped = now < self.quiet_until_ms;
        let starting = now < hold_until_ms;
        let reported = !damped && !starting;
        self.episode = Some(Episode {
            since_ms: self.bad_since_ms,
            severity,
            reported,
            startup_held: !damped && starting,
            good: 0,
            good_since_ms: 0,
        });
        if !reported {
            return None;
        }
        self.quiet_until_ms = now + DAMPING_MS;
        Some(HealthTransition::Degraded {
            component: component.to_owned(),
            severity,
            since_ms: self.bad_since_ms,
            escalated: false,
        })
    }

    fn recovered(&mut self, component: &str, episode: Episode) -> Option<HealthTransition> {
        if !episode.reported {
            if episode.startup_held {
                return None;
            }
            self.flaps = Some(Flaps::add(self.flaps, &episode));
            return None;
        }
        Some(Flaps::add(self.flaps.take(), &episode).into_transition(component))
    }

    /// Reports what damping or the startup delay held back once both are over.
    fn expire(
        &mut self,
        component: &str,
        now: i64,
        hold_until_ms: i64,
    ) -> Option<HealthTransition> {
        if now < self.quiet_until_ms {
            return None;
        }
        match self.episode {
            Some(episode) if !episode.reported && now < hold_until_ms => None,
            Some(mut episode) if !episode.reported => {
                episode.reported = true;
                self.episode = Some(episode);
                self.quiet_until_ms = now + DAMPING_MS;
                Some(HealthTransition::Degraded {
                    component: component.to_owned(),
                    severity: episode.severity,
                    since_ms: episode.since_ms,
                    escalated: false,
                })
            }
            Some(_) => None,
            None => self
                .flaps
                .take()
                .map(|flaps| flaps.into_transition(component)),
        }
    }

    fn restart(&mut self) {
        self.bad = 0;
        self.unavailable = 0;
        if let Some(episode) = self.episode.as_mut() {
            episode.good = 0;
        }
    }
}

/// Per-component hysteresis, grace and flap damping over health samples.
#[derive(Debug)]
pub struct HealthTracker {
    components: HashMap<String, ComponentState>,
    grace_until_ms: i64,
    hold_until_ms: i64,
    paused: bool,
}

impl HealthTracker {
    /// A tracker for collection that started at `now`.
    pub fn new(now: i64) -> Self {
        Self {
            components: HashMap::new(),
            grace_until_ms: now + GRACE_MS,
            hold_until_ms: now + STARTUP_DELAY_MS,
            paused: false,
        }
    }

    /// While paused every sample is ignored; leaving the pause restarts the
    /// grace period, the startup delay and every streak, since collectors were
    /// restarted.
    pub fn set_paused(&mut self, paused: bool, now: i64) {
        if self.paused && !paused {
            self.grace_until_ms = now + GRACE_MS;
            self.hold_until_ms = now + STARTUP_DELAY_MS;
            self.components
                .values_mut()
                .for_each(ComponentState::restart);
        }
        self.paused = paused;
    }

    pub fn observe(
        &mut self,
        component: &str,
        sample: Sample,
        now: i64,
    ) -> Option<HealthTransition> {
        if self.paused {
            return None;
        }
        let in_grace = now < self.grace_until_ms;
        let reading = match sample {
            Sample::Healthy | Sample::Unsupported => Some(None),
            Sample::Degraded => Some(Some(Severity::Degraded)),
            Sample::Unavailable => Some(Some(Severity::Unavailable)),
            Sample::Starting | Sample::Stopped if in_grace => None,
            // Still not running long after a start: no data is produced.
            Sample::Starting | Sample::Stopped => Some(Some(Severity::Unavailable)),
        };
        let hold = self.hold_until_ms;
        let state = self.components.entry(component.to_owned()).or_default();
        reading
            .and_then(|bad| state.step(component, bad, now, hold))
            .or_else(|| state.expire(component, now, hold))
    }
}

pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// Polls every [`HealthSource`] and reports transitions until shutdown.
pub struct ServiceHealthMonitor {
    state: Arc<AgentState>,
    sources: Vec<Arc<dyn HealthSource>>,
    events: AgentServiceEvents,
    interval: Duration,
    clock: Clock,
}

impl ServiceHealthMonitor {
    /// Watches the collectors in `state`'s registry and follows its pause.
    pub fn new(state: Arc<AgentState>, events: AgentServiceEvents) -> Self {
        let registry: Arc<dyn HealthSource> = state.registry().clone();
        Self {
            state,
            sources: vec![registry],
            events,
            interval: POLL_INTERVAL,
            clock: Arc::new(uplink_core::time::now_unix_ms),
        }
    }

    pub fn with_source(mut self, source: Arc<dyn HealthSource>) -> Self {
        self.sources.push(source);
        self
    }

    #[cfg(test)]
    fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    /// Runs until `shutdown`; cancel it before collectors are stopped so
    /// the stop itself is never sampled.
    pub async fn run(self, shutdown: CancellationToken) {
        let mut tracker = HealthTracker::new((self.clock)());
        let mut ticks = tokio::time::interval_at(Instant::now() + self.interval, self.interval);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => break,
                _ = ticks.tick() => {}
            }
            let now = (self.clock)();
            tracker.set_paused(self.state.is_paused(), now);
            for source in &self.sources {
                for (component, health) in source.readings() {
                    if let Some(change) = tracker.observe(&component, Sample::of(&health), now) {
                        self.events.record_health(&change, now);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use parking_lot::Mutex;
    use tokio::sync::mpsc;
    use uplink_collectors::service::{MemorySettingsStore, SettingsStore};
    use uplink_core::collector::PrivilegeMode;
    use uplink_proto::events::field;

    use super::*;
    use crate::events::{EventDraft, EventSink};

    const STEP: i64 = 10_000;
    const T0: i64 = 1_800_000_000_000;
    const C: &str = "resources.fake";

    /// Feeds one component a sample every [`STEP`].
    struct Driver {
        tracker: HealthTracker,
        now: i64,
    }

    impl Driver {
        /// Past the startup grace and delay, so every sample counts.
        fn settled() -> Self {
            Self {
                tracker: HealthTracker::new(T0 - STARTUP_DELAY_MS),
                now: T0,
            }
        }

        fn starting() -> Self {
            Self {
                tracker: HealthTracker::new(T0),
                now: T0,
            }
        }

        fn feed(&mut self, sample: Sample, count: u32) -> Vec<HealthTransition> {
            (0..count)
                .filter_map(|_| {
                    let change = self.tracker.observe(C, sample, self.now);
                    self.now += STEP;
                    change
                })
                .collect()
        }

        fn at(&self, sample_index: i64) -> i64 {
            T0 + sample_index * STEP
        }

        /// Feeds `sample` until `until`, which no sample may reach.
        fn feed_until(&mut self, sample: Sample, until: i64) -> Vec<HealthTransition> {
            self.feed(sample, ((until - self.now) / STEP) as u32)
        }
    }

    fn degraded(severity: Severity, since_ms: i64, escalated: bool) -> HealthTransition {
        HealthTransition::Degraded {
            component: C.into(),
            severity,
            since_ms,
            escalated,
        }
    }

    fn recovered(severity: Severity, since_ms: i64, until_ms: i64, times: u32) -> HealthTransition {
        HealthTransition::Recovered {
            component: C.into(),
            severity,
            since_ms,
            duration_ms: until_ms - since_ms,
            times,
        }
    }

    #[test]
    fn three_bad_samples_degrade_and_a_good_one_resets_the_streak() {
        let mut d = Driver::settled();
        assert!(d.feed(Sample::Degraded, 2).is_empty());
        assert!(d.feed(Sample::Healthy, 1).is_empty());
        assert!(d.feed(Sample::Degraded, 2).is_empty());
        assert_eq!(
            d.feed(Sample::Degraded, 1),
            [degraded(Severity::Degraded, d.at(3), false)]
        );
        assert!(d.feed(Sample::Degraded, 10).is_empty());
    }

    #[test]
    fn six_good_samples_recover_with_since_and_duration() {
        let mut d = Driver::settled();
        d.feed(Sample::Degraded, 3);
        assert!(d.feed(Sample::Healthy, 5).is_empty());
        assert!(
            d.feed(Sample::Degraded, 1).is_empty(),
            "resets the good streak"
        );
        assert!(d.feed(Sample::Healthy, 5).is_empty());
        let good_since = d.at(9);
        assert_eq!(
            d.feed(Sample::Healthy, 1),
            [recovered(Severity::Degraded, d.at(0), good_since, 1)]
        );
        assert!(d.feed(Sample::Healthy, 10).is_empty());
    }

    #[test]
    fn lifecycle_samples_are_ignored_only_during_the_startup_grace() {
        let mut d = Driver::starting();
        assert!(d.feed(Sample::Starting, 3).is_empty());
        assert!(d.feed(Sample::Stopped, 3).is_empty());
        assert_eq!(d.now, T0 + GRACE_MS);
        assert!(d.feed(Sample::Starting, 3).is_empty());
        assert!(d
            .feed_until(Sample::Starting, T0 + STARTUP_DELAY_MS)
            .is_empty());
        assert_eq!(
            d.feed(Sample::Starting, 1),
            [degraded(Severity::Unavailable, d.at(6), false)],
            "still starting after the grace counts as unavailable, reported once the delay ends"
        );
    }

    #[test]
    fn a_degradation_that_clears_within_the_startup_delay_emits_nothing() {
        let mut d = Driver::starting();
        assert!(d.feed(Sample::Degraded, 5).is_empty());
        assert!(d.feed(Sample::Healthy, 6).is_empty());
        assert!(d
            .feed_until(Sample::Healthy, T0 + STARTUP_DELAY_MS)
            .is_empty());
        assert!(
            d.feed(Sample::Healthy, 100).is_empty(),
            "no recovered event either"
        );
        assert_eq!(
            d.feed(Sample::Degraded, 3).len(),
            1,
            "after the delay a new degradation reports at once"
        );
    }

    #[test]
    fn a_fault_still_present_when_the_startup_delay_ends_is_reported_once_from_its_first_sample() {
        let mut d = Driver::starting();
        assert!(d.feed(Sample::Degraded, 3).is_empty());
        assert!(d
            .feed_until(Sample::Degraded, T0 + STARTUP_DELAY_MS)
            .is_empty());
        assert_eq!(
            d.feed(Sample::Degraded, 1),
            [degraded(Severity::Degraded, T0, false)]
        );
        assert!(d.feed(Sample::Degraded, 10).is_empty());
        let good_since = d.now;
        assert_eq!(
            d.feed(Sample::Healthy, 6),
            [recovered(Severity::Degraded, T0, good_since, 1)]
        );
    }

    #[test]
    fn a_fault_that_starts_just_before_the_delay_ends_reports_when_it_has_lasted() {
        let mut d = Driver::starting();
        assert!(d
            .feed_until(Sample::Healthy, T0 + STARTUP_DELAY_MS - 2 * STEP)
            .is_empty());
        let first_bad = d.now;
        assert!(d.feed(Sample::Degraded, 2).is_empty());
        assert_eq!(
            d.feed(Sample::Degraded, 1),
            [degraded(Severity::Degraded, first_bad, false)]
        );
    }

    #[test]
    fn nothing_is_observed_while_paused_and_resuming_restarts_the_grace() {
        let mut d = Driver::settled();
        d.feed(Sample::Degraded, 2);
        d.tracker.set_paused(true, d.now);
        assert!(d.feed(Sample::Stopped, 20).is_empty());
        assert!(d.feed(Sample::Unavailable, 20).is_empty());
        let resumed_at = d.now;
        d.tracker.set_paused(false, d.now);
        assert!(
            d.feed(Sample::Degraded, 1).is_empty(),
            "the streak from before the pause is gone"
        );
        assert!(d.feed(Sample::Starting, 5).is_empty());
        assert!(d.feed(Sample::Healthy, 1).is_empty());
        let first_bad = d.now;
        assert!(
            d.feed(Sample::Starting, 3).is_empty(),
            "the startup delay restarts on resume"
        );
        assert!(d
            .feed_until(Sample::Starting, resumed_at + STARTUP_DELAY_MS)
            .is_empty());
        assert_eq!(
            d.feed(Sample::Starting, 1),
            [degraded(Severity::Unavailable, first_bad, false)]
        );
    }

    #[test]
    fn a_fault_that_clears_within_the_delay_after_a_resume_emits_nothing() {
        let mut d = Driver::settled();
        d.tracker.set_paused(true, d.now);
        d.feed(Sample::Healthy, 5);
        d.tracker.set_paused(false, d.now);
        assert!(d.feed(Sample::Degraded, 4).is_empty());
        assert!(d.feed(Sample::Healthy, 60).is_empty());
    }

    #[test]
    fn a_reason_change_while_degraded_emits_nothing() {
        let mut d = Driver::settled();
        let first = Sample::of(&CollectorHealth::Degraded { reason: "a".into() });
        let second = Sample::of(&CollectorHealth::Degraded { reason: "b".into() });
        assert_eq!(first, second);
        assert_eq!(d.feed(first, 3).len(), 1);
        assert!(d.feed(second, 3).is_empty());
        assert!(d.feed(first, 3).is_empty());
    }

    #[test]
    fn escalating_to_unavailable_emits_once() {
        let mut d = Driver::settled();
        d.feed(Sample::Degraded, 3);
        assert!(d.feed(Sample::Unavailable, 2).is_empty());
        assert_eq!(
            d.feed(Sample::Unavailable, 1),
            [degraded(Severity::Unavailable, T0, true)]
        );
        assert!(d.feed(Sample::Unavailable, 5).is_empty());
        assert!(d.feed(Sample::Degraded, 3).is_empty());
        assert!(d.feed(Sample::Unavailable, 5).is_empty());
        let good_since = d.now;
        assert_eq!(
            d.feed(Sample::Healthy, 6),
            [recovered(Severity::Unavailable, T0, good_since, 1)]
        );
    }

    #[test]
    fn severity_needs_three_unavailable_samples_in_a_row() {
        let mut d = Driver::settled();
        d.feed(Sample::Degraded, 2);
        assert_eq!(
            d.feed(Sample::Unavailable, 1),
            [degraded(Severity::Degraded, T0, false)]
        );

        let mut d = Driver::settled();
        assert_eq!(
            d.feed(Sample::Unavailable, 3),
            [degraded(Severity::Unavailable, T0, false)]
        );
    }

    #[test]
    fn a_flap_inside_the_window_is_held_back_and_counted_at_the_window_end() {
        let mut d = Driver::settled();
        assert_eq!(d.feed(Sample::Degraded, 3).len(), 1);
        assert_eq!(d.feed(Sample::Healthy, 6).len(), 1);
        let flap_since = d.now;
        assert!(d.feed(Sample::Degraded, 3).is_empty());
        assert!(d.feed(Sample::Healthy, 6).is_empty());
        assert!(d.feed(Sample::Unavailable, 3).is_empty());
        let second_until = d.now;
        assert!(d.feed(Sample::Healthy, 6).is_empty());

        // The window opened with the first degraded event, at sample 2.
        let window_end = d.at(2) + DAMPING_MS;
        let quiet = ((window_end - d.now) / STEP) as u32;
        assert!(d.feed(Sample::Healthy, quiet).is_empty());
        assert_eq!(
            d.feed(Sample::Healthy, 1),
            [recovered(
                Severity::Unavailable,
                flap_since,
                second_until,
                2
            )]
        );
        assert!(d.feed(Sample::Healthy, 100).is_empty());
    }

    #[test]
    fn a_held_back_degradation_still_bad_at_the_window_end_is_reported_then_counted() {
        let mut d = Driver::settled();
        d.feed(Sample::Degraded, 3);
        d.feed(Sample::Healthy, 6);
        let flap_since = d.now;
        assert!(d.feed(Sample::Degraded, 3).is_empty());
        assert!(d.feed(Sample::Healthy, 6).is_empty());
        let held_since = d.now;
        let window_end = d.at(2) + DAMPING_MS;
        let quiet = ((window_end - d.now) / STEP) as u32;
        assert!(d.feed(Sample::Degraded, quiet).is_empty());
        assert_eq!(
            d.feed(Sample::Degraded, 1),
            [degraded(Severity::Degraded, held_since, false)]
        );
        let good_since = d.now;
        assert_eq!(
            d.feed(Sample::Healthy, 6),
            [recovered(Severity::Degraded, flap_since, good_since, 2)]
        );
    }

    #[test]
    fn at_most_one_degraded_event_per_window() {
        let mut d = Driver::settled();
        let mut degraded_events = 0;
        while d.now < T0 + DAMPING_MS {
            degraded_events += d
                .feed(Sample::Degraded, 3)
                .into_iter()
                .chain(d.feed(Sample::Healthy, 6))
                .filter(|change| matches!(change, HealthTransition::Degraded { .. }))
                .count();
        }
        assert_eq!(degraded_events, 1);
    }

    #[test]
    fn lifecycle_reasons_map_to_stopped() {
        let unavailable = |reason: &str| CollectorHealth::Unavailable {
            reason: reason.into(),
        };
        assert_eq!(Sample::of(&unavailable("not started")), Sample::Stopped);
        assert_eq!(Sample::of(&unavailable("stopped")), Sample::Stopped);
        assert_eq!(Sample::of(&unavailable("no source")), Sample::Unavailable);
        assert_eq!(Sample::of(&CollectorHealth::Starting), Sample::Starting);
        assert_eq!(Sample::of(&CollectorHealth::Healthy), Sample::Healthy);
        assert_eq!(
            Sample::of(&CollectorHealth::unsupported("no eBPF")),
            Sample::Unsupported
        );
    }

    #[test]
    fn an_unsupported_component_never_emits_but_a_fault_after_it_still_does() {
        let mut d = Driver::starting();
        assert!(d
            .feed_until(Sample::Unsupported, T0 + STARTUP_DELAY_MS)
            .is_empty());
        assert!(
            d.feed(Sample::Unsupported, 100).is_empty(),
            "unsupported by design is never degraded"
        );
        let bad_since = d.now;
        assert_eq!(
            d.feed(Sample::Degraded, 3),
            [degraded(Severity::Degraded, bad_since, false)]
        );
        let good_since = d.now;
        assert_eq!(
            d.feed(Sample::Unsupported, 6),
            [recovered(Severity::Degraded, bad_since, good_since, 1)],
            "unsupported counts as good"
        );
    }

    #[derive(Default)]
    struct FakeSource(Mutex<Vec<(String, CollectorHealth)>>);

    impl FakeSource {
        fn set(&self, health: CollectorHealth) {
            *self.0.lock() = vec![(C.into(), health)];
        }
    }

    impl HealthSource for FakeSource {
        fn readings(&self) -> Vec<(String, CollectorHealth)> {
            self.0.lock().clone()
        }
    }

    fn monitor(
        source: Arc<FakeSource>,
    ) -> (
        ServiceHealthMonitor,
        Arc<AgentState>,
        mpsc::Receiver<EventDraft>,
    ) {
        let (sink, rx) = EventSink::channel(16);
        let settings: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        let state = Arc::new(AgentState::new(
            Arc::new(CollectorRegistry::new()),
            PrivilegeMode::Privileged,
        ));
        let started = Instant::now();
        let clock: Clock = Arc::new(move || T0 + started.elapsed().as_millis() as i64);
        let monitor =
            ServiceHealthMonitor::new(state.clone(), AgentServiceEvents::new(settings, sink))
                .with_source(source)
                .with_clock(clock);
        (monitor, state, rx)
    }

    fn statuses(rx: &mut mpsc::Receiver<EventDraft>) -> Vec<String> {
        std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|draft| {
                draft
                    .fields
                    .iter()
                    .find(|f| f.key == field::SERVICE_STATUS)
                    .map(|f| f.value.clone())
            })
            .collect()
    }

    #[tokio::test(start_paused = true)]
    async fn the_monitor_reports_a_lasting_fault_but_not_a_slow_start() {
        let source = Arc::new(FakeSource::default());
        source.set(CollectorHealth::Starting);
        let (monitor, _state, mut rx) = monitor(source.clone());
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(monitor.run(shutdown.clone()));

        tokio::time::sleep(Duration::from_secs(55)).await;
        assert!(statuses(&mut rx).is_empty());
        source.set(CollectorHealth::Degraded {
            reason: "store refused the batch".into(),
        });
        tokio::time::sleep(Duration::from_secs(200)).await;
        assert!(
            statuses(&mut rx).is_empty(),
            "held back by the startup delay"
        );
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(statuses(&mut rx), ["degraded"]);
        source.set(CollectorHealth::Healthy);
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(statuses(&mut rx), ["recovered"]);

        shutdown.cancel();
        task.await.expect("monitor ends on shutdown");
    }

    #[tokio::test(start_paused = true)]
    async fn the_monitor_ignores_an_unsupported_component_past_the_startup_delay() {
        let source = Arc::new(FakeSource::default());
        source.set(CollectorHealth::unsupported(
            "no host change sources on this platform",
        ));
        let (monitor, _state, mut rx) = monitor(source.clone());
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(monitor.run(shutdown.clone()));

        tokio::time::sleep(Duration::from_secs(600)).await;
        assert!(statuses(&mut rx).is_empty());
        source.set(CollectorHealth::Degraded {
            reason: "baseline not saved".into(),
        });
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(statuses(&mut rx), ["degraded"]);

        shutdown.cancel();
        task.await.expect("monitor ends on shutdown");
    }

    #[tokio::test(start_paused = true)]
    async fn the_monitor_is_silent_while_paused_and_after_shutdown() {
        let source = Arc::new(FakeSource::default());
        source.set(CollectorHealth::Unavailable {
            reason: "stopped".into(),
        });
        let (monitor, state, mut rx) = monitor(source.clone());
        state.set_paused(true);
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(monitor.run(shutdown.clone()));
        tokio::time::sleep(Duration::from_secs(300)).await;
        assert!(statuses(&mut rx).is_empty());

        shutdown.cancel();
        task.await.expect("monitor ends on shutdown");
        state.set_paused(false);
        tokio::time::sleep(Duration::from_secs(300)).await;
        assert!(statuses(&mut rx).is_empty());
    }
}
