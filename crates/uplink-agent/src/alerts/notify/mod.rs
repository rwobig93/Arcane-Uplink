//! Shared [`Notifier`] interface, per-channel implementations, and the
//! generic action dispatcher.
//!
//! Every delivery channel (webhook, Discord, Slack, ntfy, Gotify, SMTP,
//! desktop toast) implements [`Notifier`]. [`NotifyActionHandler`] adapts a
//! `(notifier, event)` pair bound at dispatch time to
//! `uplink_core::action::ActionHandler`, whose `handle` signature only
//! receives the bare `Action` (`{ channel_id }`) - see that trait's doc
//! comment. [`ActionDispatcher`] stays generic over `Action`'s variants
//! (today only `Notify`) rather than hardcoding notification delivery, so a
//! future enforcement variant plugs in as its own match arm without
//! touching the audit plumbing.

pub mod desktop;
pub mod discord;
pub mod gotify;
pub mod ntfy;
pub mod queue;
pub mod sender;
pub mod slack;
pub mod smtp;
pub mod webhook;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::RwLock;
use thiserror::Error;
use uplink_core::action::{Action, ActionHandler, ActionOutcome};
use uplink_core::net_guard::{GuardError, ProxyError, RouteError};
use uplink_proto::alerts::{ChannelConfig, ChannelKind};

use crate::alerts::lifecycle::AlertEvent;
use crate::alerts::notify::sender::HttpSender;
use crate::alerts::persistence::{ActionsAudit, AuditedAction};
use crate::alerts::secrets::SecretStore;

