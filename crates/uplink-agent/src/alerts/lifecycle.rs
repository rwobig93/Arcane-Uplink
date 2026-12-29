//! Alert lifecycle: turns [`crate::alerts::engine::Transition`]s into
//! persisted `alerts` rows plus `Action`s to dispatch, applying dedup,
//! cooldown and quiet hours.
//!
//! ## State
//!
//! Kept per `dedup_key`, which names the rule, the thing it watches and the
//! condition (see `engine`'s module docs), so conditions of one target never
//! share a cooldown or an open alert. [`OpenAlert`] ties the state to its
//! saved row; it exists only for a transition with
//! `pairs_with_resolve == true`, between its `Fired` and its `Resolved`, and
//! is rebuilt from the unresolved rows at start.
//!
//! ## Dedup
//!
//! A paired `Fired` whose context is already open is dropped - the engine
//! normally never emits one (see its state machine), but after a restart a
//! continuing problem is reported again. Fire-only transitions
//! (`pairs_with_resolve == false`, e.g. install events) are never open:
//! every occurrence is a genuinely new event, gated only by cooldown below.
//!
//! ## Cooldown
//!
//! `rule.cooldown_secs` is the minimum time between two `Fired`s of the same
//! `dedup_key`, measured from the previous fire (not the previous resolve) -
//! this directly bounds "resolves and immediately re-fires" churn as well as
//! repeated fire-only occurrences (e.g. a noisy hop failure).
//!
//! A problem that ends and returns inside the cooldown is reported only once,
//! so its `Fired` is held rather than dropped. Its end drops it; otherwise it
//! is applied as a new alert once the cooldown is over, at that time, so
//! quiet hours and snoozes are those of the moment it is raised.
//! [`LifecycleManager::held_schedule`] tells when that is next due.
//!
//! ## Quiet hours
//!
//! Suppresses `Action` dispatch only: the alert row is always written
//! (`AlertRecord::notifications_suppressed = true`), so history/UI review
//! isn't lost - only the notification is skipped for both `Fired` and
//! `Resolved` transitions that land inside the window.
//!
//! The window is evaluated in agent-local time through
//! [`crate::alerts::local_clock::LocalClock`], so DST transitions apply per
//! transition timestamp.
//!
//! ## Acknowledgement and snooze
//!
//! Like quiet hours they suppress dispatch only. An acknowledgement belongs
//! to one open alert and ends with it; acknowledging a fire-only alert marks
//! its row and mutes nothing. A snooze belongs to the `dedup_key` and lasts
//! until its deadline, compared with each transition's timestamp so expiry
//! needs no timer of its own.
//!
//! ## Failed saves
//!
//! A transition whose row could not be written is kept and applied again at
//! the next input, because most conditions are reported only once.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use parking_lot::{Mutex, RwLock};
use tokio::sync::watch;
use uplink_core::action::Action;
use uplink_proto::alerts::{AlertContext, QuietHours, Rule, Severity};
use uplink_proto::query::UnixMs;

use crate::alerts::engine::{Transition, TransitionKind};
use crate::alerts::local_clock::LocalClock;
use crate::alerts::persistence::{AlertsPersistence, PersistenceError};

/// How far ahead of now a time can be and still come from this clock. A later
/// one was taken while the clock was ahead and must not mute anything.
pub(super) const CLOCK_SLACK_MS: i64 = 60_000;

/// The longest snooze the app offers, 14 days, and a day of slack. A deadline
/// further away was set while the clock was ahead.
const MAX_SNOOZE_MS: i64 = 15 * 86_400_000;

/// Transitions kept for another attempt while the store refuses writes.
const MAX_UNSAVED: usize = 512;

/// What a lifecycle transition means for notifiers/audit, once dedup,
/// cooldown and quiet hours have already been applied.
#[derive(Debug, Clone, PartialEq)]
pub struct AlertEvent {
    pub alert_id: i64,
    pub rule_id: String,
    pub rule_name: String,
    pub severity: Severity,
    pub resolved: bool,
    pub summary: String,
    pub details: BTreeMap<String, String>,
    pub ts_unix_ms: UnixMs,
}

/// Result of running one `Transition` through [`LifecycleManager::apply`].
/// The alert row named by `event.alert_id` was always written; `actions` is
/// empty exactly when the notification was suppressed.
#[derive(Debug, Clone, PartialEq)]
pub struct LifecycleOutcome {
    pub event: AlertEvent,
    pub actions: Vec<Action>,
}

