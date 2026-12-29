//! `alerts` pillar: [`AlertsHub`] (engine, configuration persisted through the
//! settings store, lifecycle and toast fan-out) and [`AlertsService`], its IPC
//! service.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::RwLock;
use serde::Serialize;
use serde_json::json;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, mpsc, watch, Mutex};
use uplink_collectors::error::PersistError;
use uplink_collectors::service::{settings_key, LagCounter, SettingsStore};
use uplink_proto::alerts::{
    AlertFilter, AlertInput, AlertRecord, AlertState, BulkAlertFailure, BulkAlertResult,
    ChannelConfig, ChannelKind, ChannelView, Command, ConfigureCommand, Event, ExclusionField,
    ExclusionPattern, QuietHours, ReadCommand, Response, Rule, RuleKind, SeriesName, Severity,
    SmtpTls, ToastNotification, Topic, MAX_BULK_ALERT_IDS, PILLAR,
};
use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::query::{TimeRange, UnixMs};
use uplink_proto::reachability::{ReachabilityEvent, Target};
use uplink_proto::transport::PeerCredentials;

use crate::events::names::EventNames;

use super::channel_cipher::{ChannelFieldCipher, UnreadableChannel};
use super::channel_contract::WriteOnlyChannelFields;
use super::engine::Transition;
use super::lifecycle::{AlertEvent, HeldSchedule, OpenAlert, CLOCK_SLACK_MS};
use super::local_clock::LocalClock;
use super::notify::desktop::ToastSink;
use super::notify::sender::HttpSender;
use super::notify::{build_notifier, stored_notifier, ChannelRegistry, Notifier, NotifierError};
use super::persistence::{AlertsPersistence, PersistenceError, StoreAlertsPersistence};
use super::secrets::{ReservedIds, SecretStore};
use super::target_watch::TargetWatch;
use super::AlertsPillar;
use crate::authz::{AuthzDecision, ConsentClass, ConsentClassified, ConsentGate, ConsentPolicy};
use crate::dispatch::{PillarService, RequestContext};
use crate::http_clients::HttpClients;

const RULES: &str = "rules";
const CHANNELS: &str = "channels";
const QUIET_HOURS: &str = "quiet_hours";
/// Alerts held back by a cooldown when the agent last ran.
const HELD: &str = "held";
const EVENT_BUFFER: usize = 64;

/// How long after a start an app still above its bandwidth limit has to be
/// reported again; live traffic is measured every few seconds. Also how long
/// a target that was down gets to answer before an alert held over the
/// restart is raised.
const CONFIRM_GRACE: Duration = Duration::from_secs(120);

/// How often a held alert is looked at before it is due.
const HELD_RECHECK: Duration = Duration::from_secs(600);

/// At most one subscriber-lag warning per this interval.
const LAG_WARN_INTERVAL: Duration = Duration::from_secs(60);

/// Delivers toasts to UI sessions subscribed to `Topic::Toasts`.
pub struct BroadcastToastSink {
    tx: broadcast::Sender<ToastNotification>,
}

impl Default for BroadcastToastSink {
    fn default() -> Self {
        Self {
            tx: broadcast::channel(EVENT_BUFFER).0,
        }
    }
}

impl ToastSink for BroadcastToastSink {
    fn publish(&self, toast: ToastNotification) -> bool {
        self.tx.send(toast).is_ok()
    }
}

pub struct AlertsHubDeps {
    pub persistence: StoreAlertsPersistence,
    pub settings: Arc<dyn SettingsStore>,
    pub secrets: Arc<dyn SecretStore>,
    pub clock: Arc<LocalClock>,
    pub clients: HttpClients,
}

pub struct AlertsHub {
    pillar: AlertsPillar<StoreAlertsPersistence>,
    persistence: Arc<StoreAlertsPersistence>,
    settings: Arc<dyn SettingsStore>,
    secrets: Arc<dyn SecretStore>,
    channels: Arc<ChannelRegistry>,
    channel_configs: RwLock<Vec<ChannelConfig>>,
    /// Stored channels whose encrypted fields cannot be read or whose id is
    /// reserved.
    unreadable: RwLock<Vec<UnreadableChannel>>,
    cipher: ChannelFieldCipher,
    sender: HttpSender,
    toasts: Arc<BroadcastToastSink>,
    lifecycle: broadcast::Sender<Event>,
    config_lock: Mutex<()>,
    targets: RwLock<TargetSet>,
}

/// Which reachability targets are being checked, as last saved.
#[derive(Default)]
struct TargetSet {
    checked: HashSet<String>,
    /// Removed or turned off since the start. A check under way at that
    /// moment may still report them down.
    retired: HashSet<String>,
}

impl TargetSet {
    fn replace(&mut self, checked: HashSet<String>) {
        self.retired
            .extend(std::mem::replace(&mut self.checked, checked));
        self.retired.retain(|id| !self.checked.contains(id));
    }
}

impl AlertsHub {
    /// Loads rules, channels and quiet hours from the settings store.
    pub async fn load(deps: AlertsHubDeps) -> Result<Arc<Self>, PersistError> {
        // Strict destination policy, bounded timeouts, no redirects (F2).
        let sender = HttpSender::production(deps.clients.clone())
            .map_err(|err| PersistError(format!("building the notifier http client: {err}")))?;
        Self::load_with_sender(deps, sender).await
    }

