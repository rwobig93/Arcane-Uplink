//! `alerts` pillar: [`AlertsHub`] (engine, configuration persisted through the
//! settings store, lifecycle and toast fan-out) and [`AlertsService`], its IPC
//! service.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::RwLock;
use serde::Serialize;
use serde_json::json;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, mpsc, Mutex};
use uplink_collectors::error::PersistError;
use uplink_collectors::service::{settings_key, SettingsStore};
use uplink_proto::alerts::{
    AlertFilter, AlertInput, AlertRecord, AlertState, BulkAlertFailure, BulkAlertResult,
    ChannelConfig, ChannelView, Command, ConfigureCommand, Event, ExclusionField, ExclusionPattern,
    QuietHours, ReadCommand, Response, Rule, RuleKind, SeriesName, Severity, ToastNotification,
    Topic, MAX_BULK_ALERT_IDS, PILLAR,
};
use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::query::{TimeRange, UnixMs};
use uplink_proto::transport::PeerCredentials;

use crate::events::names::EventNames;

use super::channel_cipher::{ChannelFieldCipher, UnreadableChannel};
use super::channel_contract::WriteOnlyChannelFields;
use super::lifecycle::AlertEvent;
use super::local_clock::LocalClock;
use super::notify::desktop::ToastSink;
use super::notify::sender::HttpSender;
use super::notify::{build_notifier, ChannelRegistry, Notifier, NotifierError};
use super::persistence::{PersistenceError, StoreAlertsPersistence};
use super::secrets::SecretStore;
use super::AlertsPillar;
use crate::authz::{AuthzDecision, ConsentClass, ConsentClassified, ConsentGate, ConsentPolicy};
use crate::dispatch::{PillarService, RequestContext};

const RULES: &str = "rules";
const CHANNELS: &str = "channels";
const QUIET_HOURS: &str = "quiet_hours";
const EVENT_BUFFER: usize = 64;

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
}

pub struct AlertsHub {
    pillar: AlertsPillar<StoreAlertsPersistence>,
    persistence: Arc<StoreAlertsPersistence>,
    settings: Arc<dyn SettingsStore>,
    secrets: Arc<dyn SecretStore>,
    channels: Arc<ChannelRegistry>,
    channel_configs: RwLock<Vec<ChannelConfig>>,
    /// Stored channels whose encrypted fields cannot be read.
    unreadable: RwLock<Vec<UnreadableChannel>>,
    cipher: ChannelFieldCipher,
    sender: HttpSender,
    toasts: Arc<BroadcastToastSink>,
    lifecycle: broadcast::Sender<Event>,
    config_lock: Mutex<()>,
}