/// Delivery failure. Every variant is deliberately URL-, host- and
/// token-free: these strings are persisted to `actions_log.failure_reason`
/// and handed back by the `Read`-tier `ActionsLog` command, and for
/// Webhook/Discord/Slack channels the URL *is* the secret (review finding F1).
#[derive(Debug, Error)]
pub enum NotifierError {
    #[error("http error: {0}")]
    Http(String),
    #[error("smtp error: {0}")]
    Smtp(String),
    #[error("channel configuration error: {0}")]
    Config(String),
    /// Status only - the remote body is never echoed back, or this becomes an
    /// SSRF oracle (finding F2).
    #[error("remote endpoint returned HTTP {status}")]
    RemoteRejected { status: u16 },
    #[error(
        "Notifications over HTTPS need the system certificate store. {}",
        crate::http_clients::TLS_FIX
    )]
    TlsUnavailable,
    #[error("refused to send: {0}")]
    Destination(#[from] GuardError),
    #[error("not sent: {0}")]
    Proxy(#[from] ProxyError),
    #[error("Email passwords are only sent over an encrypted connection. Set Encryption to STARTTLS or SSL/TLS, or clear the username if the mail server needs no sign-in.")]
    PasswordWithoutEncryption,
    #[error("The password for this mail channel is not saved. Enter it, or clear the username if the mail server needs no sign-in.")]
    PasswordMissing,
    #[error("The mail server is on the local network. Turn on \"Allow a mail server on my local network\" in the channel, or use another server.")]
    MailServerOnLocalNetwork,
    /// Fixed text: what a server on this computer or the local network
    /// answered, and whether one is there, is never passed on.
    #[error("The mail server on this computer or the local network did not take the message. Check the server, port, encryption and password.")]
    LocalMailServerFailed,
}

impl From<RouteError> for NotifierError {
    fn from(err: RouteError) -> Self {
        match err {
            RouteError::Destination(err) => Self::Destination(err),
            RouteError::Proxy(err) => Self::Proxy(err),
        }
    }
}

impl NotifierError {
    /// Maps a transport failure, dropping the URL first.
    ///
    /// `reqwest::Error`'s `Display` appends `" for url ({url})"`, which for a
    /// webhook channel is the whole secret and for Gotify used to carry the
    /// application token in the query string. `without_url` removes it; the
    /// remaining text is a fixed kind string ("error sending request",
    /// "request or response body error", ...) with no attacker- or
    /// user-supplied content.
    pub fn http(err: reqwest::Error) -> Self {
        Self::Http(err.without_url().to_string())
    }

    /// Nothing was found out about the destination, so a later send may still
    /// be allowed.
    fn is_undecided(&self) -> bool {
        matches!(
            self,
            Self::Proxy(_)
                | Self::Destination(GuardError::ResolutionFailed | GuardError::Unresolvable)
        )
    }
}

/// Shared delivery interface for every channel kind. Implementations must
/// not block the caller's task (network I/O only, always `async`).
#[async_trait]
pub trait Notifier: Send + Sync {
    async fn notify(&self, event: &AlertEvent) -> Result<(), NotifierError>;

    /// Why this channel cannot send until its configuration is changed.
    fn problem(&self) -> Option<String> {
        None
    }
}

/// Adapts a bound `(Arc<dyn Notifier>, AlertEvent)` pair to `ActionHandler`.
/// Constructed fresh per dispatch (not shared/long-lived) because
/// `ActionHandler::handle` only receives the `Action` itself, not the alert
/// payload that produced it - see module docs.
pub struct NotifyActionHandler {
    notifier: Arc<dyn Notifier>,
    event: AlertEvent,
}

impl NotifyActionHandler {
    pub fn new(notifier: Arc<dyn Notifier>, event: AlertEvent) -> Self {
        Self { notifier, event }
    }
}

#[async_trait]
impl ActionHandler for NotifyActionHandler {
    async fn handle(&self, _action: &Action) -> ActionOutcome {
        match self.notifier.notify(&self.event).await {
            Ok(()) => ActionOutcome::Succeeded,
            Err(err) => ActionOutcome::Failed {
                reason: err.to_string(),
            },
        }
    }
}

struct UnknownChannelHandler;

#[async_trait]
impl ActionHandler for UnknownChannelHandler {
    async fn handle(&self, _action: &Action) -> ActionOutcome {
        ActionOutcome::Failed {
            reason: "no notifier registered for this channel".to_string(),
        }
    }
}

/// `channel_id -> Notifier`, built once from `ChannelConfig`s + secrets
/// (typically at startup and after `ConfigureCommand::UpsertChannel` /
/// `SetChannelSecret` - IPC wiring is the later integration step's job),
/// then handed to [`ActionDispatcher`].
#[derive(Default)]
pub struct ChannelRegistry {
    channels: RwLock<HashMap<String, Arc<dyn Notifier>>>,
}

impl ChannelRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, channel_id: impl Into<String>, notifier: Arc<dyn Notifier>) {
        self.channels.write().insert(channel_id.into(), notifier);
    }

    pub fn remove(&self, channel_id: &str) {
        self.channels.write().remove(channel_id);
    }

    pub fn contains(&self, channel_id: &str) -> bool {
        self.channels.read().contains_key(channel_id)
    }

    pub fn get(&self, channel_id: &str) -> Option<Arc<dyn Notifier>> {
        self.channels.read().get(channel_id).cloned()
    }

    /// Builds every enabled channel's `Notifier`, resolving secrets via
    /// `secrets`. Returns the registry plus any per-channel build errors
    /// (e.g. a webhook channel with no secret set yet) so the caller can
    /// surface them without one bad channel blocking every other one.
    pub async fn from_configs(
        configs: &[ChannelConfig],
        secrets: &dyn SecretStore,
        sender: HttpSender,
        toast_sink: Arc<dyn desktop::ToastSink>,
    ) -> (Self, Vec<(String, NotifierError)>) {
        let registry = Self::new();
        let mut errors = Vec::new();
        for config in configs.iter().filter(|c| c.enabled) {
            let secret = match secrets.get(&config.id) {
                Ok(secret) => secret,
                Err(err) => {
                    errors.push((config.id.clone(), NotifierError::Config(err.to_string())));
                    continue;
                }
            };
            match stored_notifier(config, secret, sender.clone(), toast_sink.clone()).await {
                Ok(notifier) => registry.insert(config.id.clone(), notifier),
                Err(err) => errors.push((config.id.clone(), err)),
            }
        }
        (registry, errors)
    }
}

/// Builds the concrete [`Notifier`] for one [`ChannelConfig`], given its
/// already-resolved secret (`None` for `DesktopToast`, which has none).
///
/// This is also the save-time destination check (finding F2): every channel
/// kind that names a remote endpoint is validated against the sender's
/// `uplink_core::net_guard::NetGuard` and proxy setting here, so an unacceptable destination is
/// refused when the channel is configured rather than only when it first
/// fires. The send path re-checks (`HttpSender::post_json`,
/// `SmtpNotifier::notify`).
pub async fn build_notifier(
    config: &ChannelConfig,
    secret: Option<String>,
    sender: HttpSender,
    toast_sink: Arc<dyn desktop::ToastSink>,
) -> Result<Arc<dyn Notifier>, NotifierError> {
    if matches!(config.kind, ChannelKind::Smtp { .. }) {
        let notifier = smtp_notifier(config, secret, &sender)?;
        notifier.check().await?;
        return Ok(Arc::new(notifier));
    }
    if let Some(url) = http_endpoint(config, secret.as_deref())? {
        sender.check(&url).await?;
    }
    unchecked_notifier(config, secret, sender, toast_sink)
}