    /// [`Self::load`] with the notifier sender chosen by the caller; tests use
    /// one that may reach an in-process mock server.
    async fn load_with_sender(
        deps: AlertsHubDeps,
        sender: HttpSender,
    ) -> Result<Arc<Self>, PersistError> {
        let rules: Vec<Rule> = deps.settings.load_or_default(&Self::key(RULES)).await?;
        let stored: Vec<ChannelConfig> =
            deps.settings.load_or_default(&Self::key(CHANNELS)).await?;
        let cipher = ChannelFieldCipher::load(deps.secrets.clone());
        let opened = cipher.open_all(stored);
        for channel in &opened.unreadable {
            let (channel_id, err) = (&channel.sealed.id, &channel.error);
            tracing::error!(%channel_id, %err, "alert channel unusable");
        }
        if opened.needs_reseal {
            // Plaintext written by an older build is re-encrypted now.
            let resealed = match cipher.seal_all(&opened.open, &opened.unreadable) {
                Ok(sealed) => deps
                    .settings
                    .save_typed(&Self::key(CHANNELS), &sealed)
                    .await
                    .map_err(|err| err.to_string()),
                Err(err) => Err(err.to_string()),
            };
            if let Err(err) = resealed {
                tracing::warn!(%err, "alert channel fields not re-encrypted");
            }
        }
        let configs = opened.open;
        let quiet_hours: QuietHours = deps
            .settings
            .load_or_default(&Self::key(QUIET_HOURS))
            .await?;
        let toasts = Arc::new(BroadcastToastSink::default());
        let (channels, errors) = ChannelRegistry::from_configs(
            &configs,
            deps.secrets.as_ref(),
            sender.clone(),
            toasts.clone(),
        )
        .await;
        for (channel_id, err) in errors {
            tracing::warn!(%channel_id, %err, "alert channel unavailable");
        }
        let channels = Arc::new(channels);
        let persistence = Arc::new(deps.persistence);
        let hub = Self {
            pillar: AlertsPillar::build(
                rules,
                quiet_hours,
                persistence.clone(),
                channels.clone(),
                deps.clock,
            ),
            persistence,
            settings: deps.settings,
            secrets: deps.secrets,
            channels,
            channel_configs: RwLock::new(configs),
            unreadable: RwLock::new(opened.unreadable),
            cipher,
            sender,
            toasts,
            lifecycle: broadcast::channel(EVENT_BUFFER).0,
            config_lock: Mutex::new(()),
            targets: RwLock::default(),
        };
        let schedule = hub.pillar.held_schedule();
        hub.restore_alerts().await;
        let hub = Arc::new(hub);
        tokio::spawn(Self::raise_held_when_due(Arc::downgrade(&hub), schedule));
        if hub.pillar.has_unconfirmed() {
            let hub = Arc::downgrade(&hub);
            tokio::spawn(async move {
                tokio::time::sleep(CONFIRM_GRACE).await;
                if let Some(hub) = hub.upgrade() {
                    hub.resolve_unconfirmed().await;
                }
            });
        }
        Ok(hub)
    }

    fn key(name: &str) -> String {
        settings_key(PILLAR, name)
    }

    /// Continues the alerts, snoozes and cooldowns saved before a restart.
    /// Alerts that can no longer clear by themselves are closed without a
    /// notification.
    async fn restore_alerts(&self) {
        let now = uplink_core::time::now_unix_ms();
        let targets = self.monitored_targets().await;
        if let Some(targets) = &targets {
            self.targets
                .write()
                .replace(targets.keys().cloned().collect());
        }
        match self.persistence.open_alerts() {
            Ok(alerts) => {
                let closing: Vec<i64> = alerts
                    .into_iter()
                    .filter_map(|alert| match self.outage_is_over(&alert, &targets) {
                        true => Some(alert.alert_id),
                        false => self.pillar.restore(alert),
                    })
                    .collect();
                if !closing.is_empty() {
                    if let Err(err) = self.persistence.record_many_resolved(&closing, now).await {
                        tracing::warn!(%err, "alerts that ended while stopped not closed");
                    }
                }
            }
            Err(err) => tracing::warn!(%err, "open alerts not restored"),
        }
        match self.persistence.snoozes(now) {
            Ok(snoozes) => {
                for (key, until) in snoozes {
                    self.pillar.snooze(&key, Some(until));
                }
            }
            Err(err) => tracing::warn!(%err, "alert snoozes not restored"),
        }
        let longest_cooldown_ms = self
            .pillar
            .rules()
            .iter()
            .map(|rule| rule.cooldown_secs.saturating_mul(1_000))
            .max()
            .map_or(0, |ms| i64::try_from(ms).unwrap_or(i64::MAX));
        if longest_cooldown_ms > 0 {
            let recent = TimeRange::new(now.saturating_sub(longest_cooldown_ms), now);
            match self.persistence.fired_in(recent) {
                Ok(fired) => {
                    for (key, fired_unix_ms) in fired {
                        self.pillar.restore_last_fired(&key, fired_unix_ms);
                    }
                }
                Err(err) => tracing::warn!(%err, "alert cooldowns not restored"),
            }
        }
        let held: Vec<Transition> = match self.settings.load_or_default(&Self::key(HELD)).await {
            Ok(held) => held,
            Err(err) => {
                tracing::warn!(%err, "held alerts not restored");
                Vec::new()
            }
        };
        let stale = !held.is_empty();
        let not_before = now.saturating_add(CONFIRM_GRACE.as_millis() as i64);
        for transition in held {
            // Every other condition is measured afresh and reported again. An
            // outage under way is resumed without a second report.
            let alert = OpenAlert::unsaved(&transition);
            if alert.details.contains_key("target") && !self.outage_is_over(&alert, &targets) {
                self.pillar.restore_held(transition, now, not_before);
            }
        }
        if stale && self.pillar.held().is_empty() {
            let none: Vec<Transition> = Vec::new();
            if let Err(err) = self.settings.save_typed(&Self::key(HELD), &none).await {
                tracing::warn!(%err, "held alerts not saved");
            }
        }
    }

