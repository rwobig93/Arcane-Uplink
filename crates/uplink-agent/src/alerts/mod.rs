//! Alert engine home: rule evaluation, lifecycle management
//! (dedup/cooldown/quiet hours), notifiers and the action dispatcher/audit
//! log.
//!
//! This is a module inside `uplink-agent`, not a separate
//! `crates/uplink-alerts` crate, because the root workspace lists members
//! explicitly (no `crates/*` glob) and the root `Cargo.toml` is shared
//! (see `docs/architecture/contracts.md`). Notifier HTTP/SMTP
//! code is further split into [`notify`]'s submodules.
//!
//! ## Module map
//!
//! - [`engine`] - [`engine::AlertEngine`]: turns `AlertInput` into
//!   fire/resolve [`engine::Transition`]s, per `RuleKind` (threshold with
//!   duration+hysteresis, endpoint reachability, new-app-connection,
//!   install/uninstall, path/hop changes).
//! - [`lifecycle`] - [`lifecycle::LifecycleManager`]: dedup, cooldown, quiet
//!   hours, and turning a `Transition` into a persisted `alerts` row plus
//!   `Action`s to dispatch.
//! - [`persistence`] - the [`persistence::AlertsPersistence`] /
//!   [`persistence::ActionsAudit`] traits, and
//!   [`persistence::StoreAlertsPersistence`], the real `uplink-store`-backed
//!   implementation of both (this crate already depends on `uplink-store`).
//! - [`notify`] - the [`notify::Notifier`] trait, every channel
//!   implementation (desktop toast, webhook, Discord, Slack, ntfy, Gotify,
//!   SMTP), [`notify::NotifyActionHandler`] (adapts a notifier to
//!   `uplink_core::action::ActionHandler`), [`notify::ActionDispatcher`]
//!   (routes `Vec<Action>` to handlers, audits every attempt) and
//!   [`notify::queue::NotificationQueue`] (runs dispatch off the evaluation
//!   path).
//! - [`secrets`] - [`secrets::SecretStore`] plus its OS-keyring and
//!   protected-file-fallback implementations.
//! - [`channel_contract`] - [`channel_contract::WriteOnlyChannelFields`]:
//!   channel fields that grant access (ntfy topic, server URL path, SMTP
//!   username) are withheld at `Read` tier and kept on re-save.
//! - [`channel_cipher`] - [`channel_cipher::ChannelFieldCipher`]: those same
//!   fields are encrypted at rest in the settings store.
//!
//! Outbound destinations are validated by `uplink_core::net_guard`, the guard
//! shared with the collectors' service checks (review finding F2).
//!
//! ## Contracts
//!
//! - Input: `uplink_proto::alerts::AlertInput`, received from the
//!   `mpsc::Receiver` paired with every pillar's
//!   `uplink_collectors::service::AlertSink`.
//! - Configuration/IPC: `uplink_proto::alerts::{Command, Topic, Event}` -
//!   rules, channels, quiet hours, lifecycle history, actions log and
//!   `Event::Toast` for UI-delivered desktop notifications.
//! - Output: `Vec<uplink_core::action::Action>` per lifecycle transition,
//!   dispatched through `uplink_core::action::ActionHandler` and audited in
//!   `actions_log` with its rule id and outcome.
//!
//! ## Runtime wiring
//!
//! - [`service`] - [`service::AlertsHub`] loads rules/channels/quiet hours
//!   from the settings store and publishes lifecycle/toast events;
//!   [`service::AlertsService`] serves the `alerts` pillar over IPC.
//! - [`fan_in`] - [`fan_in::AlertFanIn`] drains every pillar's `AlertSink`
//!   into the hub.
//! - `target_watch` - tells the hub when the reachability targets change.
//! - [`local_clock`] - agent-local time for quiet hours.

pub mod channel_cipher;
pub mod channel_contract;
pub mod engine;
pub mod fan_in;
pub mod lifecycle;
/// Shared with updates; re-exported so alerts paths are unchanged.
pub use crate::local_clock;
pub mod notify;
pub mod peer_names;
pub mod persistence;
pub mod secrets;
pub mod service;
mod target_watch;
#[cfg(test)]
pub(crate) mod test_support;
pub mod wording;

use std::sync::Arc;

use uplink_proto::alerts::{AlertInput, QuietHours, Rule};
use uplink_proto::query::UnixMs;