fn missing_secret(config: &ChannelConfig) -> NotifierError {
    NotifierError::Config(format!("channel '{}' has no secret set", config.id))
}

/// Where an HTTP channel sends to; `None` for the other kinds.
fn http_endpoint(
    config: &ChannelConfig,
    secret: Option<&str>,
) -> Result<Option<String>, NotifierError> {
    Ok(match &config.kind {
        ChannelKind::DesktopToast | ChannelKind::Smtp { .. } => None,
        ChannelKind::Webhook | ChannelKind::Discord | ChannelKind::Slack => {
            Some(secret.ok_or_else(|| missing_secret(config))?.to_string())
        }
        ChannelKind::Ntfy {
            server_url, topic, ..
        } => Some(ntfy::NtfyNotifier::endpoint(server_url, topic)),
        ChannelKind::Gotify { server_url, .. } => {
            Some(gotify::GotifyNotifier::endpoint(server_url))
        }
    })
}

fn unchecked_notifier(
    config: &ChannelConfig,
    secret: Option<String>,
    sender: HttpSender,
    toast_sink: Arc<dyn desktop::ToastSink>,
) -> Result<Arc<dyn Notifier>, NotifierError> {
    let missing_secret = || missing_secret(config);
    match &config.kind {
        ChannelKind::DesktopToast => Ok(Arc::new(desktop::DesktopToastNotifier::new(toast_sink))),
        ChannelKind::Webhook => {
            let url = secret.ok_or_else(missing_secret)?;
            Ok(Arc::new(webhook::WebhookNotifier::new(sender, url)))
        }
        ChannelKind::Discord => {
            let url = secret.ok_or_else(missing_secret)?;
            Ok(Arc::new(discord::DiscordNotifier::new(sender, url)))
        }
        ChannelKind::Slack => {
            let url = secret.ok_or_else(missing_secret)?;
            Ok(Arc::new(slack::SlackNotifier::new(sender, url)))
        }
        ChannelKind::Ntfy {
            server_url, topic, ..
        } => Ok(Arc::new(ntfy::NtfyNotifier::new(
            sender,
            server_url.clone(),
            topic.clone(),
            secret,
        ))),
        ChannelKind::Gotify { server_url, .. } => {
            let token = secret.ok_or_else(missing_secret)?;
            Ok(Arc::new(gotify::GotifyNotifier::new(
                sender,
                server_url.clone(),
                token,
            )))
        }
        ChannelKind::Smtp { .. } => Ok(Arc::new(smtp_notifier(config, secret, &sender)?)),
    }
}

/// The notifier of a channel that is already stored. A mail channel that may
/// not send is built all the same: each of its sends then fails with the
/// reason, and [`Notifier::problem`] tells it before the first one. So is an
/// HTTP channel whose destination cannot be judged right now, for example
/// because the proxy that makes it reachable is not set yet: every send decides
/// again.
pub async fn stored_notifier(
    config: &ChannelConfig,
    secret: Option<String>,
    sender: HttpSender,
    toast_sink: Arc<dyn desktop::ToastSink>,
) -> Result<Arc<dyn Notifier>, NotifierError> {
    if !matches!(config.kind, ChannelKind::Smtp { .. }) {
        if let Some(url) = http_endpoint(config, secret.as_deref())? {
            match sender.check(&url).await {
                Err(err) if err.is_undecided() => {
                    tracing::warn!(channel_id = %config.id, %err, "alert channel cannot send yet");
                }
                checked => checked?,
            }
        }
        return unchecked_notifier(config, secret, sender, toast_sink);
    }
    let notifier = smtp_notifier(config, secret, &sender)?;
    if let Err(err) = notifier.check().await {
        tracing::warn!(channel_id = %config.id, %err, "mail channel cannot send");
    }
    Ok(Arc::new(notifier))
}