    /// Raises each held alert when its cooldown ends and keeps the saved list
    /// of them current. Sleeps until the next one is due, but no longer than
    /// [`HELD_RECHECK`] because the clock may change meanwhile, and without a
    /// timer while none is held. Ends with the hub.
    async fn raise_held_when_due(hub: Weak<Self>, mut schedule: watch::Receiver<HeldSchedule>) {
        let mut saved = HeldSchedule::default().revision;
        loop {
            let current = *schedule.borrow_and_update();
            if current.revision != saved {
                let Some(hub) = hub.upgrade() else { return };
                if let Err(err) = hub
                    .settings
                    .save_typed(&Self::key(HELD), &hub.pillar.held())
                    .await
                {
                    tracing::warn!(%err, "held alerts not saved");
                }
                saved = current.revision;
            }
            let Some(due) = current.next_due_unix_ms else {
                if schedule.changed().await.is_err() {
                    return;
                }
                continue;
            };
            let wait = due.saturating_sub(uplink_core::time::now_unix_ms());
            let wait = Duration::from_millis(u64::try_from(wait).unwrap_or(0)).min(HELD_RECHECK);
            tokio::select! {
                changed = schedule.changed() => match changed {
                    Ok(()) => continue,
                    Err(_) => return,
                },
                _ = tokio::time::sleep(wait) => {}
            }
            let Some(hub) = hub.upgrade() else { return };
            hub.raise_held(uplink_core::time::now_unix_ms()).await;
        }
    }

    async fn raise_held(&self, now: UnixMs) {
        for event in self.pillar.raise_held(now).await {
            self.publish(event.alert_id, event.resolved);
        }
    }

    /// `settings` for the reachability pillar: saving its targets through the
    /// result closes the alerts of the ones removed or turned off.
    pub fn watch_targets(
        self: &Arc<Self>,
        settings: Arc<dyn SettingsStore>,
    ) -> Arc<dyn SettingsStore> {
        Arc::new(TargetWatch::new(settings, Arc::downgrade(self)))
    }

    /// Closes the outage alerts of targets no longer checked, without a
    /// notification: their end would never be reported.
    pub(super) async fn targets_changed(&self) {
        let Some(targets) = self.monitored_targets().await else {
            return;
        };
        self.targets.write().replace(targets.into_keys().collect());
        self.close_retired().await;
    }

    async fn close_retired(&self) {
        let retired = self.targets.read().retired.clone();
        let over = |alert: &OpenAlert| {
            alert
                .details
                .get("target")
                .is_some_and(|target| retired.contains(target))
        };
        let now = uplink_core::time::now_unix_ms();
        match self.pillar.close_where(over, now).await {
            Ok(closed) => {
                for alert_id in closed {
                    self.publish(alert_id, true);
                }
            }
            Err(err) => tracing::warn!(%err, "alerts of a removed target not closed"),
        }
    }

    /// Whether `input` reports a target down that is no longer checked.
    fn reports_retired_target(&self, input: &AlertInput) -> bool {
        match input {
            AlertInput::Reachability(ReachabilityEvent::EndpointDown { target_id, .. }) => {
                self.targets.read().retired.contains(target_id)
            }
            _ => false,
        }
    }

    /// Failed checks in a row that count as down, by id of each reachability
    /// target being checked; `None` when unknown.
    async fn monitored_targets(&self) -> Option<HashMap<String, u32>> {
        let key = settings_key(uplink_proto::reachability::PILLAR, "targets");
        match self.settings.load_or_default::<Vec<Target>>(&key).await {
            Ok(targets) => Some(
                targets
                    .into_iter()
                    .filter(|target| target.enabled)
                    .map(|target| (target.id, target.thresholds.consecutive_failures.max(1)))
                    .collect(),
            ),
            Err(err) => {
                tracing::warn!(%err, "reachability targets not read");
                None
            }
        }
    }

    /// Whether the outage behind `alert` can no longer report its end: its
    /// target is not checked any more, or it already answered before the restart.
    fn outage_is_over(&self, alert: &OpenAlert, targets: &Option<HashMap<String, u32>>) -> bool {
        let Some(target_id) = alert.details.get("target") else {
            return false;
        };
        let checks = match targets.as_ref().map(|targets| targets.get(target_id)) {
            Some(None) => return true,
            Some(Some(checks)) => *checks,
            None => 1,
        };
        let until = uplink_core::time::now_unix_ms().saturating_add(CLOCK_SLACK_MS);
        match self.persistence.answered_recently(target_id, checks, until) {
            Ok(answered) => answered == Some(true),
            Err(err) => {
                tracing::warn!(%err, "latest reachability checks not read");
                false
            }
        }
    }

    /// Clears restored alerts whose condition was not reported again.
    async fn resolve_unconfirmed(&self) {
        let now = uplink_core::time::now_unix_ms();
        for event in self.pillar.resolve_unconfirmed(now).await {
            self.publish(event.alert_id, event.resolved);
        }
    }

    /// Replaces the rules and publishes the alerts that closes.
    async fn apply_rules(&self, rules: Vec<Rule>) {
        let now = uplink_core::time::now_unix_ms();
        match self.pillar.set_rules(rules, now).await {
            Ok(closed) => {
                for alert_id in closed {
                    self.publish(alert_id, true);
                }
            }
            Err(err) => tracing::warn!(%err, "alerts of a changed rule not closed"),
        }
    }

    /// Tells lifecycle subscribers that an alert fired or cleared.
    fn publish(&self, alert_id: i64, resolved: bool) {
        match self.persistence.record(alert_id) {
            Ok(Some(record)) => {
                let _ = self.lifecycle.send(match resolved {
                    true => Event::Resolved(record),
                    false => Event::Fired(record),
                });
            }
            Ok(None) => tracing::warn!(alert_id, "alert row missing"),
            Err(err) => tracing::warn!(alert_id, %err, "failed to read alert row"),
        }
    }

    /// The alert an acknowledge/snooze command names.
    fn suppression_target(&self, alert_id: i64) -> Result<AlertRecord, RemoteError> {
        self.persistence
            .record(alert_id)
            .map_err(AlertsService::read_error)?
            .ok_or_else(|| RemoteError::new(ErrorCode::BadRequest, "That alert no longer exists."))
    }

    async fn audit_suppression(
        &self,
        action_kind: &str,
        record: &AlertRecord,
        at_unix_ms: i64,
        context: serde_json::Value,
    ) -> Result<(), RemoteError> {
        self.persistence
            .audit_suppression(action_kind, record, at_unix_ms, context)
            .await
            .map_err(AlertsService::read_error)
    }

    /// Metric series that an enabled rule uses.
    pub fn watched_series(&self) -> watch::Receiver<Arc<std::collections::HashSet<String>>> {
        self.pillar.watched_series()
    }