/// A saved alert whose condition has not reported its end yet.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenAlert {
    pub alert_id: i64,
    pub rule_id: String,
    pub dedup_key: String,
    pub details: BTreeMap<String, String>,
    pub acknowledged: bool,
    /// Its end is recorded but not notified.
    pub clear_quietly: bool,
}

impl OpenAlert {
    /// The alert `transition` would open, before it has a saved row.
    pub fn unsaved(transition: &Transition) -> Self {
        Self {
            alert_id: 0,
            rule_id: transition.rule_id.clone(),
            dedup_key: transition.dedup_key.clone(),
            details: transition.details.clone(),
            acknowledged: false,
            clear_quietly: false,
        }
    }
}

/// When the alerts held back by a cooldown need attention next.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HeldSchedule {
    /// Changes whenever an alert is held, raised or dropped.
    pub revision: u64,
    pub next_due_unix_ms: Option<UnixMs>,
}

#[derive(Debug, Clone)]
struct HeldAlert {
    transition: Transition,
    due_unix_ms: UnixMs,
    /// Earliest time to raise it, whatever its cooldown becomes.
    not_before_unix_ms: UnixMs,
    /// Since when it is held.
    held_unix_ms: UnixMs,
}

impl HeldAlert {
    /// Due as well once the clock is back before the time it was held, since
    /// the due time then means nothing.
    fn is_due(&self, now_unix_ms: UnixMs) -> bool {
        self.due_unix_ms <= now_unix_ms || is_ahead(self.held_unix_ms, now_unix_ms)
    }
}

#[derive(Debug, Default, Clone)]
struct ContextState {
    open: Option<OpenAlert>,
    /// Never set together with `open`.
    held: Option<HeldAlert>,
    last_fired_unix_ms: Option<UnixMs>,
    snoozed_until_unix_ms: Option<UnixMs>,
}

/// Owns per-`dedup_key` lifecycle state and quiet hours, and drives
/// [`AlertsPersistence`]. One instance per agent process, shared behind
/// `Arc` by [`crate::alerts::AlertsPillar`].
pub struct LifecycleManager<P> {
    persistence: Arc<P>,
    quiet_hours: RwLock<QuietHours>,
    clock: Arc<LocalClock>,
    contexts: RwLock<HashMap<String, ContextState>>,
    /// Oldest first.
    unsaved: Mutex<Vec<Transition>>,
    held_schedule: watch::Sender<HeldSchedule>,
}

impl<P: AlertsPersistence> LifecycleManager<P> {
    pub fn new(persistence: Arc<P>, quiet_hours: QuietHours, clock: Arc<LocalClock>) -> Self {
        Self {
            persistence,
            quiet_hours: RwLock::new(quiet_hours),
            clock,
            contexts: RwLock::new(HashMap::new()),
            unsaved: Mutex::new(Vec::new()),
            held_schedule: watch::channel(HeldSchedule::default()).0,
        }
    }

    pub fn set_quiet_hours(&self, quiet_hours: QuietHours) {
        *self.quiet_hours.write() = quiet_hours;
    }

    pub fn quiet_hours(&self) -> QuietHours {
        *self.quiet_hours.read()
    }

    /// Stops notifications for `alert_id` until it clears. Does nothing
    /// unless it is the open alert of `dedup_key`.
    pub fn acknowledge(&self, alert_id: i64, dedup_key: &str) {
        if let Some(open) = self
            .contexts
            .write()
            .get_mut(dedup_key)
            .and_then(|state| state.open.as_mut())
            .filter(|open| open.alert_id == alert_id)
        {
            open.acknowledged = true;
        }
    }

    /// Stops notifications for `dedup_key` before `until_unix_ms`; `None`
    /// clears the snooze.
    pub fn snooze(&self, dedup_key: &str, until_unix_ms: Option<UnixMs>) {
        self.contexts
            .write()
            .entry(dedup_key.to_string())
            .or_default()
            .snoozed_until_unix_ms = until_unix_ms;
    }

    /// Takes over an alert left open by an earlier run, returning the one it
    /// replaces as the open alert of its context.
    pub fn restore_open(&self, alert: OpenAlert) -> Option<OpenAlert> {
        self.contexts
            .write()
            .entry(alert.dedup_key.clone())
            .or_default()
            .open
            .replace(alert)
    }