fn smtp_notifier(
    config: &ChannelConfig,
    secret: Option<String>,
    sender: &HttpSender,
) -> Result<smtp::SmtpNotifier, NotifierError> {
    let ChannelKind::Smtp {
        host,
        port,
        tls,
        username,
        from,
        to,
        allow_private_networks,
        ..
    } = &config.kind
    else {
        return Err(NotifierError::Config("not a mail channel".to_string()));
    };
    smtp::SmtpNotifier::new(
        sender.guard().clone(),
        host,
        *port,
        *tls,
        smtp::MailLogin {
            username: username.clone(),
            password: secret,
        },
        from.clone(),
        to.clone(),
        *allow_private_networks,
    )
}

/// Failure reason of an aggregated overflow row: the drop count and the span
/// of the dropped deliveries (unix ms) are part of the text because
/// `actions_log` rows carry only an outcome and one timestamp.
pub(crate) fn dropped_reason(
    reason: &str,
    dropped: u64,
    first_unix_ms: i64,
    last_unix_ms: i64,
) -> String {
    format!("{reason} (dropped {dropped}, first {first_unix_ms}, last {last_unix_ms} unix ms)")
}

type JoinFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// Polls every future on the current task until all complete, returning the
/// outputs in input order.
async fn join_all<T>(futures: Vec<JoinFuture<'_, T>>) -> Vec<T> {
    let mut pending: Vec<Option<JoinFuture<'_, T>>> = futures.into_iter().map(Some).collect();
    let mut results: Vec<Option<T>> = pending.iter().map(|_| None).collect();
    std::future::poll_fn(|cx| {
        let mut waiting = false;
        for (slot, result) in pending.iter_mut().zip(results.iter_mut()) {
            if let Some(future) = slot {
                match future.as_mut().poll(cx) {
                    std::task::Poll::Ready(value) => {
                        *result = Some(value);
                        *slot = None;
                    }
                    std::task::Poll::Pending => waiting = true,
                }
            }
        }
        if waiting {
            std::task::Poll::Pending
        } else {
            std::task::Poll::Ready(())
        }
    })
    .await;
    results.into_iter().flatten().collect()
}

/// Routes `Vec<Action>` (produced by one lifecycle transition) to registered
/// `ActionHandler`s and audits every attempt to `actions_log`, regardless of
/// outcome (step 13a's "every dispatched action produces an audit row").
pub struct ActionDispatcher<A> {
    channels: Arc<ChannelRegistry>,
    audit: Arc<A>,
    action_timeout: Duration,
}

impl<A: ActionsAudit> ActionDispatcher<A> {
    /// Longest one action may take before it is audited as failed. Notifiers
    /// carry their own transport timeouts; this bounds any that do not.
    pub const DEFAULT_ACTION_TIMEOUT: Duration = Duration::from_secs(60);

    pub fn new(channels: Arc<ChannelRegistry>, audit: Arc<A>) -> Self {
        Self {
            channels,
            audit,
            action_timeout: Self::DEFAULT_ACTION_TIMEOUT,
        }
    }

    pub fn with_action_timeout(mut self, timeout: Duration) -> Self {
        self.action_timeout = timeout;
        self
    }

