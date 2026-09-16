//! Alert lifecycle: turns [`crate::alerts::engine::Transition`]s into
//! persisted `alerts` rows plus `Action`s to dispatch, applying dedup,
//! cooldown and quiet hours.
//!
//! ## Dedup
//!
//! A `Transition` with `pairs_with_resolve == true` (e.g. `MetricThreshold`,
//! `EndpointDown`/`EndpointRecovered`) whose context is already "open" (a
//! prior `Fired` with no intervening `Resolved`) is dropped - the alert
//! engine itself is what decided not to emit a duplicate `Fired` in the
//! common case (see `engine`'s state machine), but this is a second,
//! independent guard against re-firing an already-open alert regardless of
//! how the transition was produced. Fire-only transitions
//! (`pairs_with_resolve == false`, e.g. install events) are never "open", so
//! this guard never applies to them - every occurrence is a genuinely new
//! event, gated only by cooldown below.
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
//! Per `dedup_key`, like quiet hours they suppress dispatch only. An
//! acknowledgement lasts until the context resolves; a snooze lasts until its
//! deadline, compared with each transition's timestamp so expiry needs no
//! timer.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use parking_lot::RwLock;
use uplink_core::action::Action;
use uplink_proto::alerts::{AlertContext, QuietHours, Rule, Severity};
use uplink_proto::query::UnixMs;

use crate::alerts::engine::{Transition, TransitionKind};
use crate::alerts::local_clock::LocalClock;
use crate::alerts::persistence::{AlertsPersistence, PersistenceError};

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
/// empty exactly when quiet hours suppressed dispatch.
#[derive(Debug, Clone, PartialEq)]
pub struct LifecycleOutcome {
    pub event: AlertEvent,
    pub actions: Vec<Action>,
}

#[derive(Debug, Default, Clone)]
struct ContextState {
    /// `true` only for `pairs_with_resolve` transitions between their
    /// `Fired` and matching `Resolved`.
    open: bool,
    alert_id: Option<i64>,
    last_fired_unix_ms: Option<UnixMs>,
    acknowledged: bool,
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
}

impl<P: AlertsPersistence> LifecycleManager<P> {
    pub fn new(persistence: Arc<P>, quiet_hours: QuietHours, clock: Arc<LocalClock>) -> Self {
        Self {
            persistence,
            quiet_hours: RwLock::new(quiet_hours),
            clock,
            contexts: RwLock::new(HashMap::new()),
        }
    }

    pub fn set_quiet_hours(&self, quiet_hours: QuietHours) {
        *self.quiet_hours.write() = quiet_hours;
    }

    pub fn quiet_hours(&self) -> QuietHours {
        *self.quiet_hours.read()
    }

    /// Stops notifications for `dedup_key` until it resolves.
    pub fn acknowledge(&self, dedup_key: &str) {
        self.contexts
            .write()
            .entry(dedup_key.to_string())
            .or_default()
            .acknowledged = true;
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

    /// Quiet hours, an acknowledgement or an unexpired snooze.
    fn suppressed(&self, dedup_key: &str, ts_unix_ms: UnixMs) -> bool {
        let muted = self.contexts.read().get(dedup_key).is_some_and(|state| {
            state.acknowledged
                || state
                    .snoozed_until_unix_ms
                    .is_some_and(|until| ts_unix_ms < until)
        });
        muted
            || self
                .quiet_hours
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
                if transition.pairs_with_resolve && state.open {
                    return Ok(None); // dedup: already firing.
                }
                if let Some(last) = state.last_fired_unix_ms {
                    if within_cooldown(last, transition.ts_unix_ms, rule.cooldown_secs) {
                        return Ok(None); // cooldown.
                    }
                }
            }
        }

        let suppressed = self.suppressed(&key, transition.ts_unix_ms);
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
            )
            .await?;

        {
            let mut contexts = self.contexts.write();
            let state = contexts.entry(key).or_default();
            state.open = transition.pairs_with_resolve;
            state.alert_id = Some(alert_id);
            state.last_fired_unix_ms = Some(transition.ts_unix_ms);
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
        let alert_id = {
            let contexts = self.contexts.read();
            match contexts.get(&key) {
                Some(state) if state.open => state.alert_id,
                _ => None,
            }
        };
        let Some(alert_id) = alert_id else {
            return Ok(None); // Nothing open for this context - dedup.
        };

        let suppressed = self.suppressed(&key, transition.ts_unix_ms);
        self.persistence
            .record_resolved(alert_id, transition.ts_unix_ms)
            .await?;

        if let Some(state) = self.contexts.write().get_mut(&key) {
            state.open = false;
            state.acknowledged = false;
        }

        let event = AlertEvent {
            alert_id,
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
    async fn acknowledged_contexts_stop_notifying_until_they_resolve() {
        let persistence = Arc::new(InMemoryPersistence::default());
        let manager = manager(persistence.clone());
        let rule = rule(0);

        let first = manager.apply(&rule, fire_only(0)).await.unwrap().unwrap();
        assert!(!first.actions.is_empty());
        manager.acknowledge("r1");
        let repeat = manager
            .apply(&rule, fire_only(1_000))
            .await
            .unwrap()
            .unwrap();
        assert!(
            repeat.actions.is_empty(),
            "an acknowledged context must not notify again"
        );
        assert!(persistence.alerts()[1].notifications_suppressed);

        let paired = manager.apply(&rule, fired(2_000)).await.unwrap().unwrap();
        assert!(paired.actions.is_empty());
        manager.apply(&rule, resolved(3_000)).await.unwrap();
        let after_resolve = manager.apply(&rule, fired(4_000)).await.unwrap().unwrap();
        assert!(
            !after_resolve.actions.is_empty(),
            "resolving clears the acknowledgement"
        );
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