use engine::{AlertEngine, Transition};
use lifecycle::{AlertEvent, HeldSchedule, LifecycleManager, OpenAlert};
use local_clock::LocalClock;
use notify::queue::NotificationQueue;
use notify::{ActionDispatcher, ChannelRegistry};
use persistence::{ActionsAudit, AlertsPersistence, PersistenceError};

/// Ties the rule engine, lifecycle manager and action dispatcher together
/// behind one entry point: [`AlertsPillar::handle_input`].
///
/// `P` is the shared persistence implementation (both
/// [`AlertsPersistence`] and [`ActionsAudit`]) - typically
/// [`persistence::StoreAlertsPersistence`] in production,
/// `test_support::InMemoryPersistence` in tests.
pub struct AlertsPillar<P> {
    engine: AlertEngine,
    lifecycle: LifecycleManager<P>,
    notifications: NotificationQueue<P>,
    /// Held while an input is applied or the rules are replaced, so no alert
    /// opens for a rule that is being removed.
    transitions: tokio::sync::Mutex<()>,
}

impl<P: AlertsPersistence + ActionsAudit + 'static> AlertsPillar<P> {
    /// Built once at agent startup by [`service::AlertsHub::load`].
    pub fn build(
        rules: Vec<Rule>,
        quiet_hours: QuietHours,
        persistence: Arc<P>,
        channels: Arc<ChannelRegistry>,
        clock: Arc<LocalClock>,
    ) -> Self {
        Self {
            engine: AlertEngine::new(rules),
            lifecycle: LifecycleManager::new(persistence.clone(), quiet_hours, clock),
            notifications: NotificationQueue::new(ActionDispatcher::new(channels, persistence)),
            transitions: tokio::sync::Mutex::new(()),
        }
    }

    /// Waits until every notification queued so far has been delivered (or
    /// failed) and audited.
    pub async fn flush_notifications(&self) {
        self.notifications.flush().await;
    }

    /// Notification deliveries refused within the health window ending at
    /// `now`.
    pub fn recent_skipped_notifications(&self, now: std::time::Instant) -> u64 {
        self.notifications.recent_skipped(now)
    }

    /// Replaces the active rule set (`ConfigureCommand::UpsertRule` /
    /// `DeleteRule`) and closes, without notifying, the open alerts no
    /// enabled rule covers any more. Returns the ids of the closed alerts.
    pub async fn set_rules(
        &self,
        rules: Vec<Rule>,
        now_unix_ms: UnixMs,
    ) -> Result<Vec<i64>, PersistenceError> {
        let _serial = self.transitions.lock().await;
        self.engine.set_rules(rules);
        self.lifecycle.retain_unsaved(|transition| {
            self.engine
                .rule(&transition.rule_id)
                .is_some_and(|rule| rule.enabled)
        });
        self.close_unless(|alert| self.engine.still_open(alert), now_unix_ms)
            .await
    }

    /// Closes, without notifying, the open alerts `over` picks and drops the
    /// ones waiting to be raised. Returns the ids of the closed alerts.
    pub async fn close_where(
        &self,
        over: impl Fn(&OpenAlert) -> bool,
        now_unix_ms: UnixMs,
    ) -> Result<Vec<i64>, PersistenceError> {
        let _serial = self.transitions.lock().await;
        self.lifecycle.retain_unsaved(|transition| {
            !transition.pairs_with_resolve || !over(&OpenAlert::unsaved(transition))
        });
        self.close_unless(|alert| !over(alert), now_unix_ms).await
    }

    /// Call with `transitions` held.
    async fn close_unless(
        &self,
        still_open: impl Fn(&OpenAlert) -> bool,
        now_unix_ms: UnixMs,
    ) -> Result<Vec<i64>, PersistenceError> {
        let dropped = self.lifecycle.review_held(|transition| {
            still_open(&OpenAlert::unsaved(transition))
                .then(|| self.engine.rule(&transition.rule_id))
                .flatten()
                .map(|rule| rule.cooldown_secs)
        });
        for transition in &dropped {
            self.engine.forget(&OpenAlert::unsaved(transition));
        }
        let mut closing = self.lifecycle.open_alerts();
        closing.retain(|alert| !still_open(alert));
        if closing.is_empty() {
            return Ok(Vec::new());
        }
        self.lifecycle.close(&closing, now_unix_ms).await?;
        for alert in &closing {
            self.engine.forget(alert);
        }
        Ok(closing.iter().map(|alert| alert.alert_id).collect())
    }

    /// Continues an alert left open by an earlier run. Returns the id of the
    /// alert to close instead: `alert` itself when no enabled rule covers it,
    /// or an older alert it replaces.
    pub fn restore(&self, alert: OpenAlert) -> Option<i64> {
        if !self.engine.restore(&alert) {
            return Some(alert.alert_id);
        }
        self.lifecycle
            .restore_open(alert)
            .map(|replaced| replaced.alert_id)
    }

    /// Follows the alerts waiting for their cooldown to end; see
    /// [`Self::raise_held`].
    pub fn held_schedule(&self) -> tokio::sync::watch::Receiver<HeldSchedule> {
        self.lifecycle.held_schedule()
    }

    /// The alerts waiting for their cooldown to end.
    pub fn held(&self) -> Vec<Transition> {
        self.lifecycle.held()
    }

    /// Holds an alert an earlier run was holding, at least until
    /// `not_before_unix_ms`, unless no enabled rule covers it any more.
    pub fn restore_held(
        &self,
        transition: Transition,
        now_unix_ms: UnixMs,
        not_before_unix_ms: UnixMs,
    ) {
        if !self.engine.restore(&OpenAlert::unsaved(&transition)) {
            return;
        }
        if let Some(rule) = self.engine.rule(&transition.rule_id) {
            self.lifecycle.restore_held(
                transition,
                rule.cooldown_secs,
                now_unix_ms,
                not_before_unix_ms,
            );
        }
    }

    /// Raises the held alerts whose cooldown is over at `now_unix_ms`.
    pub async fn raise_held(&self, now_unix_ms: UnixMs) -> Vec<AlertEvent> {
        let _serial = self.transitions.lock().await;
        let mut events = Vec::new();
        for transition in self.lifecycle.take_due_held(now_unix_ms) {
            self.record(transition, &mut events).await;
        }
        events
    }

    /// Continues the cooldown of an alert fired by an earlier run.
    pub fn restore_last_fired(&self, dedup_key: &str, fired_unix_ms: UnixMs) {
        self.lifecycle.restore_last_fired(dedup_key, fired_unix_ms);
    }

    /// Whether restored alerts wait for [`Self::resolve_unconfirmed`].
    pub fn has_unconfirmed(&self) -> bool {
        self.engine.has_unconfirmed()
    }

    /// Clears the restored alerts whose condition has not been reported again
    /// since the start, for conditions that only report changes.
    pub async fn resolve_unconfirmed(&self, now_unix_ms: UnixMs) -> Vec<AlertEvent> {
        let _serial = self.transitions.lock().await;
        let mut events = Vec::new();
        for transition in self.engine.resolve_unconfirmed(now_unix_ms) {
            self.record(transition, &mut events).await;
        }
        events
    }

    pub fn rules(&self) -> Vec<Rule> {
        self.engine.rules()
    }

    /// Metric series that an enabled rule uses, kept current as rules change.
    pub fn watched_series(
        &self,
    ) -> tokio::sync::watch::Receiver<Arc<std::collections::HashSet<String>>> {
        self.engine.watched_series()
    }

    pub fn rule_activity(&self) -> Vec<uplink_proto::alerts::RuleActivity> {
        self.engine.rule_activity()
    }

    /// Replaces the quiet-hours window (`ConfigureCommand::SetQuietHours`).
    pub fn set_quiet_hours(&self, quiet_hours: QuietHours) {
        self.lifecycle.set_quiet_hours(quiet_hours);
    }

    pub fn quiet_hours(&self) -> QuietHours {
        self.lifecycle.quiet_hours()
    }

    /// Stops notifications for `alert_id`, if it is still open, until it
    /// clears (`ConfigureCommand::AcknowledgeAlert`).
    pub fn acknowledge(&self, alert_id: i64, dedup_key: &str) {
        self.lifecycle.acknowledge(alert_id, dedup_key);
    }

    /// Stops notifications for `dedup_key` before `until_unix_ms`; `None`
    /// clears it (`SnoozeAlert` / `UnsnoozeAlert`).
    pub fn snooze(&self, dedup_key: &str, until_unix_ms: Option<UnixMs>) {
        self.lifecycle.snooze(dedup_key, until_unix_ms);
    }

    /// Feeds one `AlertInput`: evaluates every matching rule, persists
    /// lifecycle rows (applying dedup/cooldown/quiet hours), and queues
    /// `Action`s for their notifiers. Delivery and its audit row happen on
    /// the notification worker, so this never waits on a channel; see
    /// [`Self::flush_notifications`].
    ///
    /// Returns every [`AlertEvent`] produced (fired or resolved) so the
    /// caller can also publish `Topic::Lifecycle` events - that IPC
    /// publishing is the later integration step's job, not this module's.
    pub async fn handle_input(&self, input: &AlertInput) -> Vec<AlertEvent> {
        self.handle_input_named(input, None).await
    }

    /// [`Self::handle_input`] naming the reachability target `input` concerns
    /// in incident summaries.
    pub async fn handle_input_named(
        &self,
        input: &AlertInput,
        target_name: Option<&str>,
    ) -> Vec<AlertEvent> {
        let _serial = self.transitions.lock().await;
        let mut events = Vec::new();
        self.retry_unsaved(&mut events).await;
        for transition in self.engine.evaluate_named(input, target_name) {
            // The newer verdict on a condition replaces one never saved.
            if transition.pairs_with_resolve {
                self.lifecycle
                    .retain_unsaved(|unsaved| unsaved.dedup_key != transition.dedup_key);
            }
            self.record(transition, &mut events).await;
        }
        events
    }

    /// Applies the transitions an earlier input could not save, oldest first,
    /// stopping at the first that fails again.
    async fn retry_unsaved(&self, events: &mut Vec<AlertEvent>) {
        let mut unsaved = self.lifecycle.take_unsaved().into_iter();
        for transition in unsaved.by_ref() {
            if !self.record(transition, events).await {
                break;
            }
        }
        for transition in unsaved {
            self.lifecycle.keep_unsaved(transition);
        }
    }

    /// Applies one transition and queues its notifications. `false` when its
    /// row could not be saved; the transition is then kept for a retry.
    async fn record(&self, transition: Transition, events: &mut Vec<AlertEvent>) -> bool {
        let Some(rule) = self.engine.rule(&transition.rule_id) else {
            return true;
        };
        match self.lifecycle.apply(&rule, transition.clone()).await {
            Ok(Some(outcome)) => {
                self.notifications
                    .enqueue(Some(&rule.id), None, &outcome.event, &outcome.actions)
                    .await;
                events.push(outcome.event);
                true
            }
            Ok(None) => true,
            Err(err) => {
                tracing::error!(
                    error = %err,
                    rule_id = %rule.id,
                    "failed to persist an alert lifecycle transition"
                );
                self.lifecycle.keep_unsaved(transition);
                false
            }
        }
    }
}

