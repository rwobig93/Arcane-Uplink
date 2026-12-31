//! `alerts` pillar: rules, notification channels, quiet hours, alert
//! lifecycle history, the actions audit log and desktop toast delivery to the
//! UI.
//!
//! Also defines [`AlertInput`], the single input contract every pillar feeds
//! into the agent's alert engine (`uplink_agent::alerts`). It lives here
//! rather than in `uplink-core` because it carries pillar payload types that
//! only exist in this crate.
//!
//! Secrets (webhook URLs, tokens, SMTP passwords) are write-only over IPC:
//! set via [`ConfigureCommand::SetChannelSecret`], stored in the OS keyring
//! (on Linux in the agent's own file store), and reported back only as
//! [`ChannelView::secret_set`]. Configuration fields that also grant access to a
//! channel (ntfy topic, server URL path, SMTP username) are withheld from
//! `Read`-tier responses and reported by their own `*_set` flag on
//! [`ChannelKind`].

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use uplink_core::action::{Action, ActionOutcome};
use uplink_core::collector::CollectorHealth;
use uplink_core::net_guard::{GuardPolicy, NetGuard};
use uplink_core::tier::PermissionTier;

use crate::host_changes::HostChange;
use crate::installs::{InstallChangeKind, InstallEvent, PackageSourceKind};
use crate::network::{ActivityEvent, ActivityKind};
use crate::pillar::{PillarCommand, PillarTopic};
use crate::query::{EventQuery, TimeRange, UnixMs};
use crate::reachability::{ReachabilityEvent, ReachabilityEventKind};