impl AlertsHub {
    /// Loads rules, channels and quiet hours from the settings store.
    pub async fn load(deps: AlertsHubDeps) -> Result<Arc<Self>, PersistError> {
        // Strict destination policy, bounded timeouts, no redirects (F2).
        let sender = HttpSender::production()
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
        };
        hub.restore_suppressions();
        Ok(Arc::new(hub))
    }

    fn key(name: &str) -> String {
        settings_key(PILLAR, name)
    }

    /// Re-applies acknowledgements and unexpired snoozes persisted before a
    /// restart.
    fn restore_suppressions(&self) {
        let now = uplink_core::time::now_unix_ms();
        let records = match self.persistence.suppressions(now) {
            Ok(records) => records,
            Err(err) => {
                tracing::warn!(%err, "alert acknowledgements and snoozes not restored");
                return;
            }
        };
        for record in records {
            let key = &record.context.dedup_key;
            if record.acknowledged_at_unix_ms.is_some() && record.state == AlertState::Firing {
                self.pillar.acknowledge(key);
            }
            if let Some(until) = record.snoozed_until_unix_ms.filter(|until| *until > now) {
                self.pillar.snooze(key, Some(until));
            }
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
    pub fn watched_series(
        &self,
    ) -> tokio::sync::watch::Receiver<Arc<std::collections::HashSet<String>>> {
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
            match self.persistence.record(event.alert_id) {
                Ok(Some(record)) => {
                    let _ = self.lifecycle.send(if event.resolved {
                        Event::Resolved(record)
                    } else {
                        Event::Fired(record)
                    });
                }
                Ok(None) => tracing::warn!(alert_id = event.alert_id, "alert row missing"),
                Err(err) => {
                    tracing::warn!(alert_id = event.alert_id, %err, "failed to read alert row")
                }
            }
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

    /// Item 20-16: at most this many exclusion patterns per rule.
    const MAX_EXCLUSIONS: usize = 32;
    /// Item 20-16: at most this many characters per exclusion pattern.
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

    /// `channel_id` names the data key's secret entry, not a channel.
    fn refuse_reserved(channel_id: &str) -> Result<(), RemoteError> {
        match ChannelFieldCipher::is_reserved(channel_id) {
            true => Err(RemoteError::new(
                ErrorCode::BadRequest,
                "That channel name is reserved. Choose another.",
            )),
            false => Ok(()),
        }
    }

    /// One line per stored channel whose encrypted fields cannot be read.
    pub fn channel_faults(&self) -> Vec<String> {
        self.unreadable
            .read()
            .iter()
            .map(|channel| format!("channel '{}': {}", channel.sealed.id, channel.error))
            .collect()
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
                let secret_set = self
                    .secrets
                    .get(&config.id)
                    .is_ok_and(|secret| secret.is_some());
                let mut config = config.clone();
                config.kind.redact_for_read(self.sender.guard());
                ChannelView { config, secret_set }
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
        match self.notifier_for(&config, None).await {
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

    /// Builds `config`'s notifier. `secret_override` is the secret being set
    /// by the command in flight, so a new value is validated before it is
    /// stored rather than after.
    async fn notifier_for(
        &self,
        config: &ChannelConfig,
        secret_override: Option<String>,
    ) -> Result<Arc<dyn Notifier>, NotifierError> {
        let secret = match secret_override {
            Some(secret) => Some(secret),
            None => self
                .secrets
                .get(&config.id)
                .map_err(|err| NotifierError::Config(err.to_string()))?,
        };
        build_notifier(config, secret, self.sender.clone(), self.toasts.clone()).await
    }

    /// Save-time destination check (F2): refuses to persist a channel the
    /// agent must not send to. Any other build failure - notably "no secret
    /// set yet" - is not a reason to reject the configuration.
    async fn check_destination(
        &self,
        config: &ChannelConfig,
        secret_override: Option<String>,
    ) -> Result<(), RemoteError> {
        match self.notifier_for(config, secret_override).await {
            Err(NotifierError::Destination(rejection)) => Err(RemoteError::new(
                ErrorCode::BadRequest,
                rejection.to_string(),
            )),
            _ => Ok(()),
        }
    }

    async fn test_channel(&self, channel_id: &str) -> Result<(), RemoteError> {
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
                self.pillar.set_rules(rules);
            }
            ConfigureCommand::DeleteRule { rule_id } => {
                let mut rules = self.pillar.rules();
                rules.retain(|rule| rule.id != rule_id);
                self.save(RULES, &rules).await?;
                self.pillar.set_rules(rules);
            }
            ConfigureCommand::UpsertChannel(mut config) => {
                let channel_id = config.id.clone();
                Self::refuse_reserved(&channel_id)?;
                let stored = self.channel_config(&channel_id);
                config
                    .kind
                    .keep_stored_fields(stored.as_ref().map(|stored| &stored.kind))
                    .map_err(|err| RemoteError::new(ErrorCode::BadRequest, err.to_string()))?;
                self.check_destination(&config, None).await?;
                let mut configs = self.channel_configs.read().clone();
                match configs
                    .iter_mut()
                    .find(|existing| existing.id == channel_id)
                {
                    Some(existing) => *existing = config,
                    None => configs.push(config),
                }
                self.save_channels(configs, &channel_id).await?;
                self.rebuild_channel(&channel_id).await;
            }
            ConfigureCommand::DeleteChannel { channel_id } => {
                Self::refuse_reserved(&channel_id)?;
                let mut configs = self.channel_configs.read().clone();
                configs.retain(|config| config.id != channel_id);
                self.save_channels(configs, &channel_id).await?;
                self.channels.remove(&channel_id);
                if let Err(err) = self.secrets.delete(&channel_id) {
                    tracing::warn!(%channel_id, %err, "failed to delete channel secret");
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
                self.pillar.acknowledge(&record.context.dedup_key);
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
                    BulkAction::Acknowledge => self.pillar.acknowledge(key),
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
        match self.persistence.record(event.alert_id) {
            Ok(Some(record)) => {
                let _ = self.lifecycle.send(Event::Fired(record));
            }
            Ok(None) => tracing::warn!(alert_id = event.alert_id, "alert row missing"),
            Err(err) => tracing::warn!(alert_id = event.alert_id, %err, "failed to read alert row"),
        }
    }
}

pub struct AlertsService {
    hub: Arc<AlertsHub>,
}

impl AlertsService {
    pub fn new(hub: Arc<AlertsHub>) -> Self {
        Self { hub }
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
                            tracing::debug!(skipped, "alerts subscriber lagged");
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
            Topic::Lifecycle => Self::forward(self.hub.lifecycle.subscribe(), |event| event),
            Topic::Toasts => Self::forward(self.hub.toasts.tx.subscribe(), Event::Toast),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::notify::gotify::TOKEN_HEADER;
    use crate::alerts::notify::webhook::WebhookNotifier;
    use crate::alerts::secrets::FileSecretStore;
    use crate::runtime::persistence::StoreBridge;
    use crate::runtime::test_support::TempStore;
    use uplink_collectors::service::MemorySettingsStore;
    use uplink_core::action::ActionOutcome;
    use uplink_proto::alerts::{ChannelKind, Comparison, RuleKind, Secret, SmtpTls};
    use uplink_proto::installs::InstallChangeKind;
    use uplink_proto::network::ActivityKind;
    use uplink_proto::query::{EventQuery, TimeRange};
    use uplink_proto::transport::WindowsPeer;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// An interactive Windows caller; `elevated` is the token's elevation.
    /// Any interactive caller may make the agent send.
    fn ctx(elevated: bool) -> RequestContext {
        token_ctx(elevated, true)
    }

    /// A Windows caller with an explicit INTERACTIVE SID bit, so a
    /// non-interactive (service, network or batch logon) token can be tested.
    fn token_ctx(elevated: bool, interactive: bool) -> RequestContext {
        RequestContext {
            peer: PeerCredentials::Windows(WindowsPeer {
                pid: 1,
                user_sid: "S-1-5-21-1-2-3-1001".into(),
                is_local_system: false,
                is_elevated_admin: elevated,
                is_interactive: interactive,
            }),
            protocol_version: 1,
        }
    }

    fn all() -> EventQuery {
        EventQuery::new(TimeRange::new(0, i64::MAX), 10)
    }

    fn deps(temp: &TempStore, settings: Arc<dyn SettingsStore>) -> AlertsHubDeps {
        AlertsHubDeps {
            persistence: StoreAlertsPersistence::new(temp.store.alerts()),
            settings,
            secrets: Arc::new(FileSecretStore::new(temp.path("secrets.json"))),
            clock: Arc::new(LocalClock::utc()),
        }
    }

    async fn hub(temp: &TempStore, settings: Arc<dyn SettingsStore>) -> Arc<AlertsHub> {
        AlertsHub::load(deps(temp, settings)).await.unwrap()
    }

    fn rule() -> Rule {
        Rule {
            id: "cpu".into(),
            name: "CPU".into(),
            enabled: true,
            severity: Severity::Warning,
            kind: RuleKind::MetricThreshold {
                series: "resources.cpu.total_pct".into(),
                comparison: Comparison::Above,
                threshold: 90.0,
                hysteresis: 5.0,
                for_ms: 0,
            },
            channels: vec![],
            cooldown_secs: 0,
        }
    }

    #[tokio::test]
    async fn upsert_rule_refuses_malformed_reading_names_but_keeps_unknown_valid_ones() {
        let temp = TempStore::open().await;
        let hub = hub(&temp, Arc::new(MemorySettingsStore::default())).await;
        let named = |series: &str| {
            let mut rule = rule();
            if let RuleKind::MetricThreshold { series: slot, .. } = &mut rule.kind {
                *slot = series.into();
            }
            rule
        };

        let err = hub
            .configure(ConfigureCommand::UpsertRule(named("CPU total")), None)
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::BadRequest);
        assert_eq!(
            err.message,
            "'CPU total' is not a valid reading name. Pick one from the list."
        );
        assert!(hub.pillar.rules().is_empty(), "nothing was persisted");

        hub.configure(
            ConfigureCommand::UpsertRule(named("resources.gpu.util_pct[7]")),
            None,
        )
        .await
        .unwrap();
        assert_eq!(hub.pillar.rules().len(), 1);
    }

    #[tokio::test]
    async fn configuration_persists_across_reloads() {
        let temp = TempStore::open().await;
        let settings: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        let quiet_hours = QuietHours {
            enabled: true,
            start_minute_of_day: 60,
            end_minute_of_day: 120,
        };
        let first = hub(&temp, settings.clone()).await;
        first
            .configure(ConfigureCommand::UpsertRule(rule()), None)
            .await
            .unwrap();
        first
            .configure(ConfigureCommand::SetQuietHours(quiet_hours), None)
            .await
            .unwrap();

        let reloaded = hub(&temp, settings).await;
        assert_eq!(reloaded.pillar.rules(), vec![rule()]);
        assert_eq!(reloaded.pillar.quiet_hours(), quiet_hours);
    }

    fn network_rule(exclude: Vec<uplink_proto::alerts::ExclusionPattern>) -> Rule {
        Rule {
            id: "network".into(),
            name: "Network".into(),
            enabled: true,
            severity: Severity::Warning,
            kind: RuleKind::NetworkActivity {
                app_identity_id: None,
                kinds: vec![ActivityKind::NewAppConnection],
                exclude,
            },
            channels: vec![],
            cooldown_secs: 0,
        }
    }

    /// Item 20-16: an invalid pattern, one over the length cap, too many
    /// patterns, or a field this `RuleKind` cannot use are all refused on
    /// `UpsertRule` rather than silently dropped or truncated, and nothing
    /// is persisted when they are; a valid rule upserts and round-trips.
    #[tokio::test]
    async fn upsert_rule_rejects_invalid_or_out_of_bounds_exclusions() {
        use uplink_proto::alerts::{ExclusionField, ExclusionPattern};

        let temp = TempStore::open().await;
        let hub = hub(&temp, Arc::new(MemorySettingsStore::default())).await;

        let invalid_regex = network_rule(vec![ExclusionPattern {
            field: ExclusionField::Name,
            pattern: "(unterminated".into(),
        }]);
        let err = hub
            .configure(ConfigureCommand::UpsertRule(invalid_regex), None)
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::BadRequest);
        assert_eq!(err.message, "'(unterminated' is not a valid pattern.");
        assert!(hub.pillar.rules().is_empty(), "nothing was persisted");

        let too_long = network_rule(vec![ExclusionPattern {
            field: ExclusionField::Name,
            pattern: "a".repeat(513),
        }]);
        let err = hub
            .configure(ConfigureCommand::UpsertRule(too_long), None)
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::BadRequest);
        assert_eq!(err.message, "A pattern can be at most 512 characters.");

        let too_many = network_rule(
            (0..33)
                .map(|i| ExclusionPattern {
                    field: ExclusionField::Name,
                    pattern: format!("app-{i}"),
                })
                .collect(),
        );
        let err = hub
            .configure(ConfigureCommand::UpsertRule(too_many), None)
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::BadRequest);
        assert_eq!(err.message, "A rule can skip at most 32 items.");

        // `Publisher` is an `InstallChange` field, not a `NetworkActivity` one.
        let wrong_field = network_rule(vec![ExclusionPattern {
            field: ExclusionField::Publisher,
            pattern: "contoso".into(),
        }]);
        let err = hub
            .configure(ConfigureCommand::UpsertRule(wrong_field), None)
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::BadRequest);
        assert_eq!(
            err.message,
            "Network rules cannot skip by publisher; use name or path."
        );

        let valid = network_rule(vec![
            ExclusionPattern {
                field: ExclusionField::Name,
                pattern: "chrome".into(),
            },
            ExclusionPattern {
                field: ExclusionField::Path,
                pattern: r"^c:\\windows\\".into(),
            },
        ]);
        hub.configure(ConfigureCommand::UpsertRule(valid.clone()), None)
            .await
            .expect("a valid rule upserts");
        assert_eq!(hub.pillar.rules(), vec![valid]);
    }

    /// The `InstallChange` side of the same validation: `Path` is not valid
    /// for it, `Publisher` is.
    #[tokio::test]
    async fn upsert_rule_rejects_a_path_exclusion_on_an_install_change_rule() {
        use uplink_proto::alerts::{ExclusionField, ExclusionPattern};

        let temp = TempStore::open().await;
        let hub = hub(&temp, Arc::new(MemorySettingsStore::default())).await;
        let rule = Rule {
            id: "install".into(),
            name: "Install".into(),
            enabled: true,
            severity: Severity::Info,
            kind: RuleKind::InstallChange {
                kinds: vec![InstallChangeKind::Installed],
                source: None,
                exclude: vec![ExclusionPattern {
                    field: ExclusionField::Path,
                    pattern: "anything".into(),
                }],
            },
            channels: vec![],
            cooldown_secs: 0,
        };
        let err = hub
            .configure(ConfigureCommand::UpsertRule(rule), None)
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::BadRequest);
        assert_eq!(
            err.message,
            "Install rules cannot skip by program path; use name or publisher."
        );
    }

    #[tokio::test]
    async fn fired_inputs_publish_lifecycle_records() {
        let temp = TempStore::open().await;
        let hub = hub(&temp, Arc::new(MemorySettingsStore::default())).await;
        hub.configure(ConfigureCommand::UpsertRule(rule()), None)
            .await
            .unwrap();
        let mut lifecycle = hub.lifecycle.subscribe();
        hub.handle_input(&cpu(95.0, 1_000)).await;
        match lifecycle.try_recv().unwrap() {
            Event::Fired(record) => {
                assert_eq!(record.rule_id, "cpu");
                assert_eq!(record.fired_unix_ms, 1_000);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_fired_user_alert_writes_no_event_log_row() {
        use crate::alerts::fan_in::AlertFanIn;
        use crate::events::EventSink;
        use uplink_core::collector::{Collector, PrivilegeMode};

        let temp = TempStore::open().await;
        let hub = hub(&temp, Arc::new(MemorySettingsStore::default())).await;
        hub.configure(ConfigureCommand::UpsertRule(rule()), None)
            .await
            .unwrap();
        let mut lifecycle = hub.lifecycle.subscribe();
        let (events, mut drafts) = EventSink::channel(16);
        let (fan_in, sink) = AlertFanIn::new(hub.clone(), PrivilegeMode::Degraded, 4);
        let fan_in = fan_in.with_events(events);
        fan_in.start().await.unwrap();
        assert!(sink.emit(cpu(95.0, 1_000)));
        let event = tokio::time::timeout(std::time::Duration::from_secs(5), lifecycle.recv())
            .await
            .expect("the alert fires")
            .unwrap();
        assert_eq!(fired(event).rule_id, "cpu");
        fan_in.stop().await.unwrap();
        assert!(
            drafts.try_recv().is_err(),
            "a fired user alert must not add an event-log row"
        );
    }

    fn cpu(value: f64, ts_unix_ms: i64) -> AlertInput {
        AlertInput::Metric {
            series: "resources.cpu.total_pct".into(),
            value,
            ts_unix_ms,
        }
    }

    fn fired(event: Event) -> AlertRecord {
        match event {
            Event::Fired(record) => record,
            other => panic!("expected a fired record, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn acknowledgement_is_audited_and_survives_a_reload() {
        let temp = TempStore::open().await;
        let settings: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        let first = hub(&temp, settings.clone()).await;
        first
            .configure(ConfigureCommand::UpsertRule(rule()), None)
            .await
            .unwrap();
        let mut lifecycle = first.lifecycle.subscribe();
        first.handle_input(&cpu(95.0, 1_000)).await;
        let record = fired(lifecycle.try_recv().unwrap());
        assert!(!record.notifications_suppressed);

        first
            .configure(
                ConfigureCommand::AcknowledgeAlert {
                    alert_id: record.id,
                },
                Some("S-1-5-21-7".into()),
            )
            .await
            .unwrap();
        let acknowledged = first.persistence.record(record.id).unwrap().unwrap();
        assert_eq!(acknowledged.acknowledged_by.as_deref(), Some("S-1-5-21-7"));
        assert!(acknowledged.acknowledged_at_unix_ms.is_some());
        let all = StoreBridge::rows(uplink_proto::query::EventQuery::new(
            uplink_proto::query::TimeRange::new(0, i64::MAX),
            10,
        ));
        let audits = temp
            .store
            .alerts()
            .query_actions(Some("cpu"), Some("acknowledge"), all)
            .unwrap();
        assert_eq!(audits.len(), 1);

        let reloaded = hub(&temp, settings).await;
        let mut lifecycle = reloaded.lifecycle.subscribe();
        reloaded.handle_input(&cpu(95.0, 2_000)).await;
        assert!(
            fired(lifecycle.try_recv().unwrap()).notifications_suppressed,
            "the acknowledgement is restored from the store"
        );
    }

    #[tokio::test]
    async fn an_alerts_page_counts_the_filter_and_the_state_separately() {
        use uplink_proto::alerts::{AlertFilter, AlertPageRequest};

        let temp = TempStore::open().await;
        let hub = hub(&temp, Arc::new(MemorySettingsStore::default())).await;
        hub.configure(ConfigureCommand::UpsertRule(rule()), None)
            .await
            .unwrap();
        let repo = temp.store.alerts();
        let mut ids = Vec::new();
        for n in 0..6_i64 {
            let rule_id = if n < 5 { "cpu" } else { "gone" };
            ids.push(
                repo.fire(uplink_store::repos::alerts::NewAlert {
                    rule_id: rule_id.into(),
                    fired_at: uplink_core::time::Timestamp::from_unix_timestamp(1_000 + n).unwrap(),
                    severity: "warning".into(),
                    context_json: None,
                })
                .await
                .unwrap(),
            );
        }
        for id in &ids[..2] {
            repo.acknowledge(*id, 9_000, None).await.unwrap();
        }
        repo.resolve(
            ids[5],
            uplink_core::time::Timestamp::from_unix_timestamp(5_000).unwrap(),
        )
        .await
        .unwrap();

        let service = AlertsService::new(hub);
        let page = |filter: AlertFilter, offset: u32, limit: u32| {
            let service = &service;
            async move {
                let request = AlertPageRequest {
                    filter,
                    range: TimeRange::new(0, i64::MAX),
                    offset,
                    limit,
                };
                match service
                    .handle(Command::Read(ReadCommand::AlertsPage(request)), &ctx(false))
                    .await
                    .unwrap()
                {
                    Response::AlertsPage(page) => page,
                    other => panic!("unexpected response {other:?}"),
                }
            }
        };
        let firing = AlertFilter {
            state: Some(uplink_proto::alerts::AlertState::Firing),
            ..AlertFilter::default()
        };

        let all = page(firing.clone(), 0, 2).await;
        assert_eq!(
            (all.total, all.unfiltered_total, all.records.len()),
            (5, 5, 2)
        );
        let tail = page(firing.clone(), 4, 2).await;
        assert_eq!(tail.records.len(), 1);

        let unacknowledged = AlertFilter {
            unacknowledged_only: true,
            ..firing.clone()
        };
        let open = page(unacknowledged, 0, 25).await;
        assert_eq!((open.total, open.unfiltered_total), (3, 5));
        assert!(open
            .records
            .iter()
            .all(|r| r.acknowledged_at_unix_ms.is_none()));

        let by_rule_name = AlertFilter {
            text: Some("cpu".into()),
            unacknowledged_only: true,
            ..AlertFilter::default()
        };
        let named = page(by_rule_name, 1, 25).await;
        assert_eq!((named.total, named.unfiltered_total), (3, 6));
        assert_eq!(named.records.len(), 2);
        assert!(named.records.iter().all(|r| r.rule_id == "cpu"));

        let none = page(
            AlertFilter {
                text: Some("nothing like this".into()),
                ..AlertFilter::default()
            },
            0,
            25,
        )
        .await;
        assert_eq!((none.total, none.unfiltered_total), (0, 6));
    }

    #[tokio::test]
    async fn snooze_suppresses_until_unsnoozed_and_rejects_past_deadlines() {
        let temp = TempStore::open().await;
        let hub = hub(&temp, Arc::new(MemorySettingsStore::default())).await;
        hub.configure(ConfigureCommand::UpsertRule(rule()), None)
            .await
            .unwrap();
        let mut lifecycle = hub.lifecycle.subscribe();
        hub.handle_input(&cpu(95.0, 1_000)).await;
        let record = fired(lifecycle.try_recv().unwrap());

        let past = ConfigureCommand::SnoozeAlert {
            alert_id: record.id,
            until_unix_ms: 1,
        };
        assert_eq!(
            hub.configure(past, None).await.unwrap_err().code,
            ErrorCode::BadRequest
        );
        let until_unix_ms = uplink_core::time::now_unix_ms() + 3_600_000;
        hub.configure(
            ConfigureCommand::SnoozeAlert {
                alert_id: record.id,
                until_unix_ms,
            },
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            hub.persistence
                .record(record.id)
                .unwrap()
                .unwrap()
                .snoozed_until_unix_ms,
            Some(until_unix_ms)
        );

        let refire = |resolve_ts: i64| {
            let hub = hub.clone();
            async move {
                hub.handle_input(&cpu(10.0, resolve_ts)).await;
                hub.handle_input(&cpu(95.0, resolve_ts + 1)).await;
            }
        };
        refire(2_000).await;
        assert!(matches!(lifecycle.try_recv().unwrap(), Event::Resolved(_)));
        assert!(fired(lifecycle.try_recv().unwrap()).notifications_suppressed);

        hub.configure(
            ConfigureCommand::UnsnoozeAlert {
                alert_id: record.id,
            },
            None,
        )
        .await
        .unwrap();
        refire(3_000).await;
        assert!(matches!(lifecycle.try_recv().unwrap(), Event::Resolved(_)));
        assert!(!fired(lifecycle.try_recv().unwrap()).notifications_suppressed);
    }

    /// Inserts one firing alert per `(rule_id, summary)` in a single store write; returns their
    /// ids in the same order. Each gets its own dedup key.
    async fn insert_alerts(
        store: &uplink_store::Store,
        rows: Vec<(&'static str, String)>,
    ) -> Vec<i64> {
        store
            .writer()
            .submit_returning(move |tx| {
                let mut stmt = tx.prepare(
                    "INSERT INTO alerts (rule_id, fired_at_unix_ms, severity, context_json)
                     VALUES (?1, ?2, 'warning', ?3)",
                )?;
                let mut ids = Vec::with_capacity(rows.len());
                for (n, (rule_id, summary)) in rows.into_iter().enumerate() {
                    let context = json!({
                        "context": {
                            "summary": summary,
                            "dedup_key": format!("{rule_id}|{n}"),
                            "details": {},
                        },
                        "notifications_suppressed": false,
                    });
                    stmt.execute(rusqlite::params![
                        rule_id,
                        1_000 + n as i64,
                        context.to_string()
                    ])?;
                    ids.push(tx.last_insert_rowid());
                }
                Ok(ids)
            })
            .await
            .unwrap()
    }

    fn bulk_result(response: Response) -> BulkAlertResult {
        match response {
            Response::BulkResult(result) => result,
            other => panic!("expected a bulk result, got {other:?}"),
        }
    }

    fn audits(store: &uplink_store::Store, kind: &str) -> Vec<serde_json::Value> {
        let all = StoreBridge::rows(EventQuery::new(TimeRange::new(0, i64::MAX), u32::MAX));
        store
            .alerts()
            .query_actions(None, Some(kind), all)
            .unwrap()
            .into_iter()
            .map(|row| serde_json::from_str(&row.record.context_json.unwrap()).unwrap())
            .collect()
    }

    /// With the production writer batch (1 s flush) a per-alert commit would take minutes; a
    /// many-alert command must wait for one commit.
    #[tokio::test]
    async fn bulk_commands_on_200_alerts_commit_once_with_the_production_flush_interval() {
        let dir = tempfile::tempdir().unwrap();
        let config = uplink_store::StoreConfig::at_path(dir.path().join("store.db"));
        assert_eq!(config.writer_batch.flush_interval.as_secs(), 1);
        let store = Arc::new(uplink_store::Store::open(config).await.unwrap());
        let hub = AlertsHub::load(AlertsHubDeps {
            persistence: StoreAlertsPersistence::new(store.alerts()),
            settings: Arc::new(MemorySettingsStore::default()),
            secrets: Arc::new(FileSecretStore::new(dir.path().join("secrets.json"))),
            clock: Arc::new(LocalClock::utc()),
        })
        .await
        .unwrap();
        let rows = (0..200).map(|n| ("cpu", format!("load {n}"))).collect();
        let ids = insert_alerts(&store, rows).await;
        let actor = Some("S-1-5-21-1-2-3-1001".to_string());
        let until_unix_ms = uplink_core::time::now_unix_ms() + 3_600_000;

        for command in [
            ConfigureCommand::AcknowledgeAlerts {
                alert_ids: ids.clone(),
            },
            ConfigureCommand::SnoozeAlerts {
                alert_ids: ids.clone(),
                until_unix_ms,
            },
            ConfigureCommand::UnsnoozeAlerts {
                alert_ids: ids.clone(),
            },
        ] {
            let started = std::time::Instant::now();
            let result = bulk_result(hub.configure_reply(command, actor.clone()).await.unwrap());
            let elapsed = started.elapsed();
            assert!(
                elapsed < std::time::Duration::from_secs(3),
                "200 alerts took {elapsed:?}"
            );
            assert_eq!((result.done, result.failed.len()), (200, 0));
        }

        for record in hub.persistence.records(&ids).unwrap() {
            assert_eq!(record.acknowledged_by, actor);
            assert!(record.acknowledged_at_unix_ms.is_some());
            assert_eq!(record.snoozed_until_unix_ms, None);
        }
        let acknowledged = audits(&store, "acknowledge");
        assert_eq!(acknowledged.len(), 200, "one audit row per alert");
        assert!(acknowledged
            .iter()
            .all(|context| context["by"] == json!(actor)));
        assert_eq!(audits(&store, "snooze").len(), 200);
        assert_eq!(audits(&store, "unsnooze").len(), 200);
    }

    fn install(package: &str, ts_unix_ms: i64) -> AlertInput {
        use uplink_proto::installs::{
            InstallEvent, InstallEventKind, PackageKey, PackageRecord, PackageSourceKind,
            TimestampPrecision,
        };
        AlertInput::Install(Box::new(InstallEvent {
            package: PackageRecord::new(
                PackageKey::source_name(&PackageSourceKind::Pacman, package),
                package,
                PackageSourceKind::Pacman,
            ),
            kind: InstallEventKind::Installed,
            ts_unix_ms,
            precision: TimestampPrecision::Exact,
            detected_by: PackageSourceKind::Pacman,
        }))
    }

    #[tokio::test]
    async fn bulk_acknowledge_reports_missing_and_cleared_alerts_and_suppresses_the_rest() {
        let temp = TempStore::open().await;
        let hub = hub(&temp, Arc::new(MemorySettingsStore::default())).await;
        let installs = Rule {
            id: "installs".into(),
            name: "Installs".into(),
            kind: RuleKind::InstallChange {
                kinds: vec![InstallChangeKind::Installed],
                source: None,
                exclude: vec![],
            },
            ..rule()
        };
        for rule in [rule(), installs] {
            hub.configure(ConfigureCommand::UpsertRule(rule), None)
                .await
                .unwrap();
        }
        let mut lifecycle = hub.lifecycle.subscribe();
        let fire = |input: AlertInput| {
            let hub = hub.clone();
            async move { hub.handle_input(&input).await }
        };
        fire(install("git", 1_000)).await;
        fire(install("vim", 1_001)).await;
        fire(install("curl", 1_002)).await;
        fire(cpu(95.0, 1_003)).await;
        fire(cpu(10.0, 1_004)).await;
        let git = fired(lifecycle.try_recv().unwrap()).id;
        let vim = fired(lifecycle.try_recv().unwrap()).id;
        let curl = fired(lifecycle.try_recv().unwrap()).id;
        let cleared = fired(lifecycle.try_recv().unwrap()).id;
        assert!(matches!(lifecycle.try_recv().unwrap(), Event::Resolved(_)));
        let missing = cleared + 1_000;

        let service = AlertsService::new(hub.clone());
        let command = ConfigureCommand::AcknowledgeAlerts {
            alert_ids: vec![missing, vim, cleared, git, vim],
        };
        let result = bulk_result(
            service
                .handle(Command::Configure(command), &ctx(false))
                .await
                .unwrap(),
        );
        assert_eq!(result.done, 2);
        assert_eq!(
            result.failed,
            vec![
                BulkAlertFailure {
                    alert_id: cleared,
                    reason: "That alert has already cleared.".into(),
                },
                BulkAlertFailure {
                    alert_id: missing,
                    reason: "That alert no longer exists.".into(),
                },
            ]
        );
        let actor = Some("S-1-5-21-1-2-3-1001".to_string());
        for (id, acknowledged) in [(git, true), (vim, true), (curl, false), (cleared, false)] {
            let record = hub.persistence.record(id).unwrap().unwrap();
            assert_eq!(
                record.acknowledged_at_unix_ms.is_some(),
                acknowledged,
                "{id}"
            );
            assert_eq!(record.acknowledged_by.is_some(), acknowledged, "{id}");
            if acknowledged {
                assert_eq!(record.acknowledged_by, actor);
            }
        }
        let logged: Vec<_> = audits(&temp.store, "acknowledge")
            .into_iter()
            .map(|context| context["alert_id"].as_i64().unwrap())
            .collect();
        assert_eq!(logged.len(), 2);
        assert!(logged.contains(&git) && logged.contains(&vim));

        fire(install("git", 2_000)).await;
        fire(install("vim", 2_001)).await;
        fire(install("curl", 2_002)).await;
        let suppressed: Vec<bool> = (0..3)
            .map(|_| fired(lifecycle.try_recv().unwrap()).notifications_suppressed)
            .collect();
        assert_eq!(
            suppressed,
            vec![true, true, false],
            "only acknowledged contexts are suppressed"
        );
    }

    #[tokio::test]
    async fn bulk_commands_refuse_oversized_lists_and_past_snoozes_without_changing_anything() {
        let temp = TempStore::open().await;
        let hub = hub(&temp, Arc::new(MemorySettingsStore::default())).await;
        let ids = insert_alerts(&temp.store, vec![("cpu", "load".into())]).await;
        let oversized = ConfigureCommand::AcknowledgeAlerts {
            alert_ids: (1..=MAX_BULK_ALERT_IDS as i64 + 1).collect(),
        };
        let err = hub.configure_reply(oversized, None).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::BadRequest);
        assert_eq!(err.message, "Choose at most 500 alerts at a time.");
        let at_cap = ConfigureCommand::UnsnoozeAlerts {
            alert_ids: (ids[0]..ids[0] + MAX_BULK_ALERT_IDS as i64).collect(),
        };
        let result = bulk_result(hub.configure_reply(at_cap, None).await.unwrap());
        assert_eq!(
            (result.done, result.failed.len()),
            (1, MAX_BULK_ALERT_IDS - 1)
        );

        let range = TimeRange::new(0, i64::MAX);
        for past in [
            ConfigureCommand::SnoozeAlerts {
                alert_ids: ids.clone(),
                until_unix_ms: 1,
            },
            ConfigureCommand::SnoozeMatching {
                filter: AlertFilter::default(),
                range,
                until_unix_ms: 1,
            },
        ] {
            let err = hub.configure_reply(past, None).await.unwrap_err();
            assert_eq!(err.message, "Choose a snooze end time in the future.");
        }
        assert_eq!(
            hub.persistence
                .record(ids[0])
                .unwrap()
                .unwrap()
                .snoozed_until_unix_ms,
            None
        );
        assert!(audits(&temp.store, "snooze").is_empty());
        assert_eq!(audits(&temp.store, "unsnooze").len(), 1);
    }

    /// "All matching" must act on exactly the alerts the paged list shows for the same filter,
    /// free text included.
    #[tokio::test]
    async fn acknowledge_matching_acts_on_exactly_the_listed_alerts() {
        use uplink_proto::alerts::AlertPageRequest;

        let temp = TempStore::open().await;
        let hub = hub(&temp, Arc::new(MemorySettingsStore::default())).await;
        hub.configure(ConfigureCommand::UpsertRule(rule()), None)
            .await
            .unwrap();
        let rows = (0..1_000)
            .map(|n| match n % 4 {
                0 => ("disk", format!("disk full {n}")),
                1 => ("disk", format!("CPU throttled {n}")),
                _ => ("cpu", format!("load {n}")),
            })
            .collect();
        let ids = insert_alerts(&temp.store, rows).await;
        let repo = temp.store.alerts();
        let previously = ids.iter().step_by(3).copied().collect::<Vec<_>>();
        repo.acknowledge_many(previously.clone(), 500, Some("earlier".into()), vec![])
            .await
            .unwrap();
        let resolved = ids.iter().skip(1).step_by(10).copied().collect::<Vec<_>>();
        for id in &resolved {
            repo.resolve(
                *id,
                uplink_core::time::Timestamp::from_unix_timestamp(5).unwrap(),
            )
            .await
            .unwrap();
        }

        let service = AlertsService::new(hub.clone());
        let range = TimeRange::new(0, i64::MAX);
        let filter = AlertFilter {
            state: Some(AlertState::Firing),
            unacknowledged_only: true,
            text: Some("cpu".into()),
        };
        let listed = |filter: AlertFilter| {
            let service = &service;
            async move {
                let mut ids = Vec::new();
                loop {
                    let request = AlertPageRequest {
                        filter: filter.clone(),
                        range,
                        offset: ids.len() as u32,
                        limit: 200,
                    };
                    let page = match service
                        .handle(Command::Read(ReadCommand::AlertsPage(request)), &ctx(false))
                        .await
                        .unwrap()
                    {
                        Response::AlertsPage(page) => page,
                        other => panic!("unexpected response {other:?}"),
                    };
                    if page.records.is_empty() {
                        return ids;
                    }
                    ids.extend(page.records.iter().map(|record| record.id));
                }
            }
        };
        let mut expected = listed(filter.clone()).await;
        expected.sort_unstable();
        let by_hand: Vec<i64> = ids
            .iter()
            .enumerate()
            .filter(|(n, id)| n % 4 != 0 && !previously.contains(id) && !resolved.contains(id))
            .map(|(_, id)| *id)
            .collect();
        assert_eq!(
            expected, by_hand,
            "the listing applies range, state, acknowledgement and text"
        );

        let command = ConfigureCommand::AcknowledgeMatching {
            filter: filter.clone(),
            range,
        };
        let result = bulk_result(
            service
                .handle(Command::Configure(command), &ctx(false))
                .await
                .unwrap(),
        );
        assert_eq!(result.done as usize, expected.len());
        assert!(result.failed.is_empty());
        let now_acknowledged: Vec<i64> = hub
            .persistence
            .records(&ids)
            .unwrap()
            .into_iter()
            .filter(|record| record.acknowledged_by.as_deref() == Some("S-1-5-21-1-2-3-1001"))
            .map(|record| record.id)
            .collect();
        assert_eq!(now_acknowledged, expected);
        assert_eq!(audits(&temp.store, "acknowledge").len(), expected.len());
        assert!(listed(filter.clone()).await.is_empty());

        let resolved_only = ConfigureCommand::UnsnoozeMatching {
            filter: AlertFilter {
                state: Some(AlertState::Resolved),
                ..AlertFilter::default()
            },
            range,
        };
        let result = bulk_result(hub.configure_reply(resolved_only, None).await.unwrap());
        assert_eq!(result.done, 0, "matching commands cover firing alerts only");
    }

    /// F1: a failed delivery must not persist the channel secret - for a
    /// webhook channel the URL itself - in `actions_log`, nor hand it back
    /// through the `Read`-tier `ActionsLog` command, and must not echo the
    /// remote response body either (F2's oracle).
    #[tokio::test]
    async fn a_failed_notification_stores_and_returns_no_url_token_or_body() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(500).set_body_string("denied token=XXXTOKENXXX"))
            .mount(&server)
            .await;
        let secret_url = format!("{}/services/T000/B000/XXXXSECRETXXXX", server.uri());

        let temp = TempStore::open().await;
        let hub = hub(&temp, Arc::new(MemorySettingsStore::default())).await;
        // Registered directly rather than through UpsertChannel: the save path
        // now (correctly, F2) refuses a loopback destination, and this test is
        // about what a *failed send* records, not about the destination policy.
        hub.channels.insert(
            "hook",
            Arc::new(WebhookNotifier::new(
                HttpSender::for_tests(),
                secret_url.clone(),
            )),
        );
        let mut rule = rule();
        rule.channels = vec!["hook".into()];
        hub.configure(ConfigureCommand::UpsertRule(rule), None)
            .await
            .unwrap();

        hub.handle_input(&cpu(95.0, 1_000)).await;
        hub.flush_notifications().await;

        let service = AlertsService::new(hub.clone());
        let response = service
            .handle(
                Command::Read(ReadCommand::ActionsLog { query: all() }),
                &ctx(false),
            )
            .await
            .expect("actions log");
        let Response::ActionsLog(entries) = response else {
            panic!("unexpected response {response:?}");
        };
        assert_eq!(entries.len(), 1, "the failed delivery is audited");
        let ActionOutcome::Failed { reason } = &entries[0].outcome else {
            panic!("expected a failed delivery, got {:?}", entries[0].outcome);
        };

        let stored = temp
            .store
            .alerts()
            .query_actions(None, Some("notify"), StoreBridge::rows(all()))
            .unwrap();
        let stored_rows = format!("{stored:?}");
        for haystack in [reason.as_str(), stored_rows.as_str()] {
            for forbidden in [
                "XXXXSECRETXXXX",
                "XXXTOKENXXX",
                "/services/",
                "127.0.0.1",
                "localhost",
                server.uri().as_str(),
            ] {
                assert!(
                    !haystack.contains(forbidden),
                    "'{forbidden}' leaked into a failure reason: {haystack}"
                );
            }
        }
    }

    const TOPIC: &str = "XXTOPICXX";
    const PATH_TOKEN: &str = "XXPATHTOKENXX";
    const USERNAME: &str = "XXUSERNAMEXX";

    /// A hub whose notifiers may reach an in-process mock server.
    async fn sending_hub(temp: &TempStore, settings: Arc<dyn SettingsStore>) -> Arc<AlertsHub> {
        AlertsHub::load_with_sender(deps(temp, settings), HttpSender::for_tests())
            .await
            .unwrap()
    }

    /// `ReadCommand::Channels`, failing if any withheld value is in it.
    async fn read_channels(hub: &Arc<AlertsHub>) -> Vec<ChannelView> {
        let response = AlertsService::new(hub.clone())
            .handle(Command::Read(ReadCommand::Channels), &ctx(false))
            .await
            .expect("channels read");
        let rendered = format!("{response:?}");
        for secret in [TOPIC, PATH_TOKEN, USERNAME] {
            assert!(
                !rendered.contains(secret),
                "Read tier leaked `{secret}`: {rendered}"
            );
        }
        let Response::Channels(views) = response else {
            panic!("unexpected response {response:?}");
        };
        views
    }

    /// The stored channels, decrypted, after checking the raw stored bytes
    /// hold none of the sensitive values.
    async fn persisted_channels(
        temp: &TempStore,
        settings: &Arc<dyn SettingsStore>,
    ) -> Vec<ChannelConfig> {
        let key = AlertsHub::key(CHANNELS);
        let raw = settings.load(&key).await.unwrap().expect("channels stored");
        let raw = String::from_utf8_lossy(&raw);
        for secret in [TOPIC, PATH_TOKEN, USERNAME] {
            assert!(!raw.contains(secret), "`{secret}` stored in plaintext");
        }
        let stored = settings
            .load_or_default(&key)
            .await
            .expect("channels decode");
        let secrets = deps(temp, settings.clone()).secrets;
        let opened = ChannelFieldCipher::load(secrets).open_all(stored);
        assert!(opened.unreadable.is_empty() && !opened.needs_reseal);
        opened.open
    }

    async fn upsert(hub: &AlertsHub, config: ChannelConfig) -> Result<(), ErrorCode> {
        hub.configure(ConfigureCommand::UpsertChannel(config), None)
            .await
            .map_err(|err| err.code)
    }

    async fn send_test(hub: &AlertsHub, channel_id: &str) {
        hub.configure(
            ConfigureCommand::TestChannel {
                channel_id: channel_id.into(),
            },
            None,
        )
        .await
        .expect("the test notification reaches the mock at the real path");
    }

    /// Item 4-11: an ntfy channel's topic and server URL path never leave at
    /// `Read` tier, re-saving the read form keeps them exactly, replacing
    /// works, and the notifier keeps sending to the real topic.
    #[tokio::test]
    async fn ntfy_topic_and_server_path_survive_a_resave_and_still_receive_notifications() {
        let server = MockServer::start().await;
        let temp = TempStore::open().await;
        let settings: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        let hub = sending_hub(&temp, settings.clone()).await;
        let original = ChannelConfig {
            id: "push".into(),
            name: "Push".into(),
            enabled: true,
            kind: ChannelKind::Ntfy {
                server_url: format!("{}/{PATH_TOKEN}", server.uri()),
                server_url_set: false,
                topic: TOPIC.into(),
                topic_set: false,
            },
        };
        assert_eq!(upsert(&hub, original.clone()).await, Ok(()));

        // The read form identifies the server by its origin only.
        let read = read_channels(&hub).await.remove(0).config;
        assert_eq!(
            read.kind,
            ChannelKind::Ntfy {
                server_url: server.uri(),
                server_url_set: true,
                topic: String::new(),
                topic_set: true,
            }
        );

        // Edit something else and re-save exactly what was read.
        let mut edited = read.clone();
        edited.name = "Renamed".into();
        assert_eq!(upsert(&hub, edited).await, Ok(()));
        let expected = ChannelConfig {
            name: "Renamed".into(),
            ..original.clone()
        };
        assert_eq!(
            persisted_channels(&temp, &settings).await,
            vec![expected.clone()]
        );
        assert_eq!(hub.channel_config("push"), Some(expected));
        Mock::given(method("POST"))
            .and(path(format!("/{PATH_TOKEN}/{TOPIC}")))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        send_test(&hub, "push").await;

        // Replace the topic, keep the server URL.
        let mut replaced = read_channels(&hub).await.remove(0).config;
        if let ChannelKind::Ntfy {
            topic, topic_set, ..
        } = &mut replaced.kind
        {
            *topic = "rotated-topic".into();
            *topic_set = false;
        }
        assert_eq!(upsert(&hub, replaced).await, Ok(()));
        // Reloaded, so the notifier is built from the decrypted stored fields.
        let hub = sending_hub(&temp, settings.clone()).await;
        Mock::given(method("POST"))
            .and(path(format!("/{PATH_TOKEN}/rotated-topic")))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        send_test(&hub, "push").await;

        // Keeping values a channel never had is refused, and nothing is saved.
        let mut orphan = read;
        orphan.id = "orphan".into();
        assert_eq!(upsert(&hub, orphan).await, Err(ErrorCode::BadRequest));
        assert_eq!(read_channels(&hub).await.len(), 1);
    }

    /// Item 4-11: the Gotify server URL path and the SMTP username are
    /// withheld the same way; the username can be kept, replaced or cleared.
    #[tokio::test]
    async fn gotify_server_path_and_smtp_username_are_withheld_and_kept() {
        let server = MockServer::start().await;
        let temp = TempStore::open().await;
        let settings: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        let hub = sending_hub(&temp, settings.clone()).await;
        let gotify = ChannelConfig {
            id: "gotify".into(),
            name: "Gotify".into(),
            enabled: true,
            kind: ChannelKind::Gotify {
                server_url: format!("{}/{PATH_TOKEN}", server.uri()),
                server_url_set: false,
            },
        };
        let smtp_kind = |username: Option<&str>| ChannelKind::Smtp {
            host: "127.0.0.1".into(),
            port: 25,
            tls: SmtpTls::None,
            username: username.map(Into::into),
            username_set: false,
            from: "uplink@example.com".into(),
            to: vec!["me@example.com".into()],
        };
        let mail = ChannelConfig {
            id: "mail".into(),
            name: "Mail".into(),
            enabled: true,
            kind: smtp_kind(Some(USERNAME)),
        };
        assert_eq!(upsert(&hub, gotify.clone()).await, Ok(()));
        assert_eq!(upsert(&hub, mail.clone()).await, Ok(()));
        hub.configure(
            ConfigureCommand::SetChannelSecret {
                channel_id: "gotify".into(),
                secret: Secret("app-token".into()),
            },
            None,
        )
        .await
        .unwrap();

        let read = read_channels(&hub).await;
        assert_eq!(
            read[0].config.kind,
            ChannelKind::Gotify {
                server_url: server.uri(),
                server_url_set: true,
            }
        );
        let mut withheld = smtp_kind(None);
        if let ChannelKind::Smtp { username_set, .. } = &mut withheld {
            *username_set = true;
        }
        assert_eq!(read[1].config.kind, withheld);

        // Re-saving both read forms changes nothing stored.
        for view in &read {
            assert_eq!(upsert(&hub, view.config.clone()).await, Ok(()));
        }
        assert_eq!(
            persisted_channels(&temp, &settings).await,
            vec![gotify, mail]
        );
        Mock::given(method("POST"))
            .and(path(format!("/{PATH_TOKEN}/message")))
            .and(header(TOKEN_HEADER, "app-token"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        send_test(&hub, "gotify").await;

        // Replace, then deliberately clear, the username.
        for username in [Some("rotated-user"), None] {
            let mut edited = read[1].config.clone();
            edited.kind = smtp_kind(username);
            assert_eq!(upsert(&hub, edited.clone()).await, Ok(()));
            assert_eq!(persisted_channels(&temp, &settings).await[1], edited);
            assert_eq!(hub.channel_config("mail"), Some(edited));
        }
    }

    /// Item 4-15: with the data key gone, an encrypted channel is unusable
    /// with a clear reason and degraded health, is still listed in its
    /// withheld form, and no new key is generated over its ciphertext.
    #[tokio::test]
    async fn a_lost_field_key_leaves_encrypted_channels_unusable_and_degraded() {
        use crate::alerts::channel_cipher::DATA_KEY_ENTRY;
        use crate::alerts::fan_in::AlertFanIn;
        use uplink_core::collector::{Collector, CollectorHealth, PrivilegeMode};

        let temp = TempStore::open().await;
        let settings: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        let hub = sending_hub(&temp, settings.clone()).await;
        let mail = ChannelConfig {
            id: "mail".into(),
            name: "Mail".into(),
            enabled: true,
            kind: ChannelKind::Smtp {
                host: "127.0.0.1".into(),
                port: 25,
                tls: SmtpTls::None,
                username: Some(USERNAME.into()),
                username_set: false,
                from: "uplink@example.com".into(),
                to: vec!["me@example.com".into()],
            },
        };
        assert_eq!(upsert(&hub, mail.clone()).await, Ok(()));
        let key = AlertsHub::key(CHANNELS);
        let stored = settings.load(&key).await.unwrap();
        let secrets = deps(&temp, settings.clone()).secrets;
        secrets.delete(DATA_KEY_ENTRY).unwrap();

        let hub = sending_hub(&temp, settings.clone()).await;
        assert!(hub.channels.get("mail").is_none(), "no notifier is built");
        let views = read_channels(&hub).await;
        assert_eq!(views.len(), 1);
        assert!(matches!(
            views[0].config.kind,
            ChannelKind::Smtp {
                username: None,
                username_set: true,
                ..
            }
        ));
        let err = hub
            .configure(
                ConfigureCommand::TestChannel {
                    channel_id: "mail".into(),
                },
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(
            err.message,
            "This channel's saved credentials could not be read. Enter them again and save."
        );

        let (fan_in, _sink) = AlertFanIn::new(hub.clone(), PrivilegeMode::Degraded, 1);
        fan_in.start().await.unwrap();
        let health = fan_in.health();
        fan_in.stop().await.unwrap();
        let CollectorHealth::Degraded { reason } = health else {
            panic!("expected degraded health, got {health:?}");
        };
        assert!(reason.contains("channel 'mail'"), "{reason}");

        let mut other = mail.clone();
        other.id = "other".into();
        assert_eq!(upsert(&hub, other).await, Err(ErrorCode::Internal));
        assert_eq!(
            secrets.get(DATA_KEY_ENTRY).unwrap(),
            None,
            "no key generated"
        );
        assert_eq!(
            settings.load(&key).await.unwrap(),
            stored,
            "ciphertext kept"
        );
        assert_eq!(
            upsert(
                &hub,
                ChannelConfig {
                    id: DATA_KEY_ENTRY.into(),
                    ..mail
                }
            )
            .await,
            Err(ErrorCode::BadRequest),
            "the key entry is not a channel id"
        );
    }

    /// F2: a channel whose destination the agent must not send to is refused
    /// when it is saved, not merely when it first fires.
    #[tokio::test]
    async fn channels_pointing_at_internal_destinations_are_refused_on_save() {
        let temp = TempStore::open().await;
        let hub = hub(&temp, Arc::new(MemorySettingsStore::default())).await;
        let channel = ChannelConfig {
            id: "metadata".into(),
            name: "metadata".into(),
            enabled: true,
            kind: ChannelKind::Ntfy {
                server_url: "http://169.254.169.254".into(),
                server_url_set: false,
                topic: "t".into(),
                topic_set: false,
            },
        };

        let err = hub
            .configure(ConfigureCommand::UpsertChannel(channel), None)
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::BadRequest);
        assert!(hub.channel_views().is_empty(), "nothing was persisted");

        // A webhook whose secret (the URL) points at loopback is refused when
        // the secret is set, before it is stored.
        let webhook = ChannelConfig {
            id: "hook".into(),
            name: "hook".into(),
            enabled: true,
            kind: ChannelKind::Webhook,
        };
        hub.configure(ConfigureCommand::UpsertChannel(webhook), None)
            .await
            .expect("a webhook with no secret yet is a valid configuration");
        let err = hub
            .configure(
                ConfigureCommand::SetChannelSecret {
                    channel_id: "hook".into(),
                    secret: Secret("http://127.0.0.1:9000/admin".into()),
                },
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::BadRequest);
        assert!(
            !hub.channel_views()[0].secret_set,
            "the rejected secret was not stored"
        );
    }

    /// The commands that make the LocalSystem
    /// agent send are admitted for any interactive Windows user, while a
    /// non-interactive token is refused; ordinary settings changes stay
    /// unprompted. An unknown `TestChannel` id stays `Egress` (fail closed).
    #[tokio::test]
    async fn sending_commands_need_an_interactive_caller_and_settings_changes_do_not() {
        let temp = TempStore::open().await;
        let service =
            AlertsService::new(hub(&temp, Arc::new(MemorySettingsStore::default())).await);
        let test_channel = Command::Configure(ConfigureCommand::TestChannel {
            channel_id: "c".into(),
        });

        let denied = service
            .handle(test_channel.clone(), &token_ctx(false, false))
            .await
            .unwrap_err();
        assert_eq!(
            denied.code,
            ErrorCode::PermissionDenied,
            "a non-interactive token must not make the agent send"
        );

        for caller in [ctx(false), ctx(true)] {
            let admitted = service
                .handle(test_channel.clone(), &caller)
                .await
                .unwrap_err();
            assert_eq!(
                admitted.code,
                ErrorCode::BadRequest,
                "an interactive caller gets past consent and fails on the missing channel instead"
            );
        }

        service
            .handle(
                Command::Configure(ConfigureCommand::SetQuietHours(QuietHours::default())),
                &ctx(false),
            )
            .await
            .expect("an ordinary settings change needs no elevation");
    }

    /// Item 20-13: an interactive, unelevated caller can add a webhook
    /// channel, set its secret and test-send it with no elevation. The SSRF
    /// policy still applies to that caller - an internal destination is
    /// refused as `BadRequest` and nothing is stored - and a non-interactive
    /// token is still refused for every one of these commands.
    #[tokio::test]
    async fn an_interactive_user_manages_remote_channels_and_the_ssrf_policy_still_applies() {
        let temp = TempStore::open().await;
        let hub = hub(&temp, Arc::new(MemorySettingsStore::default())).await;
        let service = AlertsService::new(hub.clone());
        let webhook = ChannelConfig {
            id: "hook".into(),
            name: "Webhook".into(),
            enabled: true,
            kind: ChannelKind::Webhook,
        };
        let set_secret = |url: &str| {
            Command::Configure(ConfigureCommand::SetChannelSecret {
                channel_id: "hook".into(),
                secret: Secret(url.into()),
            })
        };
        let test_send = Command::Configure(ConfigureCommand::TestChannel {
            channel_id: "hook".into(),
        });

        // A non-interactive token is refused before anything is stored.
        let non_interactive = token_ctx(false, false);
        for command in [
            Command::Configure(ConfigureCommand::UpsertChannel(webhook.clone())),
            set_secret("https://hooks.example.test/x"),
            test_send.clone(),
        ] {
            let err = service.handle(command, &non_interactive).await.unwrap_err();
            assert_eq!(err.code, ErrorCode::PermissionDenied);
        }
        assert!(
            hub.channel_views().is_empty(),
            "a refused command stores nothing"
        );

        let user = ctx(false);
        assert_eq!(
            service
                .handle(
                    Command::Configure(ConfigureCommand::UpsertChannel(webhook)),
                    &user
                )
                .await
                .expect("an interactive user may add a webhook channel"),
            Response::Ack
        );

        let err = service
            .handle(set_secret("http://127.0.0.1:9000/admin"), &user)
            .await
            .unwrap_err();
        assert_eq!(
            err.code,
            ErrorCode::BadRequest,
            "the caller passed consent, and the SSRF policy refused the destination"
        );
        assert!(
            !hub.channel_views()[0].secret_set,
            "the refused destination was not stored"
        );

        // With no destination stored the channel is not ready, so the
        // test-send fails on readiness - after consent admitted it.
        let err = service.handle(test_send, &user).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::BadRequest);
        assert_eq!(
            err.message,
            "This channel is off or not set up yet. Turn it on and save its credentials."
        );
    }

    /// Item 20-12: `TestChannel` carries only an id, so it is refined by the
    /// *stored* channel's kind (mirroring `UpsertChannel`) rather than by the
    /// flat table default. A desktop toast is a `LocalSetting` - even a
    /// non-interactive token may test-send it - while a webhook is `Egress`
    /// and needs an interactive caller.
    #[tokio::test]
    async fn test_channel_is_classified_by_the_stored_channel_kind() {
        let temp = TempStore::open().await;
        let hub = hub(&temp, Arc::new(MemorySettingsStore::default())).await;
        let service = AlertsService::new(hub.clone());

        upsert(
            &hub,
            ChannelConfig {
                id: "toast".into(),
                name: "Desktop".into(),
                enabled: true,
                kind: ChannelKind::DesktopToast,
            },
        )
        .await
        .expect("a desktop toast is an ordinary settings change to create");
        upsert(
            &hub,
            ChannelConfig {
                id: "hook".into(),
                name: "Webhook".into(),
                enabled: true,
                kind: ChannelKind::Webhook,
            },
        )
        .await
        .expect("a webhook with no secret yet is a valid configuration");

        service
            .handle(
                Command::Configure(ConfigureCommand::TestChannel {
                    channel_id: "toast".into(),
                }),
                &token_ctx(false, false),
            )
            .await
            .expect("a desktop toast has no egress surface, so no consent class applies");

        let denied = service
            .handle(
                Command::Configure(ConfigureCommand::TestChannel {
                    channel_id: "hook".into(),
                }),
                &token_ctx(false, false),
            )
            .await
            .unwrap_err();
        assert_eq!(
            denied.code,
            ErrorCode::PermissionDenied,
            "a webhook test-send is egress, so a non-interactive token is refused"
        );
    }
}