    pub async fn dispatch(
        &self,
        rule_id: Option<&str>,
        app_identity_id: Option<&str>,
        event: &AlertEvent,
        actions: &[Action],
    ) -> Vec<ActionOutcome> {
        // Actions for different channels run concurrently, each under its own
        // timeout, so one slow channel cannot hold up the rest. Actions for the
        // same channel keep their relative order.
        let mut groups: Vec<(&str, Vec<usize>)> = Vec::new();
        for (index, action) in actions.iter().enumerate() {
            let key = Self::channel_key(action);
            match groups.iter_mut().find(|(existing, _)| *existing == key) {
                Some((_, indices)) => indices.push(index),
                None => groups.push((key, vec![index])),
            }
        }
        let futures: Vec<JoinFuture<'_, Vec<(usize, ActionOutcome)>>> = groups
            .into_iter()
            .map(|(_, indices)| -> JoinFuture<'_, _> {
                Box::pin(async move {
                    let mut done = Vec::with_capacity(indices.len());
                    for index in indices {
                        let outcome = self
                            .run_action(rule_id, app_identity_id, event, &actions[index])
                            .await;
                        done.push((index, outcome));
                    }
                    done
                })
            })
            .collect();
        let mut indexed: Vec<(usize, ActionOutcome)> =
            join_all(futures).await.into_iter().flatten().collect();
        indexed.sort_by_key(|(index, _)| *index);
        indexed.into_iter().map(|(_, outcome)| outcome).collect()
    }

    fn channel_key(action: &Action) -> &str {
        match action {
            Action::Notify { channel_id } => channel_id,
        }
    }

    async fn run_action(
        &self,
        rule_id: Option<&str>,
        app_identity_id: Option<&str>,
        event: &AlertEvent,
        action: &Action,
    ) -> ActionOutcome {
        let handler: Arc<dyn ActionHandler> = match action {
            Action::Notify { channel_id } => match self.channels.get(channel_id) {
                Some(notifier) => Arc::new(NotifyActionHandler::new(notifier, event.clone())),
                None => Arc::new(UnknownChannelHandler),
            },
        };
        let outcome = tokio::time::timeout(self.action_timeout, handler.handle(action))
            .await
            .unwrap_or_else(|_| ActionOutcome::Failed {
                reason: "notification timed out".to_string(),
            });
        self.audit(rule_id, app_identity_id, event, action, &outcome)
            .await;
        outcome
    }

    /// Writes one failed `actions_log` row standing for `dropped` deliveries
    /// of `action` that were refused for `reason` between `first_unix_ms` and
    /// `last_unix_ms`. The row's timestamp is the first drop; the count and
    /// span are carried in the failure reason.
    pub async fn audit_dropped(
        &self,
        rule_id: Option<&str>,
        app_identity_id: Option<&str>,
        action: &Action,
        reason: &str,
        dropped: u64,
        (first_unix_ms, last_unix_ms): (i64, i64),
    ) {
        let entry = AuditedAction {
            rule_id: rule_id.map(str::to_string),
            app_identity_id: app_identity_id.map(str::to_string),
            action: action.clone(),
            outcome: ActionOutcome::Failed {
                reason: dropped_reason(reason, dropped, first_unix_ms, last_unix_ms),
            },
            dispatched_unix_ms: first_unix_ms,
        };
        if let Err(err) = self.audit.log_action(entry).await {
            tracing::warn!(error = %err, "failed to write actions_log audit row");
        }
    }

    async fn audit(
        &self,
        rule_id: Option<&str>,
        app_identity_id: Option<&str>,
        event: &AlertEvent,
        action: &Action,
        outcome: &ActionOutcome,
    ) {
        let entry = AuditedAction {
            rule_id: rule_id.map(str::to_string),
            app_identity_id: app_identity_id.map(str::to_string),
            action: action.clone(),
            outcome: outcome.clone(),
            dispatched_unix_ms: event.ts_unix_ms,
        };
        if let Err(err) = self.audit.log_action(entry).await {
            tracing::warn!(error = %err, "failed to write actions_log audit row");
        }
    }
}

pub(crate) fn severity_label(severity: uplink_proto::alerts::Severity) -> &'static str {
    use uplink_proto::alerts::Severity;
    match severity {
        Severity::Info => "info",
        Severity::Warning => "warning",
        Severity::Critical => "critical",
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::collections::BTreeMap;

    use crate::alerts::lifecycle::AlertEvent;
    use uplink_proto::alerts::Severity;

    pub(crate) fn sample_event() -> AlertEvent {
        AlertEvent {
            alert_id: 1,
            rule_id: "r1".into(),
            rule_name: "Endpoint down".into(),
            severity: Severity::Critical,
            resolved: false,
            summary: "t1 is unreachable".into(),
            details: BTreeMap::new(),
            ts_unix_ms: 1_000,
        }
    }
}

#[cfg(test)]
mod log_secrets;

#[cfg(test)]
mod tests {
    use super::test_support::sample_event;
    use super::*;
    use crate::alerts::test_support::InMemoryPersistence;

    struct AlwaysOk;

    #[async_trait]
    impl Notifier for AlwaysOk {
        async fn notify(&self, _event: &AlertEvent) -> Result<(), NotifierError> {
            Ok(())
        }
    }

    struct AlwaysFails;

    #[async_trait]
    impl Notifier for AlwaysFails {
        async fn notify(&self, _event: &AlertEvent) -> Result<(), NotifierError> {
            Err(NotifierError::Http("boom".into()))
        }
    }

    struct NoopSink;

    impl desktop::ToastSink for NoopSink {
        fn publish(&self, _toast: uplink_proto::alerts::ToastNotification) -> bool {
            true
        }
    }