pub const PILLAR: &str = "alerts";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Command {
    Read(ReadCommand),
    Configure(ConfigureCommand),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ReadCommand {
    Rules,
    Channels,
    QuietHours,
    /// Alert lifecycle rows, newest first, optionally by state.
    Alerts {
        query: EventQuery,
        state: Option<AlertState>,
    },
    ActionsLog {
        query: EventQuery,
    },
    /// When each metric rule's reading last matched a sample.
    RuleActivity,
    /// One page of alerts newest first, filtered by the agent.
    AlertsPage(AlertPageRequest),
}

/// Most rows one [`ReadCommand::AlertsPage`] returns; larger limits are clamped.
pub const MAX_ALERT_PAGE: u32 = 200;

/// Which alerts a paged read covers.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AlertFilter {
    #[serde(default)]
    pub state: Option<AlertState>,
    /// Leaves out alerts that have been acknowledged.
    #[serde(default)]
    pub unacknowledged_only: bool,
    /// Whitespace-separated terms that must each appear, case-insensitively, in the
    /// alert's summary, rule name, severity, state, acknowledging account, dedup key or details.
    #[serde(default)]
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlertPageRequest {
    #[serde(default)]
    pub filter: AlertFilter,
    /// Alerts fired in this range are covered.
    pub range: TimeRange,
    #[serde(default)]
    pub offset: u32,
    #[serde(default)]
    pub limit: u32,
}

impl AlertPageRequest {
    /// `limit` clamped to `1..=MAX_ALERT_PAGE`.
    pub fn effective_limit(&self) -> u32 {
        self.limit.clamp(1, MAX_ALERT_PAGE)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlertPage {
    pub records: Vec<AlertRecord>,
    /// Alerts matching the whole filter.
    pub total: u32,
    /// Alerts matching the range and state only.
    pub unfiltered_total: u32,
}

/// Per-rule match tracking for a metric rule; kept in memory by the agent,
/// so it starts empty after a restart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleActivity {
    pub rule_id: String,
    /// `None` when no sample has matched the rule's reading since the
    /// service started.
    #[serde(default)]
    pub last_matched_unix_ms: Option<UnixMs>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ConfigureCommand {
    UpsertRule(Rule),
    DeleteRule {
        rule_id: String,
    },
    UpsertChannel(ChannelConfig),
    DeleteChannel {
        channel_id: String,
    },
    /// Stores the channel's secret in the OS keyring, or on Linux in the
    /// agent's own file store.
    SetChannelSecret {
        channel_id: String,
        secret: Secret,
    },
    /// Sends a test notification through the channel.
    TestChannel {
        channel_id: String,
    },
    SetQuietHours(QuietHours),
    /// Stops repeat notifications for the alert's context until it resolves.
    AcknowledgeAlert {
        alert_id: i64,
    },
    /// Suppresses notifications for the alert's context until `until_unix_ms`.
    SnoozeAlert {
        alert_id: i64,
        until_unix_ms: UnixMs,
    },
    UnsnoozeAlert {
        alert_id: i64,
    },
    /// [`Self::AcknowledgeAlert`] for at most [`MAX_BULK_ALERT_IDS`] alerts in one store write;
    /// answered with [`Response::BulkResult`].
    AcknowledgeAlerts {
        alert_ids: Vec<i64>,
    },
    /// [`Self::SnoozeAlert`] for at most [`MAX_BULK_ALERT_IDS`] alerts.
    SnoozeAlerts {
        alert_ids: Vec<i64>,
        until_unix_ms: UnixMs,
    },
    /// [`Self::UnsnoozeAlert`] for at most [`MAX_BULK_ALERT_IDS`] alerts.
    UnsnoozeAlerts {
        alert_ids: Vec<i64>,
    },
    /// Acknowledges every firing alert fired in `range` that `filter` matches, exactly as
    /// [`ReadCommand::AlertsPage`] selects them; answered with [`Response::BulkResult`].
    AcknowledgeMatching {
        filter: AlertFilter,
        range: TimeRange,
    },
    /// [`Self::AcknowledgeMatching`]'s selection, snoozed until `until_unix_ms`.
    SnoozeMatching {
        filter: AlertFilter,
        range: TimeRange,
        until_unix_ms: UnixMs,
    },
    /// [`Self::AcknowledgeMatching`]'s selection, unsnoozed.
    UnsnoozeMatching {
        filter: AlertFilter,
        range: TimeRange,
    },
}

/// Most ids one `AcknowledgeAlerts`, `SnoozeAlerts` or `UnsnoozeAlerts` carries.
pub const MAX_BULK_ALERT_IDS: usize = 500;

/// How a many-alert command went: alerts changed, and the ones refused with the reason the
/// single-alert command would give.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BulkAlertResult {
    pub done: u32,
    pub failed: Vec<BulkAlertFailure>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BulkAlertFailure {
    pub alert_id: i64,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Response {
    Rules(Vec<Rule>),
    Channels(Vec<ChannelView>),
    QuietHours(QuietHours),
    Alerts(Vec<AlertRecord>),
    ActionsLog(Vec<ActionLogEntry>),
    Ack,
    /// One entry per metric rule.
    RuleActivity(Vec<RuleActivity>),
    AlertsPage(AlertPage),
    BulkResult(BulkAlertResult),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Topic {
    /// Alert fired/resolved lifecycle transitions.
    Lifecycle,
    /// Desktop toast requests; the UI shows them via
    /// native notifications (services cannot show toasts).
    Toasts,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Event {
    Fired(AlertRecord),
    Resolved(AlertRecord),
    Toast(ToastNotification),
}

/// Everything the alert engine consumes, fed by every pillar through a
/// bounded channel (`uplink_collectors::service::AlertSink`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AlertInput {
    /// A metric sample; `series` is the store series name (e.g.
    /// `resources.cpu.total_pct`, see `resources::SeriesKey::series_name`).
    Metric {
        series: String,
        value: f64,
        ts_unix_ms: UnixMs,
    },
    Install(Box<InstallEvent>),
    Network(ActivityEvent),
    Reachability(ReachabilityEvent),
    /// Collector health transitions, so data gaps can be explained.
    CollectorHealth {
        collector: String,
        health: CollectorHealth,
        ts_unix_ms: UnixMs,
    },
    /// A device, hardware or system-file change. No rule kind matches it;
    /// it only feeds the event log.
    HostChange(HostChange),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Severity {
    Info,
    Warning,
    Critical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Comparison {
    Above,
    Below,
}

/// A well-formed metric reading name such as `resources.cpu.total_pct` or
/// `resources.disk.read_bps[sda]`: at least two dot-separated segments of
/// lowercase letters, digits and `_`, then an optional `[label]`. Matching
/// against real samples stays an exact string comparison; this only rejects
/// names no collector could ever emit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesName(String);

/// Why a reading name was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeriesNameError {
    TooLong,
    /// Fewer than two segments, or a segment that is empty or uses a
    /// character outside `a-z`, `0-9` and `_`.
    BadSegments,
    /// The `[label]` is empty, over 128 characters, contains a control
    /// character, or is not closed at the end of the name.
    BadLabel,
}

impl fmt::Display for SeriesNameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooLong => "reading name is too long",
            Self::BadSegments => "reading name must be lowercase words joined by dots",
            Self::BadLabel => "reading name has an invalid [label]",
        })
    }
}

impl std::error::Error for SeriesNameError {}

impl SeriesName {
    pub const MAX_LEN: usize = 200;
    pub const MAX_LABEL_LEN: usize = 128;

    pub fn parse(name: &str) -> Result<Self, SeriesNameError> {
        if name.len() > Self::MAX_LEN {
            return Err(SeriesNameError::TooLong);
        }
        let path = match name.find('[') {
            Some(open) => {
                let label = name[open + 1..]
                    .strip_suffix(']')
                    .ok_or(SeriesNameError::BadLabel)?;
                let count = label.chars().count();
                if count == 0
                    || count > Self::MAX_LABEL_LEN
                    || label.chars().any(|c| c.is_control() || c == ']')
                {
                    return Err(SeriesNameError::BadLabel);
                }
                &name[..open]
            }
            None => name,
        };
        let segments: Vec<&str> = path.split('.').collect();
        let valid = segments.len() >= 2
            && segments.iter().all(|segment| {
                !segment.is_empty()
                    && segment
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            });
        if !valid {
            return Err(SeriesNameError::BadSegments);
        }
        Ok(Self(name.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum RuleKind {
    /// Fires after `series` stays past `threshold` for `for_ms`; resolves
    /// once it crosses back past `threshold -/+ hysteresis`.
    MetricThreshold {
        series: String,
        comparison: Comparison,
        threshold: f64,
        hysteresis: f64,
        for_ms: u64,
    },
    /// Reachability events of the listed kinds, for one target or all.
    Reachability {
        target_id: Option<String>,
        kinds: Vec<ReachabilityEventKind>,
    },
    /// Network activity events, for one app or all.
    NetworkActivity {
        app_identity_id: Option<String>,
        kinds: Vec<ActivityKind>,
        /// Suppresses a fire when the app's name or exe path matches any
        /// pattern. Persisted before this field existed decode
        /// as an empty list.
        #[serde(default)]
        exclude: Vec<ExclusionPattern>,
    },
    InstallChange {
        kinds: Vec<InstallChangeKind>,
        source: Option<PackageSourceKind>,
        /// Suppresses a fire when the package's name or publisher matches
        /// any pattern. Persisted before this field existed
        /// decode as an empty list.
        #[serde(default)]
        exclude: Vec<ExclusionPattern>,
    },
}

/// Field an [`ExclusionPattern`] tests. `NetworkActivity` exclusions use
/// `Name` (the app's display name) or `Path` (its exe path);
/// `InstallChange` exclusions use `Name` (the package name) or `Publisher`.
/// The agent validates on `UpsertRule` that a rule only uses the pair valid
/// for its `RuleKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExclusionField {
    Name,
    Path,
    Publisher,
}

/// One exclusion rule: `pattern` is a case-insensitive, unanchored (unless
/// it starts with `^`/`$`) regular expression tested against `field`
/// The agent rejects an invalid pattern at
/// `UpsertRule` rather than silently dropping it; compiled regexes are
/// cached per rule id, never recompiled per event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExclusionPattern {
    pub field: ExclusionField,
    pub pattern: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub severity: Severity,
    pub kind: RuleKind,
    /// Channel ids; each yields one `Action::Notify`.
    pub channels: Vec<String>,
    /// Minimum time between re-fires of the same rule + context.
    pub cooldown_secs: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SmtpTls {
    None,
    StartTls,
    Implicit,
}

/// Channel configuration outside the keyring secret.
///
/// Each `*_set` flag is the write-only contract of the field before it, the
/// same shape as [`ChannelView::secret_set`] and
/// `reachability::ServiceCheck::url_set`:
///
/// - **Read tier:** `true` when a value is stored. The field then holds only
///   what is safe to show - a server URL's origin (scheme, host, port; empty
///   when it cannot be redacted safely), an empty topic, no username - while
///   the agent keeps the full value to itself.
/// - **`UpsertChannel`:** `true` keeps the value already stored for this
///   channel and ignores the one sent, so re-saving an unchanged field
///   preserves it exactly. Send `false` with a new value to replace it.
///   Refused when nothing is stored to keep.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChannelKind {
    DesktopToast,
    /// URL is the secret.
    Webhook,
    /// Webhook URL is the secret.
    Discord,
    /// Webhook URL is the secret.
    Slack,
    /// Access token (optional) is the secret.
    Ntfy {
        server_url: String,
        #[serde(default)]
        server_url_set: bool,
        /// On a public ntfy server the topic name is the only access control.
        topic: String,
        #[serde(default)]
        topic_set: bool,
    },
    /// Application token is the secret.
    Gotify {
        server_url: String,
        #[serde(default)]
        server_url_set: bool,
    },
    /// Password is the secret.
    Smtp {
        host: String,
        port: u16,
        tls: SmtpTls,
        username: Option<String>,
        #[serde(default)]
        username_set: bool,
        from: String,
        to: Vec<String>,
        /// Opt in to a mail server on the local network. Not needed for one on
        /// this computer. Off by default, and absent from the wire when off.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        allow_private_networks: bool,
    },
}

impl ChannelKind {
    /// Whether the secret saved for `saved` may still be used with this
    /// channel. A mail password belongs to a server, port and user name, with
    /// encryption not turned off. An ntfy or Gotify token belongs to the scheme,
    /// host and port of the server URL. Where the secret is itself the address
    /// there is nothing to compare. A secret never moves to or from a type that
    /// has a server. Both sides must give the user name the same way (the value,
    /// or kept by `username_set`); `server_url_set` on this side means the
    /// server is unchanged.
    pub fn keeps_secret(&self, saved: &ChannelKind) -> bool {
        let host_name = |host: &str| {
            let host = host.trim().trim_matches(['[', ']']);
            host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase()
        };
        // Parsed as the sender parses it; an address this rejects matches nothing.
        let guard = NetGuard::new(
            GuardPolicy::strict()
                .with_plaintext_http()
                .with_private_networks(),
        );
        let origin = |url: &str| {
            let url = guard.validate_url(url).ok()?;
            Some((url.scheme().to_owned(), host_name(url.host()), url.port()))
        };
        let same_server = |url: &str, saved: &str| {
            origin(url).is_some_and(|server| origin(saved) == Some(server))
        };
        match (self, saved) {
            (
                Self::Smtp {
                    host,
                    port,
                    tls,
                    username,
                    username_set,
                    ..
                },
                Self::Smtp {
                    host: saved_host,
                    port: saved_port,
                    tls: saved_tls,
                    username: saved_username,
                    username_set: saved_username_set,
                    ..
                },
            ) => {
                host_name(host) == host_name(saved_host)
                    && port == saved_port
                    && (*tls != SmtpTls::None || *saved_tls == SmtpTls::None)
                    && (username, username_set) == (saved_username, saved_username_set)
            }
            (
                Self::Ntfy {
                    server_url,
                    server_url_set,
                    ..
                },
                Self::Ntfy {
                    server_url: saved_url,
                    ..
                },
            )
            | (
                Self::Gotify {
                    server_url,
                    server_url_set,
                },
                Self::Gotify {
                    server_url: saved_url,
                    ..
                },
            ) => *server_url_set || same_server(server_url, saved_url),
            (
                Self::DesktopToast | Self::Webhook | Self::Discord | Self::Slack,
                Self::DesktopToast | Self::Webhook | Self::Discord | Self::Slack,
            ) => true,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelConfig {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub kind: ChannelKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelView {
    pub config: ChannelConfig,
    pub secret_set: bool,
    /// Why the service refuses to send through this channel as it is set up,
    /// in words for the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// Write-only secret value; `Debug` is redacted so it never reaches logs.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(pub String);

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// Notification suppression window; shared with updates (see
/// [`crate::schedule`]), re-exported so the alerts IPC shape is unchanged.
pub use crate::schedule::QuietHours;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AlertState {
    Firing,
    Resolved,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AlertContext {
    pub summary: String,
    /// Rule + context identity used for dedup/cooldown.
    pub dedup_key: String,
    pub details: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlertRecord {
    pub id: i64,
    pub rule_id: String,
    pub severity: Severity,
    pub state: AlertState,
    pub fired_unix_ms: UnixMs,
    pub resolved_unix_ms: Option<UnixMs>,
    pub context: AlertContext,
    /// Recorded during quiet hours, while acknowledged or while snoozed;
    /// notifications were not dispatched.
    pub notifications_suppressed: bool,
    /// Acknowledgement and snooze are orthogonal to [`AlertState`].
    #[serde(default)]
    pub acknowledged_at_unix_ms: Option<UnixMs>,
    /// Peer that acknowledged the alert (e.g. Windows user SID).
    #[serde(default)]
    pub acknowledged_by: Option<String>,
    #[serde(default)]
    pub snoozed_until_unix_ms: Option<UnixMs>,
    /// Account name of [`Self::acknowledged_by`] (`DOMAIN\user` or the Unix
    /// user name) when the agent could resolve it; absent from older agents.
    #[serde(default)]
    pub acknowledged_by_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionLogEntry {
    pub id: i64,
    pub rule_id: Option<String>,
    pub app_identity_id: Option<String>,
    pub action: Action,
    pub outcome: ActionOutcome,
    pub dispatched_unix_ms: UnixMs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToastNotification {
    pub alert_id: i64,
    pub title: String,
    pub body: String,
    pub severity: Severity,
    pub resolved: bool,
}

impl PillarCommand for Command {
    const PILLAR: &'static str = PILLAR;
    type Response = Response;

    fn tier(&self) -> PermissionTier {
        match self {
            Command::Read(_) => PermissionTier::Read,
            Command::Configure(_) => PermissionTier::Configure,
        }
    }
}

impl PillarTopic for Topic {
    const PILLAR: &'static str = PILLAR;
    type Event = Event;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::envelope::Request;
    use crate::installs::{InstallEventKind, PackageKey, PackageRecord, TimestampPrecision};
    use crate::query::test_support::assert_round_trip;
    use crate::query::TimeRange;

    fn record() -> AlertRecord {
        AlertRecord {
            id: 1,
            rule_id: "r1".into(),
            severity: Severity::Critical,
            state: AlertState::Firing,
            fired_unix_ms: 10,
            resolved_unix_ms: None,
            context: AlertContext {
                summary: "endpoint down".into(),
                dedup_key: "r1|t1".into(),
                details: BTreeMap::from([("hop".into(), "5".into())]),
            },
            notifications_suppressed: true,
            acknowledged_at_unix_ms: Some(11),
            acknowledged_by: Some("S-1-5-21-1".into()),
            snoozed_until_unix_ms: None,
            acknowledged_by_name: Some("HOST\\alice".into()),
        }
    }

    #[test]
    fn tier_is_derived_from_the_namespace() {
        let read = Request::from_command(&Command::Read(ReadCommand::Rules)).unwrap();
        assert_eq!(read.tier, PermissionTier::Read);
        assert_eq!(read.pillar, PILLAR);
        let configure =
            Request::from_command(&Command::Configure(ConfigureCommand::SetChannelSecret {
                channel_id: "c1".into(),
                secret: Secret("hunter2".into()),
            }))
            .unwrap();
        assert_eq!(configure.tier, PermissionTier::Configure);
    }

    #[test]
    fn messages_round_trip() {
        let query = EventQuery::new(TimeRange::new(0, 1), 10);
        let rule = Rule {
            id: "r1".into(),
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
        };
        let channel = ChannelConfig {
            id: "mail".into(),
            name: "Mail".into(),
            enabled: true,
            kind: ChannelKind::Smtp {
                host: "smtp.example.com".into(),
                port: 587,
                tls: SmtpTls::StartTls,
                username: Some("me".into()),
                username_set: false,
                from: "uplink@example.com".into(),
                to: vec!["me@example.com".into()],
                allow_private_networks: false,
            },
        };
        for command in [
            Command::Read(ReadCommand::Rules),
            Command::Read(ReadCommand::Channels),
            Command::Read(ReadCommand::QuietHours),
            Command::Read(ReadCommand::Alerts {
                query,
                state: Some(AlertState::Firing),
            }),
            Command::Read(ReadCommand::ActionsLog { query }),
            Command::Read(ReadCommand::RuleActivity),
            Command::Read(ReadCommand::AlertsPage(AlertPageRequest {
                filter: AlertFilter {
                    state: Some(AlertState::Resolved),
                    unacknowledged_only: true,
                    text: Some("cpu hot".into()),
                },
                range: TimeRange::new(5, 50),
                offset: 25,
                limit: 25,
            })),
            Command::Configure(ConfigureCommand::UpsertRule(rule.clone())),
            Command::Configure(ConfigureCommand::DeleteRule {
                rule_id: "r1".into(),
            }),
            Command::Configure(ConfigureCommand::UpsertChannel(channel.clone())),
            Command::Configure(ConfigureCommand::DeleteChannel {
                channel_id: "mail".into(),
            }),
            Command::Configure(ConfigureCommand::SetChannelSecret {
                channel_id: "mail".into(),
                secret: Secret("pw".into()),
            }),
            Command::Configure(ConfigureCommand::TestChannel {
                channel_id: "mail".into(),
            }),
            Command::Configure(ConfigureCommand::SetQuietHours(QuietHours::default())),
            Command::Configure(ConfigureCommand::AcknowledgeAlert { alert_id: 1 }),
            Command::Configure(ConfigureCommand::SnoozeAlert {
                alert_id: 1,
                until_unix_ms: 99,
            }),
            Command::Configure(ConfigureCommand::UnsnoozeAlert { alert_id: 1 }),
            Command::Configure(ConfigureCommand::AcknowledgeAlerts {
                alert_ids: vec![1, 2, 3],
            }),
            Command::Configure(ConfigureCommand::SnoozeAlerts {
                alert_ids: vec![4],
                until_unix_ms: 99,
            }),
            Command::Configure(ConfigureCommand::UnsnoozeAlerts { alert_ids: vec![] }),
            Command::Configure(ConfigureCommand::AcknowledgeMatching {
                filter: AlertFilter {
                    state: Some(AlertState::Firing),
                    unacknowledged_only: true,
                    text: Some("disk".into()),
                },
                range: TimeRange::new(5, 50),
            }),
            Command::Configure(ConfigureCommand::SnoozeMatching {
                filter: AlertFilter::default(),
                range: TimeRange::new(0, 1),
                until_unix_ms: 99,
            }),
            Command::Configure(ConfigureCommand::UnsnoozeMatching {
                filter: AlertFilter::default(),
                range: TimeRange::new(0, 1),
            }),
        ] {
            assert_round_trip(&command);
        }
        for response in [
            Response::Rules(vec![rule]),
            Response::Channels(vec![ChannelView {
                config: channel,
                secret_set: true,
                problem: None,
            }]),
            Response::QuietHours(QuietHours {
                enabled: true,
                start_minute_of_day: 1320,
                end_minute_of_day: 420,
            }),
            Response::Alerts(vec![record()]),
            Response::ActionsLog(vec![ActionLogEntry {
                id: 1,
                rule_id: Some("r1".into()),
                app_identity_id: None,
                action: Action::Notify {
                    channel_id: "desktop".into(),
                },
                outcome: ActionOutcome::Failed {
                    reason: "no ui".into(),
                },
                dispatched_unix_ms: 11,
            }]),
            Response::Ack,
            Response::AlertsPage(AlertPage {
                records: vec![record()],
                total: 51,
                unfiltered_total: 80,
            }),
            Response::BulkResult(BulkAlertResult {
                done: 198,
                failed: vec![BulkAlertFailure {
                    alert_id: 7,
                    reason: "That alert has already cleared.".into(),
                }],
            }),
            Response::RuleActivity(vec![
                RuleActivity {
                    rule_id: "r1".into(),
                    last_matched_unix_ms: Some(5),
                },
                RuleActivity {
                    rule_id: "r2".into(),
                    last_matched_unix_ms: None,
                },
            ]),
        ] {
            assert_round_trip(&response);
        }
        assert_round_trip(&Topic::Lifecycle);
        assert_round_trip(&Topic::Toasts);
        assert_round_trip(&Event::Fired(record()));
        assert_round_trip(&Event::Toast(ToastNotification {
            alert_id: 1,
            title: "Down".into(),
            body: "t1".into(),
            severity: Severity::Critical,
            resolved: false,
        }));
    }

    #[test]
    fn a_page_request_without_optional_fields_reads_as_unfiltered() {
        let request: AlertPageRequest =
            serde_json::from_str(r#"{"range":{"start_unix_ms":1,"end_unix_ms":2}}"#).unwrap();
        assert_eq!(request.filter, AlertFilter::default());
        assert_eq!((request.offset, request.limit), (0, 0));
        assert_eq!(request.effective_limit(), 1);
        let huge = AlertPageRequest {
            limit: u32::MAX,
            ..request
        };
        assert_eq!(huge.effective_limit(), MAX_ALERT_PAGE);
    }

    #[test]
    fn series_names_accept_every_real_reading_shape() {
        for name in [
            "resources.cpu.total_pct",
            "resources.cpu.core_pct[0]",
            "resources.cpu.frequency_mhz",
            "resources.memory.used_bytes",
            "resources.swap.used_bytes",
            "resources.disk.used_bytes[/dev/sda1]",
            "resources.disk.read_bps[sda]",
            "resources.disk.write_bps[nvme0n1]",
            "resources.disk.busy_pct[C:]",
            "resources.net.rx_bps[Ethernet 2]",
            "resources.network.util_pct",
            "resources.gpu.util_pct[0]",
            "resources.gpu.memory_used_bytes[0]",
            "resources.system.load_1m",
            "resources.pressure.cpu_some_avg10",
            "resources.sensor.temperature_c[coretemp Package id 0]",
        ] {
            assert_eq!(SeriesName::parse(name).unwrap().as_str(), name, "{name}");
        }
    }

    #[test]
    fn series_names_refuse_malformed_input() {
        let long_label = format!("resources.disk.read_bps[{}]", "a".repeat(129));
        let long_name = format!("resources.{}", "a".repeat(200));
        for (bad, error) in [
            ("", SeriesNameError::BadSegments),
            ("cpu", SeriesNameError::BadSegments),
            ("Resources.cpu.total_pct", SeriesNameError::BadSegments),
            ("resources..total_pct", SeriesNameError::BadSegments),
            ("resources.cpu.total pct", SeriesNameError::BadSegments),
            (".cpu", SeriesNameError::BadSegments),
            ("resources.cpu.", SeriesNameError::BadSegments),
            ("[sda]", SeriesNameError::BadSegments),
            ("resources.disk.read_bps[]", SeriesNameError::BadLabel),
            ("resources.disk.read_bps[sda", SeriesNameError::BadLabel),
            ("resources.disk.read_bps[a]b]", SeriesNameError::BadLabel),
            ("resources.disk.read_bps[sda]x", SeriesNameError::BadLabel),
            ("resources.disk.read_bps[a\nb]", SeriesNameError::BadLabel),
            (long_label.as_str(), SeriesNameError::BadLabel),
            (long_name.as_str(), SeriesNameError::TooLong),
        ] {
            assert_eq!(SeriesName::parse(bad), Err(error), "{bad:?}");
        }
    }

    #[test]
    fn a_record_without_the_acknowledger_name_still_decodes() {
        let mut value = serde_json::to_value(record()).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .remove("acknowledged_by_name");
        let decoded: AlertRecord = serde_json::from_value(value).unwrap();
        assert_eq!(decoded.acknowledged_by_name, None);
        assert_eq!(decoded.acknowledged_by.as_deref(), Some("S-1-5-21-1"));
    }

    #[test]
    fn alert_inputs_round_trip() {
        let install = InstallEvent {
            package: PackageRecord::new(
                PackageKey::source_name(&PackageSourceKind::Pacman, "git"),
                "git",
                PackageSourceKind::Pacman,
            ),
            kind: InstallEventKind::Installed,
            ts_unix_ms: 1,
            precision: TimestampPrecision::Exact,
            detected_by: PackageSourceKind::Pacman,
        };
        for input in [
            AlertInput::Metric {
                series: "resources.cpu.total_pct".into(),
                value: 95.0,
                ts_unix_ms: 1,
            },
            AlertInput::Install(Box::new(install)),
            AlertInput::Reachability(ReachabilityEvent::EndpointRecovered {
                target_id: "t1".into(),
                down_for_ms: 5_000,
                ts_unix_ms: 2,
            }),
            AlertInput::CollectorHealth {
                collector: "network.linux".into(),
                health: CollectorHealth::Degraded {
                    reason: "no BTF".into(),
                },
                ts_unix_ms: 3,
            },
        ] {
            assert_round_trip(&input);
        }
    }

    /// The pre-change `NetworkActivity`/`InstallChange` `RuleKind` shape,
    /// which had no `exclude` field.
    #[derive(Serialize)]
    enum LegacyRuleKind {
        NetworkActivity {
            app_identity_id: Option<String>,
            kinds: Vec<ActivityKind>,
        },
        InstallChange {
            kinds: Vec<InstallChangeKind>,
            source: Option<PackageSourceKind>,
        },
    }

    /// Rules persisted before exclusions existed must still decode,
    /// with an empty `exclude` list rather than failing to deserialise.
    #[test]
    fn rules_written_before_exclusions_existed_still_deserialise_with_an_empty_list() {
        let legacy = [
            (
                LegacyRuleKind::NetworkActivity {
                    app_identity_id: Some("app-1".into()),
                    kinds: vec![ActivityKind::NewAppConnection],
                },
                RuleKind::NetworkActivity {
                    app_identity_id: Some("app-1".into()),
                    kinds: vec![ActivityKind::NewAppConnection],
                    exclude: Vec::new(),
                },
            ),
            (
                LegacyRuleKind::InstallChange {
                    kinds: vec![InstallChangeKind::Installed],
                    source: None,
                },
                RuleKind::InstallChange {
                    kinds: vec![InstallChangeKind::Installed],
                    source: None,
                    exclude: Vec::new(),
                },
            ),
        ];
        for (legacy, expected) in legacy {
            let encoded = crate::codec::FrameCodec::encode(&legacy).expect("legacy kind encodes");
            let decoded: RuleKind =
                crate::codec::FrameCodec::decode(&encoded).expect("legacy kind decodes");
            assert_eq!(decoded, expected);
        }

        assert_round_trip(&RuleKind::NetworkActivity {
            app_identity_id: None,
            kinds: vec![ActivityKind::NewAppConnection],
            exclude: vec![ExclusionPattern {
                field: ExclusionField::Path,
                pattern: r"^C:\\Windows\\".into(),
            }],
        });
        assert_round_trip(&RuleKind::InstallChange {
            kinds: vec![InstallChangeKind::Installed],
            source: None,
            exclude: vec![ExclusionPattern {
                field: ExclusionField::Publisher,
                pattern: "Contoso".into(),
            }],
        });
    }

    /// The pre-change [`ChannelKind`], which had no `*_set` flags.
    #[derive(Serialize)]
    enum LegacyChannelKind {
        Ntfy {
            server_url: String,
            topic: String,
        },
        Gotify {
            server_url: String,
        },
        Smtp {
            host: String,
            port: u16,
            tls: SmtpTls,
            username: Option<String>,
            from: String,
            to: Vec<String>,
        },
    }

    /// Channels persisted or sent before the `*_set` flags must still decode, and
    /// must decode as "use these values", never as "keep a stored one".
    #[test]
    fn channel_kinds_written_before_the_set_flags_still_deserialise() {
        let legacy = [
            (
                LegacyChannelKind::Ntfy {
                    server_url: "https://ntfy.example.com/relay".into(),
                    topic: "private-topic".into(),
                },
                ChannelKind::Ntfy {
                    server_url: "https://ntfy.example.com/relay".into(),
                    server_url_set: false,
                    topic: "private-topic".into(),
                    topic_set: false,
                },
            ),
            (
                LegacyChannelKind::Gotify {
                    server_url: "https://gotify.example.com".into(),
                },
                ChannelKind::Gotify {
                    server_url: "https://gotify.example.com".into(),
                    server_url_set: false,
                },
            ),
            (
                LegacyChannelKind::Smtp {
                    host: "smtp.example.com".into(),
                    port: 587,
                    tls: SmtpTls::StartTls,
                    username: Some("me".into()),
                    from: "uplink@example.com".into(),
                    to: vec!["me@example.com".into()],
                },
                ChannelKind::Smtp {
                    host: "smtp.example.com".into(),
                    port: 587,
                    tls: SmtpTls::StartTls,
                    username: Some("me".into()),
                    username_set: false,
                    from: "uplink@example.com".into(),
                    to: vec!["me@example.com".into()],
                    allow_private_networks: false,
                },
            ),
        ];
        for (legacy, expected) in legacy {
            let encoded = crate::codec::FrameCodec::encode(&legacy).expect("legacy kind encodes");
            let decoded: ChannelKind =
                crate::codec::FrameCodec::decode(&encoded).expect("legacy kind decodes");
            assert_eq!(decoded, expected);
        }

        assert_round_trip(&ChannelView {
            config: ChannelConfig {
                id: "push".into(),
                name: "Push".into(),
                enabled: true,
                kind: ChannelKind::Ntfy {
                    server_url: "https://ntfy.example.com".into(),
                    server_url_set: true,
                    topic: String::new(),
                    topic_set: true,
                },
            },
            secret_set: false,
            problem: None,
        });
    }

    #[test]
    fn secrets_are_redacted_in_debug() {
        let command = ConfigureCommand::SetChannelSecret {
            channel_id: "c".into(),
            secret: Secret("hunter2".into()),
        };
        assert!(!format!("{command:?}").contains("hunter2"));
    }

    #[test]
    fn quiet_hours_wrap_midnight() {
        let overnight = QuietHours {
            enabled: true,
            start_minute_of_day: 22 * 60,
            end_minute_of_day: 7 * 60,
        };
        assert!(overnight.contains(23 * 60));
        assert!(overnight.contains(60));
        assert!(!overnight.contains(12 * 60));
        let daytime = QuietHours {
            start_minute_of_day: 9 * 60,
            end_minute_of_day: 17 * 60,
            ..overnight
        };
        assert!(daytime.contains(9 * 60));
        assert!(!daytime.contains(17 * 60));
        assert!(!QuietHours::default().contains(0));
    }
}