    /// Waits until every queued alert notification has been delivered (or
    /// failed) and audited.
    pub async fn flush_notifications(&self) {
        self.pillar.flush_notifications().await;
    }

    /// Notification deliveries refused within the health window ending at
    /// `now`.
    pub fn recent_skipped_notifications(&self, now: std::time::Instant) -> u64 {
        self.pillar.recent_skipped_notifications(now)
    }

    /// Evaluates one pillar input and publishes the resulting lifecycle events.
    pub async fn handle_input(&self, input: &AlertInput) {
        if self.reports_retired_target(input) {
            return;
        }
        let target_name = match input {
            AlertInput::Reachability(event) => {
                EventNames::new(self.settings.clone())
                    .target_name_of(event.target_id())
                    .await
            }
            _ => None,
        };
        for event in self
            .pillar
            .handle_input_named(input, target_name.as_deref())
            .await
        {
            self.publish(event.alert_id, event.resolved);
        }
        // The target may have been removed while its report was handled.
        if self.reports_retired_target(input) {
            self.close_retired().await;
        }
    }

    async fn save<T: Serialize + Sync>(&self, name: &str, value: &T) -> Result<(), RemoteError> {
        Ok(self.settings.save_typed(&Self::key(name), value).await?)
    }

    /// Persists `configs` with their sensitive fields encrypted, plus the
    /// unreadable channels other than `changed`, and commits both on success.
    async fn save_channels(
        &self,
        configs: Vec<ChannelConfig>,
        changed: &str,
    ) -> Result<(), RemoteError> {
        let mut unreadable = self.unreadable.read().clone();
        unreadable.retain(|channel| channel.sealed.id != changed);
        let sealed = self.cipher.seal_all(&configs, &unreadable).map_err(|err| {
            RemoteError::new(
                ErrorCode::Internal,
                format!("encrypting alert channel fields: {err}"),
            )
        })?;
        self.save(CHANNELS, &sealed).await?;
        *self.channel_configs.write() = configs;
        *self.unreadable.write() = unreadable;
        Ok(())
    }

    /// At most this many exclusion patterns per rule.
    const MAX_EXCLUSIONS: usize = 32;
    /// At most this many characters per exclusion pattern.
    const MAX_EXCLUSION_PATTERN_LEN: usize = 512;

    /// Rejects an `UpsertRule` whose `NetworkActivity`/`InstallChange`
    /// exclusions are invalid, rather than silently dropping or truncating
    /// them: too many patterns, a pattern over the length cap,
    /// a field not valid for this `RuleKind`, or a pattern that fails to
    /// compile as a regex.
    fn validate_rule(rule: &Rule) -> Result<(), RemoteError> {
        if let RuleKind::MetricThreshold { series, .. } = &rule.kind {
            if let Err(err) = SeriesName::parse(series) {
                tracing::debug!(%err, "alert reading name rejected");
                return Err(RemoteError::new(
                    ErrorCode::BadRequest,
                    format!("'{series}' is not a valid reading name. Pick one from the list."),
                ));
            }
        }
        let (allowed_fields, exclude): (&[ExclusionField], &[ExclusionPattern]) = match &rule.kind {
            RuleKind::NetworkActivity { exclude, .. } => {
                (&[ExclusionField::Name, ExclusionField::Path], exclude)
            }
            RuleKind::InstallChange { exclude, .. } => {
                (&[ExclusionField::Name, ExclusionField::Publisher], exclude)
            }
            _ => return Ok(()),
        };
        if exclude.len() > Self::MAX_EXCLUSIONS {
            return Err(RemoteError::new(
                ErrorCode::BadRequest,
                format!("A rule can skip at most {} items.", Self::MAX_EXCLUSIONS),
            ));
        }
        for exclusion in exclude {
            if exclusion.pattern.len() > Self::MAX_EXCLUSION_PATTERN_LEN {
                return Err(RemoteError::new(
                    ErrorCode::BadRequest,
                    format!(
                        "A pattern can be at most {} characters.",
                        Self::MAX_EXCLUSION_PATTERN_LEN
                    ),
                ));
            }
            if !allowed_fields.contains(&exclusion.field) {
                return Err(RemoteError::new(
                    ErrorCode::BadRequest,
                    match exclusion.field {
                        ExclusionField::Path => {
                            "Install rules cannot skip by program path; use name or publisher."
                        }
                        _ => "Network rules cannot skip by publisher; use name or path.",
                    },
                ));
            }
            if let Err(err) = regex::RegexBuilder::new(&exclusion.pattern)
                .case_insensitive(true)
                .build()
            {
                tracing::debug!(%err, "alert exclusion pattern rejected");
                return Err(RemoteError::new(
                    ErrorCode::BadRequest,
                    format!("'{}' is not a valid pattern.", exclusion.pattern),
                ));
            }
        }
        Ok(())
    }

    /// `channel_id` could name a secret of the agent, not a channel's.
    fn refuse_reserved(channel_id: &str) -> Result<(), RemoteError> {
        match ReservedIds::contains(channel_id) {
            true => Err(RemoteError::new(
                ErrorCode::BadRequest,
                "That channel name is reserved. Choose another.",
            )),
            false => Ok(()),
        }
    }

    /// One line per stored channel that cannot be used.
    pub fn channel_faults(&self) -> Vec<String> {
        let mut faults: Vec<String> = self
            .unreadable
            .read()
            .iter()
            .map(|channel| format!("channel '{}': {}", channel.sealed.id, channel.error))
            .collect();
        for config in self.channel_configs.read().iter() {
            if let Some(problem) = self.channel_problem(&config.id) {
                faults.push(format!("channel '{}': {problem}", config.id));
            }
        }
        faults
    }

    /// Why the channel refuses to send as it is configured.
    fn channel_problem(&self, channel_id: &str) -> Option<String> {
        self.channels.get(channel_id)?.problem()
    }

    fn is_unreadable(&self, channel_id: &str) -> bool {
        self.unreadable
            .read()
            .iter()
            .any(|channel| channel.sealed.id == channel_id)
    }