    /// Takes over when `dedup_key` last fired, so a restart does not end its
    /// cooldown early.
    pub fn restore_last_fired(&self, dedup_key: &str, fired_unix_ms: UnixMs) {
        let mut contexts = self.contexts.write();
        let state = contexts.entry(dedup_key.to_string()).or_default();
        state.last_fired_unix_ms = state.last_fired_unix_ms.max(Some(fired_unix_ms));
    }

    pub fn open_alerts(&self) -> Vec<OpenAlert> {
        self.contexts
            .read()
            .values()
            .filter_map(|state| state.open.clone())
            .collect()
    }

    /// Closes `alerts` without notifying anyone.
    pub async fn close(
        &self,
        alerts: &[OpenAlert],
        ts_unix_ms: UnixMs,
    ) -> Result<(), PersistenceError> {
        let ids: Vec<i64> = alerts.iter().map(|alert| alert.alert_id).collect();
        self.persistence
            .record_many_resolved(&ids, ts_unix_ms)
            .await?;
        let mut contexts = self.contexts.write();
        for alert in alerts {
            if let Some(state) = contexts.get_mut(&alert.dedup_key) {
                state.open = None;
            }
        }
        Ok(())
    }

    /// Follows the alerts held back by a cooldown. Closes with this manager.
    pub fn held_schedule(&self) -> watch::Receiver<HeldSchedule> {
        self.held_schedule.subscribe()
    }

    /// The transitions held back by a cooldown, in no particular order.
    pub fn held(&self) -> Vec<Transition> {
        self.contexts
            .read()
            .values()
            .filter_map(|state| Some(state.held.as_ref()?.transition.clone()))
            .collect()
    }

    /// Holds `transition` again after a restart, until its cooldown is over
    /// but at least until `not_before_unix_ms`. Does nothing for a context
    /// whose alert is open.
    pub fn restore_held(
        &self,
        transition: Transition,
        cooldown_secs: u64,
        now_unix_ms: UnixMs,
        not_before_unix_ms: UnixMs,
    ) {
        let mut contexts = self.contexts.write();
        let state = contexts.entry(transition.dedup_key.clone()).or_default();
        if state.open.is_some() {
            return;
        }
        let cooldown_over = state
            .last_fired_unix_ms
            .map_or(not_before_unix_ms, |last| cooldown_end(last, cooldown_secs));
        state.held = Some(HeldAlert {
            transition,
            due_unix_ms: cooldown_over.max(not_before_unix_ms),
            not_before_unix_ms,
            held_unix_ms: now_unix_ms,
        });
        self.reschedule(&contexts);
    }

    /// Takes the held transitions whose cooldown is over at `now_unix_ms`,
    /// the longest overdue first, restamped to that time.
    pub fn take_due_held(&self, now_unix_ms: UnixMs) -> Vec<Transition> {
        let mut contexts = self.contexts.write();
        let mut due: Vec<HeldAlert> = contexts
            .values_mut()
            .filter_map(|state| state.held.take_if(|held| held.is_due(now_unix_ms)))
            .collect();
        if due.is_empty() {
            return Vec::new();
        }
        self.reschedule(&contexts);
        due.sort_by(|a, b| {
            (a.due_unix_ms, &a.transition.dedup_key).cmp(&(b.due_unix_ms, &b.transition.dedup_key))
        });
        due.into_iter()
            .map(|held| Transition {
                ts_unix_ms: now_unix_ms,
                ..held.transition
            })
            .collect()
    }

    /// Applies changed rules to the held transitions: `cooldown_of` returns
    /// the cooldown of one that is still wanted, in seconds. Returns the ones
    /// dropped.
    pub fn review_held(
        &self,
        mut cooldown_of: impl FnMut(&Transition) -> Option<u64>,
    ) -> Vec<Transition> {
        let mut contexts = self.contexts.write();
        let mut dropped = Vec::new();
        let mut reviewed = false;
        for state in contexts.values_mut() {
            let Some(held) = state.held.as_mut() else {
                continue;
            };
            reviewed = true;
            match cooldown_of(&held.transition) {
                Some(cooldown_secs) => {
                    if let Some(last) = state.last_fired_unix_ms {
                        held.due_unix_ms =
                            cooldown_end(last, cooldown_secs).max(held.not_before_unix_ms);
                    }
                }
                None => dropped.extend(state.held.take().map(|held| held.transition)),
            }
        }
        if reviewed {
            self.reschedule(&contexts);
        }
        dropped
    }