/// Rule id prefix of alerts the agent raises itself (no user rule behind
/// them), e.g. `builtin:events:install_failed`.
pub const BUILTIN_RULE_PREFIX: &str = "builtin:";

/// Channel id a built-in alert's desktop toast is dispatched and audited
/// under. Never registered with the user channel registry.
pub const BUILTIN_DESKTOP_CHANNEL: &str = "builtin:desktop";

/// Whether `rule_id` names a built-in alert rather than a user rule.
pub fn is_builtin_rule(rule_id: &str) -> bool {
    rule_id.starts_with(BUILTIN_RULE_PREFIX)
}

/// An alert raised by the agent itself rather than by a user rule.
#[derive(Debug, Clone, PartialEq)]
pub struct BuiltinAlert {
    /// Starts with [`BUILTIN_RULE_PREFIX`].
    pub rule_id: String,
    /// Shown as the toast title.
    pub name: String,
    pub severity: uplink_proto::alerts::Severity,
    pub summary: String,
    pub details: std::collections::BTreeMap<String, String>,
    pub dedup_key: String,
    pub ts_unix_ms: UnixMs,
}

impl<P: AlertsPersistence + ActionsAudit + 'static> AlertsPillar<P> {
    /// Records `alert` through the lifecycle manager (so quiet hours,
    /// acknowledgement and snooze apply as for any fire-only rule) and
    /// notifies `desktop` unless suppressed, auditing the attempt in `audit`.
    /// It bypasses the rule engine and the pillar fan-in entirely, so it
    /// cannot feed anything back into either.
    pub async fn raise_builtin(
        &self,
        alert: BuiltinAlert,
        desktop: Arc<dyn notify::Notifier>,
        audit: Arc<P>,
    ) -> Option<AlertEvent> {
        use uplink_proto::alerts::RuleKind;

        use engine::TransitionKind;

        // The lifecycle manager needs a `Rule`; this one is never handed to
        // the engine, so its kind is inert.
        let rule = Rule {
            id: alert.rule_id.clone(),
            name: alert.name,
            enabled: true,
            severity: alert.severity,
            kind: RuleKind::InstallChange {
                kinds: Vec::new(),
                source: None,
                exclude: Vec::new(),
            },
            channels: vec![BUILTIN_DESKTOP_CHANNEL.into()],
            cooldown_secs: 0,
        };
        let transition = Transition {
            rule_id: alert.rule_id,
            severity: alert.severity,
            kind: TransitionKind::Fired,
            pairs_with_resolve: false,
            dedup_key: alert.dedup_key,
            summary: alert.summary,
            details: alert.details,
            ts_unix_ms: alert.ts_unix_ms,
        };
        match self.lifecycle.apply(&rule, transition).await {
            Ok(Some(outcome)) => {
                let channels = ChannelRegistry::new();
                channels.insert(BUILTIN_DESKTOP_CHANNEL, desktop);
                ActionDispatcher::new(Arc::new(channels), audit)
                    .dispatch(Some(&rule.id), None, &outcome.event, &outcome.actions)
                    .await;
                Some(outcome.event)
            }
            Ok(None) => None,
            Err(err) => {
                tracing::error!(error = %err, rule_id = %rule.id, "failed to persist a built-in alert");
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::notify::desktop::{DesktopToastNotifier, ToastSink};
    use crate::alerts::test_support::InMemoryPersistence;
    use uplink_proto::alerts::{Comparison, RuleKind, Severity};

    struct NoopSink;
    impl ToastSink for NoopSink {
        fn publish(&self, _toast: uplink_proto::alerts::ToastNotification) -> bool {
            true
        }
    }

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
                for_ms: 0,
            },
            channels: vec!["desktop".into()],
            cooldown_secs: 0,
        }
    }

    #[tokio::test]
    async fn end_to_end_fire_dispatches_a_notification_and_audits_it() {
        let persistence = Arc::new(InMemoryPersistence::default());
        let channels = Arc::new(ChannelRegistry::new());
        channels.insert(
            "desktop",
            Arc::new(DesktopToastNotifier::new(Arc::new(NoopSink))),
        );
        let pillar = AlertsPillar::build(
            vec![threshold_rule()],
            QuietHours::default(),
            persistence.clone(),
            channels,
            Arc::new(LocalClock::utc()),
        );

        let events = pillar
            .handle_input(&AlertInput::Metric {
                series: "resources.cpu.total_pct".into(),
                value: 95.0,
                ts_unix_ms: 0,
            })
            .await;
        pillar.flush_notifications().await;

        assert_eq!(events.len(), 1);
        assert!(!events[0].resolved);
        assert_eq!(persistence.alerts().len(), 1);
        assert_eq!(persistence.audited_actions().len(), 1);
    }

    #[tokio::test]
    async fn an_alert_that_could_not_be_saved_is_raised_at_the_next_reading() {
        let persistence = Arc::new(InMemoryPersistence::default());
        let pillar = AlertsPillar::build(
            vec![threshold_rule()],
            QuietHours::default(),
            persistence.clone(),
            Arc::new(ChannelRegistry::new()),
            Arc::new(LocalClock::utc()),
        );
        let cpu = |value: f64, ts_unix_ms: i64| AlertInput::Metric {
            series: "resources.cpu.total_pct".into(),
            value,
            ts_unix_ms,
        };

        persistence.set_failing(true);
        assert!(pillar.handle_input(&cpu(95.0, 1_000)).await.is_empty());
        assert!(pillar.handle_input(&cpu(95.0, 2_000)).await.is_empty());
        persistence.set_failing(false);
        let events = pillar.handle_input(&cpu(95.0, 3_000)).await;
        assert_eq!(events.len(), 1);
        assert_eq!((events[0].resolved, events[0].ts_unix_ms), (false, 1_000));

        // The end is retried too.
        persistence.set_failing(true);
        assert!(pillar.handle_input(&cpu(10.0, 4_000)).await.is_empty());
        persistence.set_failing(false);
        let events = pillar.handle_input(&cpu(10.0, 5_000)).await;
        assert_eq!(events.len(), 1);
        assert!(events[0].resolved);

        // A problem that ends before it could be saved leaves nothing open.
        persistence.set_failing(true);
        assert!(pillar.handle_input(&cpu(95.0, 6_000)).await.is_empty());
        assert!(pillar.handle_input(&cpu(10.0, 7_000)).await.is_empty());
        persistence.set_failing(false);
        assert!(pillar.handle_input(&cpu(10.0, 8_000)).await.is_empty());
        let alerts = persistence.alerts();
        assert_eq!(alerts.len(), 1);
        assert!(alerts[0].pairs_with_resolve);
        assert_eq!(alerts[0].resolved_unix_ms, Some(4_000));
    }

    struct NeverCompletes;

    #[async_trait::async_trait]
    impl notify::Notifier for NeverCompletes {
        async fn notify(&self, _event: &AlertEvent) -> Result<(), notify::NotifierError> {
            std::future::pending().await
        }
    }

    #[tokio::test]
    async fn a_notifier_that_never_completes_does_not_block_later_inputs() {
        let persistence = Arc::new(InMemoryPersistence::default());
        let channels = Arc::new(ChannelRegistry::new());
        channels.insert("stuck", Arc::new(NeverCompletes));
        let mut rule = threshold_rule();
        rule.channels = vec!["stuck".into()];
        let pillar = AlertsPillar::build(
            vec![rule],
            QuietHours::default(),
            persistence.clone(),
            channels,
            Arc::new(LocalClock::utc()),
        );
        let cpu = |value: f64, ts_unix_ms: i64| AlertInput::Metric {
            series: "resources.cpu.total_pct".into(),
            value,
            ts_unix_ms,
        };

        let handled = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let mut transitions = 0;
            for (value, ts) in [(95.0, 1_000), (10.0, 2_000), (95.0, 3_000)] {
                transitions += pillar.handle_input(&cpu(value, ts)).await.len();
            }
            transitions
        })
        .await
        .expect("input handling never waits on a notifier");

        assert_eq!(handled, 3, "fire, resolve and re-fire are all evaluated");
        assert_eq!(persistence.alerts().len(), 2);
    }

    #[derive(Default)]
    struct RecordingSink(parking_lot::Mutex<Vec<uplink_proto::alerts::ToastNotification>>);
    impl ToastSink for RecordingSink {
        fn publish(&self, toast: uplink_proto::alerts::ToastNotification) -> bool {
            self.0.lock().push(toast);
            true
        }
    }

    #[tokio::test]
    async fn a_builtin_alert_is_recorded_toasted_and_audited_without_user_rules_or_channels() {
        let persistence = Arc::new(InMemoryPersistence::default());
        let pillar = AlertsPillar::build(
            Vec::new(),
            QuietHours::default(),
            persistence.clone(),
            Arc::new(ChannelRegistry::new()),
            Arc::new(LocalClock::utc()),
        );
        let toasts = Arc::new(RecordingSink::default());
        let alert = BuiltinAlert {
            rule_id: "builtin:events:install_failed".into(),
            name: "Install failed".into(),
            severity: Severity::Warning,
            summary: "Test App 1.0 failed (1603)".into(),
            details: Default::default(),
            dedup_key: "builtin:events:install_failed:7".into(),
            ts_unix_ms: 5,
        };

        let event = pillar
            .raise_builtin(
                alert,
                Arc::new(DesktopToastNotifier::new(toasts.clone())),
                persistence.clone(),
            )
            .await
            .expect("fired");

        assert_eq!(event.rule_id, "builtin:events:install_failed");
        assert!(is_builtin_rule(&event.rule_id));
        assert!(!is_builtin_rule("cpu-high"));
        let alerts = persistence.alerts();
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].severity, Severity::Warning);
        assert_eq!(alerts[0].context.summary, "Test App 1.0 failed (1603)");
        let sent = toasts.0.lock().clone();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].title, "Install failed");
        let audited = persistence.audited_actions();
        assert_eq!(audited.len(), 1);
        assert_eq!(
            audited[0].rule_id.as_deref(),
            Some("builtin:events:install_failed")
        );
        assert!(pillar.rules().is_empty(), "the engine never sees the rule");
    }
}