    /// The `Read`-tier form of every channel: fields that grant access are
    /// withheld; notifiers keep using `channel_configs`.
    fn channel_views(&self) -> Vec<ChannelView> {
        let unreadable = self.unreadable.read();
        self.channel_configs
            .read()
            .iter()
            .chain(unreadable.iter().map(|channel| &channel.sealed))
            .map(|config| {
                let secret_set = !ReservedIds::contains(&config.id)
                    && self
                        .secrets
                        .get(&config.id)
                        .is_ok_and(|secret| secret.is_some());
                let problem = self.channel_problem(&config.id);
                let mut config = config.clone();
                config.kind.redact_for_read(self.sender.guard());
                ChannelView {
                    config,
                    secret_set,
                    problem,
                }
            })
            .collect()
    }

    /// Re-creates one channel's notifier from its config and secret.
    async fn rebuild_channel(&self, channel_id: &str) {
        let config = self
            .channel_configs
            .read()
            .iter()
            .find(|config| config.id == channel_id && config.enabled)
            .cloned();
        let Some(config) = config else {
            self.channels.remove(channel_id);
            return;
        };
        let built = match self.secrets.get(channel_id) {
            Ok(secret) => {
                let (sender, toasts) = (self.sender.clone(), self.toasts.clone());
                stored_notifier(&config, secret, sender, toasts).await
            }
            Err(err) => Err(NotifierError::Config(err.to_string())),
        };
        match built {
            Ok(notifier) => self.channels.insert(channel_id, notifier),
            Err(err) => {
                tracing::warn!(%channel_id, %err, "alert channel unavailable");
                self.channels.remove(channel_id);
            }
        }
    }

    /// The channel's stored configuration, if it has one.
    fn channel_config(&self, channel_id: &str) -> Option<ChannelConfig> {
        self.channel_configs
            .read()
            .iter()
            .find(|config| config.id == channel_id)
            .cloned()
    }

    /// Whether the secret stored under `config`'s id must not be used with
    /// it: the id has no channel yet, or a mail password would reach another
    /// server or account, or lose its encryption.
    fn secret_is_stale(&self, config: &ChannelConfig) -> bool {
        let previous = self.channel_config(&config.id).or_else(|| {
            self.unreadable
                .read()
                .iter()
                .find(|channel| channel.sealed.id == config.id)
                .map(|channel| channel.sealed.clone())
        });
        let Some(previous) = previous else {
            return true;
        };
        let mail = |kind: &ChannelKind| matches!(kind, ChannelKind::Smtp { .. });
        (mail(&previous.kind) || mail(&config.kind))
            && !config.kind.keeps_mail_password(&previous.kind)
    }

    /// Save-time check (F2): refuses to persist a channel the agent must not
    /// send to, or must not send its password to. `secret` is the one the
    /// channel would use, so a new value is validated before it is stored. Any
    /// other build failure - notably "no secret set yet" - is not a reason to
    /// reject the configuration. A channel that would expose its password can
    /// still be saved turned off, because it sends nothing.
    async fn check_destination(
        &self,
        config: &ChannelConfig,
        secret: Option<String>,
    ) -> Result<(), RemoteError> {
        let (sender, toasts) = (self.sender.clone(), self.toasts.clone());
        match build_notifier(config, secret, sender, toasts).await {
            Err(NotifierError::Destination(rejection)) => Err(RemoteError::new(
                ErrorCode::BadRequest,
                rejection.to_string(),
            )),
            Err(NotifierError::PasswordWithoutEncryption) if !config.enabled => Ok(()),
            Err(
                refusal @ (NotifierError::PasswordWithoutEncryption
                | NotifierError::MailServerOnLocalNetwork),
            ) => Err(RemoteError::new(ErrorCode::BadRequest, refusal.to_string())),
            _ => Ok(()),
        }
    }

    async fn test_channel(&self, channel_id: &str) -> Result<(), RemoteError> {
        Self::refuse_reserved(channel_id)?;
        if let Some(fault) = self
            .unreadable
            .read()
            .iter()
            .find(|channel| channel.sealed.id == channel_id)
        {
            tracing::warn!(%channel_id, err = %fault.error, "test of an unusable channel refused");
            return Err(RemoteError::new(
                ErrorCode::Internal,
                "This channel's saved credentials could not be read. Enter them again and save.",
            ));
        }
        let notifier = self.channels.get(channel_id).ok_or_else(|| {
            RemoteError::new(
                ErrorCode::BadRequest,
                "This channel is off or not set up yet. Turn it on and save its credentials.",
            )
        })?;
        let channel_name = self
            .channel_configs
            .read()
            .iter()
            .find(|config| config.id == channel_id)
            .map(|config| config.name.clone())
            .unwrap_or_else(|| "this channel".to_string());
        let now = uplink_core::time::now();
        let event = AlertEvent {
            alert_id: 0,
            rule_id: "test".into(),
            rule_name: "Test notification".into(),
            severity: Severity::Info,
            resolved: false,
            summary: format!(
                "This is a test from Arcane Uplink. If you can read this, channel '{channel_name}' works."
            ),
            details: BTreeMap::new(),
            ts_unix_ms: (now.unix_timestamp_nanos() / 1_000_000) as i64,
        };
        notifier
            .notify(&event)
            .await
            .map_err(|err| RemoteError::new(ErrorCode::Internal, err.to_string()))
    }

    /// [`Self::configure_reply`] without its reply.
    #[cfg(test)]
    async fn configure(
        &self,
        command: ConfigureCommand,
        actor: Option<String>,
    ) -> Result<(), RemoteError> {
        self.configure_reply(command, actor).await.map(|_| ())
    }