    fn reschedule(&self, contexts: &HashMap<String, ContextState>) {
        let next_due_unix_ms = contexts
            .values()
            .filter_map(|state| Some(state.held.as_ref()?.due_unix_ms))
            .min();
        self.held_schedule.send_modify(|schedule| {
            schedule.revision = schedule.revision.wrapping_add(1);
            schedule.next_due_unix_ms = next_due_unix_ms;
        });
    }

    /// Keeps a transition whose row could not be saved for another attempt.
    pub fn keep_unsaved(&self, transition: Transition) {
        let mut unsaved = self.unsaved.lock();
        if unsaved.len() < MAX_UNSAVED {
            unsaved.push(transition);
        }
    }

    pub fn take_unsaved(&self) -> Vec<Transition> {
        std::mem::take(&mut *self.unsaved.lock())
    }

    /// Drops the unsaved transitions `keep` refuses.
    pub fn retain_unsaved(&self, keep: impl FnMut(&Transition) -> bool) {
        self.unsaved.lock().retain(keep);
    }

    fn snoozed(&self, dedup_key: &str, ts_unix_ms: UnixMs) -> bool {
        self.contexts
            .read()
            .get(dedup_key)
            .and_then(|state| state.snoozed_until_unix_ms)
            .is_some_and(|until| {
                ts_unix_ms < until && until.saturating_sub(ts_unix_ms) <= MAX_SNOOZE_MS
            })
    }

    fn in_quiet_hours(&self, ts_unix_ms: UnixMs) -> bool {
        self.quiet_hours
            .read()
            .contains(self.clock.minute_of_day(ts_unix_ms))
    }

    pub async fn apply(
        &self,
        rule: &Rule,
        transition: Transition,
    ) -> Result<Option<LifecycleOutcome>, PersistenceError> {
        match transition.kind {
            TransitionKind::Fired => self.apply_fired(rule, transition).await,
            TransitionKind::Resolved => self.apply_resolved(rule, transition).await,
        }
    }

    async fn apply_fired(
        &self,
        rule: &Rule,
        transition: Transition,
    ) -> Result<Option<LifecycleOutcome>, PersistenceError> {
        let key = transition.dedup_key.clone();
        {
            let mut contexts = self.contexts.write();
            if let Some(state) = contexts.get_mut(&key) {
                if transition.pairs_with_resolve && state.open.is_some() {
                    return Ok(None); // dedup: already firing.
                }
                if let Some(last) = state.last_fired_unix_ms {
                    if within_cooldown(last, transition.ts_unix_ms, rule.cooldown_secs) {
                        if transition.pairs_with_resolve {
                            state.held = Some(HeldAlert {
                                due_unix_ms: cooldown_end(last, rule.cooldown_secs),
                                not_before_unix_ms: UnixMs::MIN,
                                held_unix_ms: transition.ts_unix_ms,
                                transition,
                            });
                            self.reschedule(&contexts);
                        }
                        return Ok(None); // cooldown.
                    }
                }
            }
        }

        let suppressed =
            self.snoozed(&key, transition.ts_unix_ms) || self.in_quiet_hours(transition.ts_unix_ms);
        let context = AlertContext {
            summary: transition.summary.clone(),
            dedup_key: key.clone(),
            details: transition.details.clone(),
        };
        let alert_id = self
            .persistence
            .record_fired(
                &rule.id,
                rule.severity,
                &context,
                transition.ts_unix_ms,
                suppressed,
                transition.pairs_with_resolve,
            )
            .await?;

        {
            let mut contexts = self.contexts.write();
            let state = contexts.entry(key.clone()).or_default();
            state.last_fired_unix_ms = Some(transition.ts_unix_ms);
            if transition.pairs_with_resolve {
                state.open = Some(OpenAlert {
                    alert_id,
                    rule_id: rule.id.clone(),
                    dedup_key: key,
                    details: transition.details.clone(),
                    acknowledged: false,
                    clear_quietly: false,
                });
                if state.held.take().is_some() {
                    self.reschedule(&contexts);
                }
            }
        }

        let event = AlertEvent {
            alert_id,
            rule_id: rule.id.clone(),
            rule_name: rule.name.clone(),
            severity: rule.severity,
            resolved: false,
            summary: transition.summary,
            details: transition.details,
            ts_unix_ms: transition.ts_unix_ms,
        };
        let actions = notify_actions(rule, suppressed);
        Ok(Some(LifecycleOutcome { event, actions }))
    }