    /// F2: SMTP names no URL, so its host/port pair is what gets validated,
    /// and it is validated on save - before the channel is usable at all.
    #[tokio::test]
    async fn smtp_channels_pointing_at_an_internal_host_are_refused_on_save() {
        let config = ChannelConfig {
            id: "mail".into(),
            name: "mail".into(),
            enabled: true,
            kind: ChannelKind::Smtp {
                host: "192.168.1.9".into(),
                port: 25,
                tls: uplink_proto::alerts::SmtpTls::None,
                username: None,
                username_set: false,
                from: "uplink@example.com".into(),
                to: vec!["me@example.com".into()],
                allow_private_networks: false,
            },
        };

        // `let ... else` rather than `expect_err`: the success type is
        // `Arc<dyn Notifier>`, which is deliberately not `Debug`.
        let Err(err) = build_notifier(
            &config,
            Some("password".into()),
            HttpSender::production(crate::http_clients::HttpClients::system())
                .expect("build production sender"),
            Arc::new(NoopSink),
        )
        .await
        else {
            panic!("an internal SMTP host must be refused on save");
        };

        assert!(
            matches!(err, NotifierError::MailServerOnLocalNetwork),
            "{err}"
        );
        assert!(!err.to_string().contains("192.168"), "{err}");
    }

    /// F2 gap: the Gotify server URL must be refused on save even
    /// before a token is set, through the same guard the send path uses -
    /// not just once a token makes the channel "complete".
    #[tokio::test]
    async fn gotify_channels_pointing_at_an_internal_host_are_refused_on_save_without_a_token() {
        use uplink_core::net_guard::AddressClass;

        let config = ChannelConfig {
            id: "gotify".into(),
            name: "gotify".into(),
            enabled: true,
            kind: ChannelKind::Gotify {
                server_url: "https://127.0.0.1".into(),
                server_url_set: false,
            },
        };

        let Err(err) = build_notifier(
            &config,
            None,
            HttpSender::production(crate::http_clients::HttpClients::system())
                .expect("build production sender"),
            Arc::new(NoopSink),
        )
        .await
        else {
            panic!("an internal Gotify server URL must be refused on save, token or not");
        };

        assert!(
            matches!(
                err,
                NotifierError::Destination(GuardError::BlockedAddress {
                    class: AddressClass::Loopback
                })
            ),
            "{err}"
        );
        assert!(!err.to_string().contains("127.0.0.1"), "{err}");
    }

    #[tokio::test]
    async fn every_dispatched_action_is_audited_regardless_of_outcome() {
        let registry = Arc::new(ChannelRegistry::new());
        registry.insert("ok", Arc::new(AlwaysOk));
        registry.insert("bad", Arc::new(AlwaysFails));
        let audit = Arc::new(InMemoryPersistence::default());
        let dispatcher = ActionDispatcher::new(registry, audit.clone());

        let actions = vec![
            Action::Notify {
                channel_id: "ok".into(),
            },
            Action::Notify {
                channel_id: "bad".into(),
            },
            Action::Notify {
                channel_id: "missing".into(),
            },
        ];
        let outcomes = dispatcher
            .dispatch(Some("r1"), None, &sample_event(), &actions)
            .await;

        assert_eq!(outcomes.len(), 3);
        assert_eq!(outcomes[0], ActionOutcome::Succeeded);
        assert!(matches!(outcomes[1], ActionOutcome::Failed { .. }));
        assert!(matches!(outcomes[2], ActionOutcome::Failed { .. }));
        assert_eq!(
            audit.audited_actions().len(),
            3,
            "every dispatched action must produce an actions_log row"
        );
    }

    struct NeverCompletes;

    #[async_trait]
    impl Notifier for NeverCompletes {
        async fn notify(&self, _event: &AlertEvent) -> Result<(), NotifierError> {
            std::future::pending().await
        }
    }

    #[tokio::test]
    async fn an_action_that_never_completes_is_audited_as_timed_out() {
        let registry = Arc::new(ChannelRegistry::new());
        registry.insert("stuck", Arc::new(NeverCompletes));
        let audit = Arc::new(InMemoryPersistence::default());
        let dispatcher = ActionDispatcher::new(registry, audit.clone())
            .with_action_timeout(Duration::from_millis(20));
        let actions = [Action::Notify {
            channel_id: "stuck".into(),
        }];

        let outcomes = dispatcher
            .dispatch(Some("r1"), None, &sample_event(), &actions)
            .await;

        assert!(
            matches!(&outcomes[..], [ActionOutcome::Failed { reason }] if reason.contains("timed out"))
        );
        assert_eq!(audit.audited_actions().len(), 1);
    }
}