    /// `actor` identifies the requesting peer for acknowledgements and audits. Many-alert
    /// commands answer with [`Response::BulkResult`], the rest with [`Response::Ack`].
    async fn configure_reply(
        &self,
        command: ConfigureCommand,
        actor: Option<String>,
    ) -> Result<Response, RemoteError> {
        if let ConfigureCommand::TestChannel { channel_id } = &command {
            return self.test_channel(channel_id).await.map(|()| Response::Ack);
        }
        let _guard = self.config_lock.lock().await;
        match command {
            ConfigureCommand::UpsertRule(rule) => {
                Self::validate_rule(&rule)?;
                let mut rules = self.pillar.rules();
                match rules.iter_mut().find(|existing| existing.id == rule.id) {
                    Some(existing) => *existing = rule,
                    None => rules.push(rule),
                }
                self.save(RULES, &rules).await?;
                self.apply_rules(rules).await;
            }
            ConfigureCommand::DeleteRule { rule_id } => {
                let mut rules = self.pillar.rules();
                rules.retain(|rule| rule.id != rule_id);
                self.save(RULES, &rules).await?;
                self.apply_rules(rules).await;
            }
            ConfigureCommand::UpsertChannel(mut config) => {
                let channel_id = config.id.clone();
                Self::refuse_reserved(&channel_id)?;
                let stored = self.channel_config(&channel_id);
                config
                    .kind
                    .keep_stored_fields(stored.as_ref().map(|stored| &stored.kind))
                    .map_err(|err| RemoteError::new(ErrorCode::BadRequest, err.to_string()))?;
                let stale_secret = self.secret_is_stale(&config);
                // Turning encryption off is refused as long as a password
                // is saved, even one this save would remove.
                let plaintext = matches!(
                    config.kind,
                    ChannelKind::Smtp {
                        tls: SmtpTls::None,
                        ..
                    }
                );
                let secret = match stale_secret && !plaintext {
                    true => None,
                    false => self.secrets.get(&channel_id).ok().flatten(),
                };
                self.check_destination(&config, secret).await?;
                let mut configs = self.channel_configs.read().clone();
                match configs
                    .iter_mut()
                    .find(|existing| existing.id == channel_id)
                {
                    Some(existing) => *existing = config,
                    None => configs.push(config),
                }
                // Before the new settings are stored, so that no interruption
                // leaves the old password with them.
                if stale_secret {
                    self.secrets.delete(&channel_id).map_err(|err| {
                        RemoteError::new(
                            ErrorCode::Internal,
                            format!("removing secret for channel '{channel_id}': {err}"),
                        )
                    })?;
                }
                self.save_channels(configs, &channel_id).await?;
                self.rebuild_channel(&channel_id).await;
            }
            ConfigureCommand::DeleteChannel { channel_id } => {
                // A stored channel with a reserved id can be removed, but the
                // secret under that id is the agent's own and stays.
                let owns_secret = !ReservedIds::contains(&channel_id);
                if !owns_secret && !self.is_unreadable(&channel_id) {
                    Self::refuse_reserved(&channel_id)?;
                }
                let mut configs = self.channel_configs.read().clone();
                configs.retain(|config| config.id != channel_id);
                self.save_channels(configs, &channel_id).await?;
                self.channels.remove(&channel_id);
                if owns_secret {
                    if let Err(err) = self.secrets.delete(&channel_id) {
                        tracing::warn!(%channel_id, %err, "failed to delete channel secret");
                    }
                }
            }
            ConfigureCommand::SetChannelSecret { channel_id, secret } => {
                Self::refuse_reserved(&channel_id)?;
                // For a webhook/Discord/Slack channel the secret *is* the
                // destination, so it is validated before it is stored (F2).
                if let Some(config) = self.channel_config(&channel_id) {
                    self.check_destination(&config, Some(secret.0.clone()))
                        .await?;
                }
                self.secrets.set(&channel_id, &secret.0).map_err(|err| {
                    RemoteError::new(
                        ErrorCode::Internal,
                        format!("storing secret for channel '{channel_id}': {err}"),
                    )
                })?;
                self.rebuild_channel(&channel_id).await;
            }
            ConfigureCommand::SetQuietHours(quiet_hours) => {
                self.save(QUIET_HOURS, &quiet_hours).await?;
                self.pillar.set_quiet_hours(quiet_hours);
            }
            ConfigureCommand::AcknowledgeAlert { alert_id } => {
                let record = self.suppression_target(alert_id)?;
                if record.state == AlertState::Resolved {
                    return Err(RemoteError::new(
                        ErrorCode::BadRequest,
                        "That alert has already cleared.",
                    ));
                }
                let now = uplink_core::time::now_unix_ms();
                self.persistence
                    .acknowledge(alert_id, now, actor.clone())
                    .await
                    .map_err(AlertsService::read_error)?;
                self.pillar.acknowledge(alert_id, &record.context.dedup_key);
                let context = json!({ "alert_id": alert_id, "by": actor });
                self.audit_suppression("acknowledge", &record, now, context)
                    .await?;
            }
            ConfigureCommand::SnoozeAlert {
                alert_id,
                until_unix_ms,
            } => {
                let record = self.suppression_target(alert_id)?;
                let now = uplink_core::time::now_unix_ms();
                if until_unix_ms <= now {
                    return Err(RemoteError::new(
                        ErrorCode::BadRequest,
                        "Choose a snooze end time in the future.",
                    ));
                }
                self.persistence
                    .snooze(alert_id, Some(until_unix_ms))
                    .await
                    .map_err(AlertsService::read_error)?;
                self.pillar
                    .snooze(&record.context.dedup_key, Some(until_unix_ms));
                let context =
                    json!({ "alert_id": alert_id, "until_unix_ms": until_unix_ms, "by": actor });
                self.audit_suppression("snooze", &record, now, context)
                    .await?;
            }
            ConfigureCommand::UnsnoozeAlert { alert_id } => {
                let record = self.suppression_target(alert_id)?;
                let now = uplink_core::time::now_unix_ms();
                self.persistence
                    .snooze(alert_id, None)
                    .await
                    .map_err(AlertsService::read_error)?;
                self.pillar.snooze(&record.context.dedup_key, None);
                let context = json!({ "alert_id": alert_id, "by": actor });
                self.audit_suppression("unsnooze", &record, now, context)
                    .await?;
            }
            // Handled above, outside the config lock.
            ConfigureCommand::TestChannel { .. } => {}
            ConfigureCommand::AcknowledgeAlerts { alert_ids } => {
                return self
                    .bulk_by_ids(alert_ids, BulkAction::Acknowledge, actor)
                    .await;
            }
            ConfigureCommand::SnoozeAlerts {
                alert_ids,
                until_unix_ms,
            } => {
                return self
                    .bulk_by_ids(alert_ids, BulkAction::Snooze(until_unix_ms), actor)
                    .await;
            }
            ConfigureCommand::UnsnoozeAlerts { alert_ids } => {
                return self
                    .bulk_by_ids(alert_ids, BulkAction::Unsnooze, actor)
                    .await;
            }
            ConfigureCommand::AcknowledgeMatching { filter, range } => {
                return self
                    .bulk_matching(filter, range, BulkAction::Acknowledge, actor)
                    .await;
            }
            ConfigureCommand::SnoozeMatching {
                filter,
                range,
                until_unix_ms,
            } => {
                return self
                    .bulk_matching(filter, range, BulkAction::Snooze(until_unix_ms), actor)
                    .await;
            }
            ConfigureCommand::UnsnoozeMatching { filter, range } => {
                return self
                    .bulk_matching(filter, range, BulkAction::Unsnooze, actor)
                    .await;
            }
        }
        Ok(Response::Ack)
    }