    async fn apply_resolved(
        &self,
        rule: &Rule,
        transition: Transition,
    ) -> Result<Option<LifecycleOutcome>, PersistenceError> {
        let key = transition.dedup_key.clone();
        let open = {
            let mut contexts = self.contexts.write();
            let state = contexts.get_mut(&key);
            let held = state.as_ref().is_some_and(|state| state.held.is_some());
            let open = state.and_then(|state| {
                state.held = None;
                state.open.clone()
            });
            if held {
                self.reschedule(&contexts);
            }
            open
        };
        let Some(open) = open else {
            return Ok(None); // Nothing open for this context - dedup.
        };

        self.persistence
            .record_resolved(open.alert_id, transition.ts_unix_ms)
            .await?;

        // Read again: it may have been acknowledged during the write.
        let open = self
            .contexts
            .write()
            .get_mut(&key)
            .and_then(|state| state.open.take())
            .unwrap_or(open);
        let suppressed = open.acknowledged
            || open.clear_quietly
            || self.snoozed(&key, transition.ts_unix_ms)
            || self.in_quiet_hours(transition.ts_unix_ms);

        let event = AlertEvent {
            alert_id: open.alert_id,
            rule_id: rule.id.clone(),
            rule_name: rule.name.clone(),
            severity: rule.severity,
            resolved: true,
            summary: transition.summary,
            details: transition.details,
            ts_unix_ms: transition.ts_unix_ms,
        };
        let actions = notify_actions(rule, suppressed);
        Ok(Some(LifecycleOutcome { event, actions }))
    }
}

fn notify_actions(rule: &Rule, suppressed: bool) -> Vec<Action> {
    if suppressed {
        return Vec::new();
    }
    rule.channels
        .iter()
        .map(|channel_id| Action::Notify {
            channel_id: channel_id.clone(),
        })
        .collect()
}

fn cooldown_end(last_unix_ms: UnixMs, cooldown_secs: u64) -> UnixMs {
    let cooldown_ms = i64::try_from(cooldown_secs.saturating_mul(1000)).unwrap_or(i64::MAX);
    last_unix_ms.saturating_add(cooldown_ms)
}

fn is_ahead(unix_ms: UnixMs, now_unix_ms: UnixMs) -> bool {
    unix_ms > now_unix_ms.saturating_add(CLOCK_SLACK_MS)
}

