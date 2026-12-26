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
//! needs no timer.
//!
//! ## Failed saves
//!
//! A transition whose row could not be written is kept and applied again at
//! the next input, because most conditions are reported only once.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use parking_lot::{Mutex, RwLock};
use uplink_core::action::Action;
use uplink_proto::alerts::{AlertContext, QuietHours, Rule, Severity};
use uplink_proto::query::UnixMs;

use crate::alerts::engine::{Transition, TransitionKind};
use crate::alerts::local_clock::LocalClock;
use crate::alerts::persistence::{AlertsPersistence, PersistenceError};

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

#[derive(Debug, Default, Clone)]
struct ContextState {
    open: Option<OpenAlert>,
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
}

impl<P: AlertsPersistence> LifecycleManager<P> {
    pub fn new(persistence: Arc<P>, quiet_hours: QuietHours, clock: Arc<LocalClock>) -> Self {
        Self {
            persistence,
            quiet_hours: RwLock::new(quiet_hours),
            clock,
            contexts: RwLock::new(HashMap::new()),
            unsaved: Mutex::new(Vec::new()),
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
            .is_some_and(|until| ts_unix_ms < until)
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
            let contexts = self.contexts.read();
            if let Some(state) = contexts.get(&key) {
                if transition.pairs_with_resolve && state.open.is_some() {
                    return Ok(None); // dedup: already firing.
                }
                if let Some(last) = state.last_fired_unix_ms {
                    if within_cooldown(last, transition.ts_unix_ms, rule.cooldown_secs) {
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
        let open = self
            .contexts
            .read()
            .get(&key)
            .and_then(|state| state.open.clone());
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

fn within_cooldown(last_unix_ms: UnixMs, now_unix_ms: UnixMs, cooldown_secs: u64) -> bool {
    let elapsed_ms = now_unix_ms.saturating_sub(last_unix_ms).max(0);
    let cooldown_ms = i64::try_from(cooldown_secs.saturating_mul(1000)).unwrap_or(i64::MAX);
    elapsed_ms < cooldown_ms
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::test_support::InMemoryPersistence;
    use uplink_proto::alerts::{Comparison, RuleKind};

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