    /// Runs `action` on the alerts of `alert_ids`; ids with no alert are reported as failed.
    async fn bulk_by_ids(
        &self,
        mut alert_ids: Vec<i64>,
        action: BulkAction,
        actor: Option<String>,
    ) -> Result<Response, RemoteError> {
        if alert_ids.len() > MAX_BULK_ALERT_IDS {
            return Err(RemoteError::new(
                ErrorCode::BadRequest,
                format!("Choose at most {MAX_BULK_ALERT_IDS} alerts at a time."),
            ));
        }
        action.check(uplink_core::time::now_unix_ms())?;
        alert_ids.sort_unstable();
        alert_ids.dedup();
        let records = self
            .persistence
            .records(&alert_ids)
            .map_err(AlertsService::read_error)?;
        let missing = alert_ids
            .into_iter()
            .filter(|id| {
                records
                    .binary_search_by_key(id, |record| record.id)
                    .is_err()
            })
            .map(|alert_id| BulkAlertFailure {
                alert_id,
                reason: "That alert no longer exists.".into(),
            })
            .collect();
        self.apply_bulk(records, action, actor, missing).await
    }

    /// Runs `action` on every firing alert a paged read with `filter` and `range` lists, resolved
    /// while the config lock is held.
    async fn bulk_matching(
        &self,
        filter: AlertFilter,
        range: TimeRange,
        action: BulkAction,
        actor: Option<String>,
    ) -> Result<Response, RemoteError> {
        action.check(uplink_core::time::now_unix_ms())?;
        let records = match filter.state {
            Some(AlertState::Resolved) => Vec::new(),
            _ => {
                let firing = AlertFilter {
                    state: Some(AlertState::Firing),
                    ..filter
                };
                self.persistence
                    .matching(&firing, range, &self.pillar.rules())
                    .map_err(AlertsService::read_error)?
            }
        };
        self.apply_bulk(records, action, actor, Vec::new()).await
    }

    /// Applies `action` to `records` in one store write that also holds every audit row, then
    /// to the engine's suppressions. `failed` carries refusals found before the records loaded.
    async fn apply_bulk(
        &self,
        records: Vec<AlertRecord>,
        action: BulkAction,
        actor: Option<String>,
        mut failed: Vec<BulkAlertFailure>,
    ) -> Result<Response, RemoteError> {
        let (records, cleared): (Vec<_>, Vec<_>) = records.into_iter().partition(|record| {
            action != BulkAction::Acknowledge || record.state != AlertState::Resolved
        });
        failed.extend(cleared.into_iter().map(|record| BulkAlertFailure {
            alert_id: record.id,
            reason: "That alert has already cleared.".into(),
        }));
        failed.sort_by_key(|failure| failure.alert_id);
        if !records.is_empty() {
            let now = uplink_core::time::now_unix_ms();
            let ids: Vec<i64> = records.iter().map(|record| record.id).collect();
            let audits = records
                .iter()
                .map(|record| {
                    StoreAlertsPersistence::suppression_audit(
                        action.kind(),
                        record,
                        now,
                        action.context(record.id, &actor),
                    )
                })
                .collect();
            let written = match action {
                BulkAction::Acknowledge => {
                    self.persistence
                        .acknowledge_many(ids, now, actor.clone(), audits)
                        .await
                }
                BulkAction::Snooze(until) => {
                    self.persistence.snooze_many(ids, Some(until), audits).await
                }
                BulkAction::Unsnooze => self.persistence.snooze_many(ids, None, audits).await,
            };
            written.map_err(AlertsService::read_error)?;
            for record in &records {
                let key = &record.context.dedup_key;
                match action {
                    BulkAction::Acknowledge => self.pillar.acknowledge(record.id, key),
                    BulkAction::Snooze(until) => self.pillar.snooze(key, Some(until)),
                    BulkAction::Unsnooze => self.pillar.snooze(key, None),
                }
            }
        }
        Ok(Response::BulkResult(BulkAlertResult {
            done: u32::try_from(records.len()).unwrap_or(u32::MAX),
            failed,
        }))
    }
}

/// The suppression change a many-alert command makes to each of its alerts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BulkAction {
    Acknowledge,
    Snooze(UnixMs),
    Unsnooze,
}

impl BulkAction {
    /// Refuses the whole command the way the single-alert command would.
    fn check(self, now_unix_ms: UnixMs) -> Result<(), RemoteError> {
        match self {
            Self::Snooze(until) if until <= now_unix_ms => Err(RemoteError::new(
                ErrorCode::BadRequest,
                "Choose a snooze end time in the future.",
            )),
            _ => Ok(()),
        }
    }