fn within_cooldown(last_unix_ms: UnixMs, now_unix_ms: UnixMs, cooldown_secs: u64) -> bool {
    if is_ahead(last_unix_ms, now_unix_ms) {
        return false;
    }
    let elapsed_ms = now_unix_ms.saturating_sub(last_unix_ms).max(0);
    let cooldown_ms = i64::try_from(cooldown_secs.saturating_mul(1000)).unwrap_or(i64::MAX);
    elapsed_ms < cooldown_ms
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::test_support::InMemoryPersistence;
    use uplink_proto::alerts::{Comparison, RuleKind};

    const DAY_MS: i64 = 86_400_000;

    fn rule(cooldown_secs: u64) -> Rule {
        Rule {
            id: "r1".into(),
            name: "Test rule".into(),
            enabled: true,
            severity: Severity::Warning,
            kind: RuleKind::MetricThreshold {
                series: "s".into(),
                comparison: Comparison::Above,
                threshold: 1.0,
                hysteresis: 0.0,
                for_ms: 0,
            },
            channels: vec!["desktop".into()],
            cooldown_secs,
        }
    }

    fn fired(ts: i64) -> Transition {
        Transition {
            rule_id: "r1".into(),
            severity: Severity::Warning,
            kind: TransitionKind::Fired,
            pairs_with_resolve: true,
            dedup_key: "r1".into(),
            summary: "fired".into(),
            details: BTreeMap::new(),
            ts_unix_ms: ts,
        }
    }

    fn resolved(ts: i64) -> Transition {
        Transition {
            kind: TransitionKind::Resolved,
            summary: "resolved".into(),
            ts_unix_ms: ts,
            ..fired(ts)
        }
    }

    #[tokio::test]
    async fn the_schedule_changes_only_when_a_held_alert_does() {
        let manager = manager(Arc::new(InMemoryPersistence::default()));
        let rule = rule(300);
        let schedule = manager.held_schedule();
        manager.apply(&rule, fired(0)).await.unwrap();
        manager.apply(&rule, fired(1_000)).await.unwrap();
        manager.apply(&rule, resolved(2_000)).await.unwrap();
        manager.apply(&rule, fire_only(3_000)).await.unwrap();
        assert_eq!(*schedule.borrow(), HeldSchedule::default(), "no wake-up");

        manager.apply(&rule, fired(4_000)).await.unwrap();
        assert_eq!(schedule.borrow().next_due_unix_ms, Some(300_000));
        assert!(manager.take_due_held(299_999).is_empty());
        assert_eq!(schedule.borrow().revision, 1);

        let due = manager.take_due_held(300_000);
        assert_eq!(due, [fired(300_000)]);
        assert_eq!(schedule.borrow().next_due_unix_ms, None);
        let raised = manager.apply(&rule, due[0].clone()).await.unwrap();
        assert!(!raised.unwrap().actions.is_empty());
    }

    #[tokio::test]
    async fn a_second_fire_while_still_open_is_deduped() {
        let manager = LifecycleManager::new(
            Arc::new(InMemoryPersistence::default()),
            QuietHours::default(),
            Arc::new(LocalClock::utc()),
        );
        let rule = rule(0);
        let first = manager.apply(&rule, fired(0)).await.unwrap();
        assert!(first.is_some());
        let second = manager.apply(&rule, fired(100)).await.unwrap();
        assert!(second.is_none(), "already-open alert must not re-fire");
    }

    #[tokio::test]
    async fn cooldown_suppresses_an_immediate_refire_after_resolving() {
        let manager = LifecycleManager::new(
            Arc::new(InMemoryPersistence::default()),
            QuietHours::default(),
            Arc::new(LocalClock::utc()),
        );
        let rule = rule(300); // 300s cooldown

        manager.apply(&rule, fired(0)).await.unwrap();
        manager.apply(&rule, resolved(1_000)).await.unwrap();

        // Re-fires 10s later - well inside the 300s cooldown.
        let refire = manager.apply(&rule, fired(11_000)).await.unwrap();
        assert!(
            refire.is_none(),
            "cooldown must suppress an immediate re-fire"
        );

        // Re-fires 301s after the *first* fire - outside the cooldown.
        let refire_after_cooldown = manager.apply(&rule, fired(301_000)).await.unwrap();
        assert!(refire_after_cooldown.is_some());
    }

    #[tokio::test]
    async fn quiet_hours_suppress_actions_but_still_record_the_alert() {
        let quiet_hours = QuietHours {
            enabled: true,
            start_minute_of_day: 22 * 60,
            end_minute_of_day: 7 * 60,
        };
        let manager = LifecycleManager::new(
            Arc::new(InMemoryPersistence::default()),
            quiet_hours,
            Arc::new(LocalClock::utc()),
        );
        let rule = rule(0);

        // 1970-01-01T23:30:00Z - inside the overnight window.
        let inside = 23 * 3600 * 1_000 + 30 * 60 * 1_000;
        let outcome = manager.apply(&rule, fired(inside)).await.unwrap().unwrap();
        assert!(
            outcome.actions.is_empty(),
            "quiet hours must suppress dispatch"
        );

        manager
            .apply(&rule, resolved(inside + 1_000))
            .await
            .unwrap();

        // Noon the next "day" (still same rule/context, cooldown 0) - outside
        // the window entirely.
        let outside = 12 * 3600 * 1_000;
        let outcome = manager
            .apply(&rule, fired(outside + 24 * 3600 * 1_000))
            .await
            .unwrap()
            .unwrap();
        assert!(
            !outcome.actions.is_empty(),
            "outside quiet hours the alert must still notify"
        );
    }

    #[tokio::test]
    async fn quiet_hours_follow_the_local_clock_not_utc() {
        let quiet_hours = QuietHours {
            enabled: true,
            start_minute_of_day: 22 * 60,
            end_minute_of_day: 7 * 60,
        };
        let utc_plus_10 = jiff::tz::TimeZone::fixed(jiff::tz::offset(10));
        let manager = LifecycleManager::new(
            Arc::new(InMemoryPersistence::default()),
            quiet_hours,
            Arc::new(LocalClock::fixed(utc_plus_10)),
        );
        // 23:30Z is 09:30 at UTC+10, outside the overnight window.
        let inside_utc_window = 23 * 3600 * 1_000 + 30 * 60 * 1_000;
        let outcome = manager
            .apply(&rule(0), fired(inside_utc_window))
            .await
            .unwrap()
            .unwrap();
        assert!(!outcome.actions.is_empty());
    }

    fn fire_only(ts: i64) -> Transition {
        Transition {
            pairs_with_resolve: false,
            ..fired(ts)
        }
    }

    fn manager(persistence: Arc<InMemoryPersistence>) -> LifecycleManager<InMemoryPersistence> {
        LifecycleManager::new(
            persistence,
            QuietHours::default(),
            Arc::new(LocalClock::utc()),
        )
    }

    #[tokio::test]
    async fn an_acknowledged_open_alert_stays_silent_until_it_clears() {
        let persistence = Arc::new(InMemoryPersistence::default());
        let manager = manager(persistence.clone());
        let rule = rule(0);

        let first = manager.apply(&rule, fired(0)).await.unwrap().unwrap();
        assert!(!first.actions.is_empty());
        manager.acknowledge(first.event.alert_id, "r1");
        let cleared = manager
            .apply(&rule, resolved(1_000))
            .await
            .unwrap()
            .unwrap();
        assert!(
            cleared.actions.is_empty(),
            "an acknowledged alert does not notify when it clears"
        );
        manager.acknowledge(first.event.alert_id, "r1");
        let next = manager.apply(&rule, fired(2_000)).await.unwrap().unwrap();
        assert!(
            !next.actions.is_empty(),
            "the acknowledgement ended with its alert"
        );
        let cleared = manager
            .apply(&rule, resolved(3_000))
            .await
            .unwrap()
            .unwrap();
        assert!(!cleared.actions.is_empty());
    }

    #[tokio::test]
    async fn acknowledging_a_one_off_alert_does_not_mute_the_next() {
        let persistence = Arc::new(InMemoryPersistence::default());
        let manager = manager(persistence.clone());
        let rule = rule(0);

        let first = manager.apply(&rule, fire_only(0)).await.unwrap().unwrap();
        manager.acknowledge(first.event.alert_id, "r1");
        let second = manager
            .apply(&rule, fire_only(1_000))
            .await
            .unwrap()
            .unwrap();
        assert!(!second.actions.is_empty());
        assert!(!persistence.alerts()[1].notifications_suppressed);
    }

    #[tokio::test]
    async fn a_one_off_alert_never_touches_the_open_alert_of_its_context() {
        let persistence = Arc::new(InMemoryPersistence::default());
        let manager = manager(persistence.clone());
        let rule = rule(0);

        let open = manager.apply(&rule, fired(0)).await.unwrap().unwrap();
        manager.apply(&rule, fire_only(1_000)).await.unwrap();
        let cleared = manager
            .apply(&rule, resolved(2_000))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cleared.event.alert_id, open.event.alert_id);
        assert_eq!(persistence.alerts()[0].resolved_unix_ms, Some(2_000));
        assert_eq!(persistence.alerts()[1].resolved_unix_ms, None);
    }

    #[tokio::test]
    async fn a_restored_alert_blocks_its_repeat_and_clears_quietly_when_told_to() {
        let restored = |alert_id: i64, clear_quietly: bool| OpenAlert {
            alert_id,
            rule_id: "r1".into(),
            dedup_key: "r1".into(),
            details: BTreeMap::new(),
            acknowledged: false,
            clear_quietly,
        };
        for clear_quietly in [false, true] {
            let manager = manager(Arc::new(InMemoryPersistence::default()));
            let rule = rule(0);
            assert_eq!(manager.restore_open(restored(7, false)), None);
            let replaced = manager.restore_open(restored(8, clear_quietly));
            assert_eq!(replaced.map(|alert| alert.alert_id), Some(7));

            assert!(manager.apply(&rule, fired(0)).await.unwrap().is_none());
            let cleared = manager.apply(&rule, resolved(1)).await.unwrap().unwrap();
            assert_eq!(cleared.event.alert_id, 8);
            assert_eq!(cleared.actions.is_empty(), clear_quietly);
        }
    }

    #[tokio::test]
    async fn a_restored_cooldown_still_holds_back_a_repeat() {
        let manager = manager(Arc::new(InMemoryPersistence::default()));
        let rule = rule(300);
        manager.restore_last_fired("r1", 10_000);
        manager.restore_last_fired("r1", 5_000);
        let early = manager.apply(&rule, fire_only(309_999)).await.unwrap();
        assert!(early.is_none());
        let late = manager.apply(&rule, fire_only(310_000)).await.unwrap();
        assert!(late.is_some());
    }

    /// A clock that was days ahead and went back must not mute anything.
    #[tokio::test]
    async fn an_alert_from_a_clock_that_was_ahead_does_not_start_a_cooldown() {
        let manager = manager(Arc::new(InMemoryPersistence::default()));
        let rule = rule(300);
        let ahead = 10 * 365 * DAY_MS;
        manager.apply(&rule, fire_only(ahead)).await.unwrap();
        let back = manager.apply(&rule, fire_only(1_000)).await.unwrap();
        assert!(back.is_some_and(|outcome| !outcome.actions.is_empty()));

        let slightly_late = manager.apply(&rule, fire_only(500)).await.unwrap();
        assert!(slightly_late.is_none(), "out of order is still a repeat");
    }

    #[tokio::test]
    async fn a_held_alert_is_raised_once_the_clock_went_back() {
        let manager = manager(Arc::new(InMemoryPersistence::default()));
        let rule = rule(300);
        let ahead = 10 * 365 * DAY_MS;
        manager.apply(&rule, fired(ahead)).await.unwrap();
        manager.apply(&rule, resolved(ahead + 1)).await.unwrap();
        manager.apply(&rule, fired(ahead + 2)).await.unwrap();
        assert!(manager.take_due_held(ahead + 3).is_empty());
        assert_eq!(manager.take_due_held(1_000), [fired(1_000)]);
        let raised = manager.apply(&rule, fired(1_000)).await.unwrap();
        assert!(raised.is_some());
    }

    #[tokio::test]
    async fn a_snooze_set_by_a_clock_that_was_ahead_does_not_mute() {
        let manager = manager(Arc::new(InMemoryPersistence::default()));
        let rule = rule(0);
        manager.snooze("r1", Some(10 * 365 * DAY_MS));
        let outcome = manager.apply(&rule, fire_only(1_000)).await.unwrap();
        assert!(!outcome.unwrap().actions.is_empty());

        manager.snooze("r1", Some(14 * DAY_MS));
        let outcome = manager.apply(&rule, fire_only(1_000)).await.unwrap();
        assert!(outcome.unwrap().actions.is_empty(), "the longest offered");
    }

    #[tokio::test]
    async fn snoozed_contexts_notify_again_after_expiry_or_unsnooze() {
        let persistence = Arc::new(InMemoryPersistence::default());
        let manager = manager(persistence.clone());
        let rule = rule(0);

        manager.snooze("r1", Some(5_000));
        let snoozed = manager
            .apply(&rule, fire_only(1_000))
            .await
            .unwrap()
            .unwrap();
        assert!(
            snoozed.actions.is_empty(),
            "a snoozed context must not notify"
        );
        assert!(persistence.alerts()[0].notifications_suppressed);
        let expired = manager
            .apply(&rule, fire_only(5_000))
            .await
            .unwrap()
            .unwrap();
        assert!(
            !expired.actions.is_empty(),
            "the snooze ends at its deadline"
        );

        manager.snooze("r1", Some(60_000));
        manager.snooze("r1", None);
        let unsnoozed = manager
            .apply(&rule, fire_only(6_000))
            .await
            .unwrap()
            .unwrap();
        assert!(!unsnoozed.actions.is_empty());
    }

    #[tokio::test]
    async fn resolving_a_context_that_never_fired_is_a_no_op() {
        let manager = LifecycleManager::new(
            Arc::new(InMemoryPersistence::default()),
            QuietHours::default(),
            Arc::new(LocalClock::utc()),
        );
        let rule = rule(0);
        let outcome = manager.apply(&rule, resolved(0)).await.unwrap();
        assert!(outcome.is_none());
    }
}