    /// The `actions_log` kind the single-alert command audits under.
    fn kind(self) -> &'static str {
        match self {
            Self::Acknowledge => "acknowledge",
            Self::Snooze(_) => "snooze",
            Self::Unsnooze => "unsnooze",
        }
    }

    /// The audit context the single-alert command records.
    fn context(self, alert_id: i64, actor: &Option<String>) -> serde_json::Value {
        match self {
            Self::Snooze(until_unix_ms) => {
                json!({ "alert_id": alert_id, "until_unix_ms": until_unix_ms, "by": actor })
            }
            Self::Acknowledge | Self::Unsnooze => json!({ "alert_id": alert_id, "by": actor }),
        }
    }
}

impl AlertsHub {
    /// Raises an agent-defined alert (see [`AlertsPillar::raise_builtin`]):
    /// records it, toasts every connected UI and publishes `Event::Fired`.
    /// It never passes through [`Self::handle_input`], so it cannot re-enter
    /// anything tapping the pillar inputs.
    pub async fn raise_builtin(&self, alert: super::BuiltinAlert) {
        let desktop: Arc<dyn Notifier> = Arc::new(
            super::notify::desktop::DesktopToastNotifier::new(self.toasts.clone()),
        );
        let Some(event) = self
            .pillar
            .raise_builtin(alert, desktop, self.persistence.clone())
            .await
        else {
            return;
        };
        self.publish(event.alert_id, event.resolved);
    }
}

pub struct AlertsService {
    hub: Arc<AlertsHub>,
    /// Lifecycle and toast messages subscribers missed by falling behind.
    lag: Arc<LagCounter>,
}

impl AlertsService {
    pub fn new(hub: Arc<AlertsHub>) -> Self {
        Self {
            hub,
            lag: Arc::new(LagCounter::new("alerts stream", LAG_WARN_INTERVAL)),
        }
    }

    /// Messages alert subscribers missed by falling behind, ever.
    pub fn lagged_total(&self) -> u64 {
        self.lag.missed_total()
    }

    fn read_error(err: PersistenceError) -> RemoteError {
        RemoteError::new(ErrorCode::Internal, err.to_string())
    }

    /// Windows user SID or Unix uid of the requesting peer.
    fn actor(ctx: &RequestContext) -> String {
        match &ctx.peer {
            PeerCredentials::Windows(peer) => peer.user_sid.clone(),
            PeerCredentials::Unix(peer) => format!("uid {}", peer.uid),
        }
    }

    /// Forwards a broadcast into a subscription until the subscriber leaves.
    fn forward<E: Clone + Send + 'static>(
        mut source: broadcast::Receiver<E>,
        map: fn(E) -> Event,
        lag: Arc<LagCounter>,
    ) -> mpsc::Receiver<Event> {
        let (tx, rx) = mpsc::channel(EVENT_BUFFER);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = tx.closed() => break,
                    item = source.recv() => match item {
                        Ok(item) => {
                            if tx.send(map(item)).await.is_err() {
                                break;
                            }
                        }
                        Err(RecvError::Lagged(skipped)) => {
                            lag.record(skipped);
                        }
                        Err(RecvError::Closed) => break,
                    },
                }
            }
        });
        rx
    }
}

#[async_trait]
impl PillarService for AlertsService {
    type Command = Command;
    type Topic = Topic;

    async fn handle(
        &self,
        command: Command,
        ctx: &RequestContext,
    ) -> Result<Response, RemoteError> {
        match command {
            Command::Read(ReadCommand::Rules) => Ok(Response::Rules(self.hub.pillar.rules())),
            Command::Read(ReadCommand::RuleActivity) => {
                Ok(Response::RuleActivity(self.hub.pillar.rule_activity()))
            }
            Command::Read(ReadCommand::Channels) => {
                Ok(Response::Channels(self.hub.channel_views()))
            }
            Command::Read(ReadCommand::QuietHours) => {
                Ok(Response::QuietHours(self.hub.pillar.quiet_hours()))
            }
            Command::Read(ReadCommand::Alerts { query, state }) => self
                .hub
                .persistence
                .alerts(query, state)
                .map(Response::Alerts)
                .map_err(Self::read_error),
            Command::Read(ReadCommand::AlertsPage(request)) => self
                .hub
                .persistence
                .alerts_page(&request, &self.hub.pillar.rules())
                .map(Response::AlertsPage)
                .map_err(Self::read_error),
            Command::Read(ReadCommand::ActionsLog { query }) => self
                .hub
                .persistence
                .actions_log(query)
                .map(Response::ActionsLog)
                .map_err(Self::read_error),
            Command::Configure(command) => {
                // Second, narrower gate than the tier check (finding F4): on
                // Windows the commands that make the LocalSystem agent send
                // need an interactive caller, and the SSRF
                // policy bounds where they go. `TestChannel` carries only
                // an id, so the flat table can't see past it to a channel
                // kind the way `UpsertChannel` can - resolve the *stored*
                // channel's kind here and refine with the same
                // `ConsentPolicy::channel_class`: a desktop
                // toast has no egress surface, so test-sending one is an
                // ordinary settings change. An id with no stored channel
                // stays `Egress` (fail closed).
                let class = match &command {
                    ConfigureCommand::TestChannel { channel_id } => self
                        .hub
                        .channel_config(channel_id)
                        .map(|config| ConsentPolicy::channel_class(&config.kind))
                        .unwrap_or(ConsentClass::Egress),
                    _ => command.consent_class(),
                };
                if let AuthzDecision::Deny { reason } = ConsentGate::check(&ctx.peer, class) {
                    return Err(RemoteError::new(ErrorCode::PermissionDenied, reason));
                }
                self.hub
                    .configure_reply(command, Some(Self::actor(ctx)))
                    .await
            }
        }
    }

    async fn subscribe(
        &self,
        topic: Topic,
        _ctx: &RequestContext,
    ) -> Result<mpsc::Receiver<Event>, RemoteError> {
        Ok(match topic {
            Topic::Lifecycle => Self::forward(
                self.hub.lifecycle.subscribe(),
                |event| event,
                self.lag.clone(),
            ),
            Topic::Toasts => Self::forward(
                self.hub.toasts.tx.subscribe(),
                Event::Toast,
                self.lag.clone(),
            ),
        })
    }
}

#[cfg(test)]
mod tests;
