//! Authorisation: maps a connected peer's OS identity to what it may do.
//!
//! - Windows ([`WindowsAuthorizer`]): tier from token group membership -
//!   SYSTEM or elevated Administrators => `Act`, Interactive => `Configure`,
//!   anything else the pipe DACL let through => `Read`.
//! - Linux ([`LinuxAuthorizer`]): admission requires root, the agent's own
//!   uid, or membership of the socket group (`SO_PEERCRED` + NSS group
//!   lookup); `Configure` and `Act` additionally require a polkit action
//!   chosen by [`polkit_action_for_class`]: [`POLKIT_ACTION_CONFIGURE_EGRESS`]
//!   for `LocalSetting` and `Egress` commands, [`POLKIT_ACTION_CONFIGURE`]
//!   for `Privileged` and unclassified ones; `Act` (the `actions` pillar)
//!   uses [`POLKIT_ACTION_INSPECT`] for `Inspect` commands and
//!   [`POLKIT_ACTION_ACT`] for `Change` commands ([`polkit_action_for_act`]).
//!
//! Every decision function here is pure apart from the injected
//! [`GroupMembership`]/[`PolkitAuthority`] traits, so it is unit tested on all
//! platforms with mocks.

use std::sync::Arc;

use async_trait::async_trait;
use serde::de::DeserializeOwned;
use uplink_core::tier::PermissionTier;
use uplink_proto::codec::FrameCodec;
use uplink_proto::transport::{PeerCredentials, UnixPeer, WindowsPeer};

/// `auth_admin` by default: `Privileged` and unclassified `Configure`
/// commands.
pub const POLKIT_ACTION_CONFIGURE: &str = "dev.arcaneuplink.configure";
/// `allow_active=yes` by default: `LocalSetting` and `Egress` commands from a
/// caller in an active local session. Socket admission has already limited
/// callers to root, the agent user and the socket group.
pub const POLKIT_ACTION_CONFIGURE_EGRESS: &str = "dev.arcaneuplink.configure-egress";
/// `auth_admin_keep` by default: `Change`-class entity actions (end a
/// process, control a service, delete).
pub const POLKIT_ACTION_ACT: &str = "dev.arcaneuplink.act";
/// `auth_admin_keep` by default: `Inspect`-class entity actions (lock
/// holders, folder sizes, deleted-but-open files).
pub const POLKIT_ACTION_INSPECT: &str = "dev.arcaneuplink.inspect";

pub use uplink_proto::actions::ActClass;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthzDecision {
    Allow,
    Deny { reason: String },
}

impl AuthzDecision {
    pub fn deny(reason: impl Into<String>) -> Self {
        Self::Deny {
            reason: reason.into(),
        }
    }

    pub fn is_allowed(&self) -> bool {
        matches!(self, AuthzDecision::Allow)
    }
}

#[async_trait]
pub trait Authorizer: Send + Sync + 'static {
    /// Connection-level admission, evaluated once before the handshake is
    /// accepted.
    async fn admit(&self, peer: &PeerCredentials) -> AuthzDecision;

    /// Whether `peer` may invoke an operation requiring `required`. Called
    /// for every request and subscription.
    async fn authorize(&self, peer: &PeerCredentials, required: PermissionTier) -> AuthzDecision;

    /// [`Authorizer::authorize`] for a command whose [`ConsentClass`] the
    /// dispatcher has derived. The default ignores the class: `authorize`
    /// alone is never weaker than honouring it, and on Windows the class is
    /// enforced later by [`ConsentGate`].
    async fn authorize_command(
        &self,
        peer: &PeerCredentials,
        required: PermissionTier,
        _class: ConsentClass,
    ) -> AuthzDecision {
        self.authorize(peer, required).await
    }

    /// [`Authorizer::authorize`] for an `Act` command of `class`. The default
    /// requires `Act` whatever the class (on Windows: SYSTEM or an elevated
    /// administrator); Linux picks the polkit action by class.
    async fn authorize_act(&self, peer: &PeerCredentials, _class: ActClass) -> AuthzDecision {
        self.authorize(peer, PermissionTier::Act).await
    }
}

/// Derives the [`ActClass`] of an encoded `Act` request for the dispatcher.
pub struct ActClassifier;

impl ActClassifier {
    /// Fails closed to [`ActClass::Change`] for anything that is not a
    /// decodable `actions` `Act` command.
    pub fn request_class(pillar: &str, body: &[u8]) -> ActClass {
        use uplink_proto::actions;
        if pillar != actions::PILLAR {
            return ActClass::Change;
        }
        FrameCodec::decode::<actions::Command>(body)
            .ok()
            .and_then(|command| command.act_class())
            .unwrap_or(ActClass::Change)
    }
}

/// Windows tier policy (see module docs).
#[derive(Debug, Clone, Copy, Default)]
pub struct WindowsAuthorizer;

impl WindowsAuthorizer {
    pub fn granted_tier(peer: &WindowsPeer) -> PermissionTier {
        if peer.is_local_system || peer.is_elevated_admin {
            PermissionTier::Act
        } else if peer.is_interactive {
            PermissionTier::Configure
        } else {
            PermissionTier::Read
        }
    }
}

#[async_trait]
impl Authorizer for WindowsAuthorizer {
    async fn admit(&self, peer: &PeerCredentials) -> AuthzDecision {
        match peer {
            // Admission is enforced by the pipe DACL; reaching here means the
            // kernel already granted the client access.
            PeerCredentials::Windows(_) => AuthzDecision::Allow,
            PeerCredentials::Unix(_) => AuthzDecision::deny("non-Windows peer credentials"),
        }
    }

    async fn authorize(&self, peer: &PeerCredentials, required: PermissionTier) -> AuthzDecision {
        let PeerCredentials::Windows(peer) = peer else {
            return AuthzDecision::deny("non-Windows peer credentials");
        };
        let granted = Self::granted_tier(peer);
        if granted.satisfies(required) {
            AuthzDecision::Allow
        } else {
            AuthzDecision::deny(format!(
                "caller is authorised for {granted:?}, operation requires {required:?}"
            ))
        }
    }
}

/// What a `Configure`-tier command does at the privilege boundary.
///
/// Windows admits any interactive token to `Configure`
/// ([`WindowsAuthorizer::granted_tier`]) while Linux gates the same tier
/// behind polkit `auth_admin`, so the two platforms enforced materially
/// different trust levels for identical operations (review finding F4).
///
/// Product decisions: 2026-09-15 made ordinary settings changes unprompted on
/// Windows while the egress-capable subset needed an elevated token; on
/// 2026-09-28 ("narrow" scope) the user moved that egress subset
/// ([`ConsentClass::Egress`] - reachability targets and `RunNow`, remote
/// alert channels, channel secrets, test-sends) to any *interactive* user,
/// and kept elevation only for standing machine-wide changes to the
/// LocalSystem agent ([`ConsentClass::Privileged`] - the local REST API, its
/// token, storage retention, the proxy, the disk health setup, the system-file
/// watch). Enabling auto-update shared that class until 2026-12-03, when it
/// became a local setting like a manual install.
/// Linux follows the same split through polkit
/// (2026-12-02): `LocalSetting` and `Egress` use
/// [`POLKIT_ACTION_CONFIGURE_EGRESS`] (no prompt for an active session of a
/// socket-group member), `Privileged` keeps [`POLKIT_ACTION_CONFIGURE`]
/// (`auth_admin`). The classes are declared as data in [`ConsentPolicy::TABLE`] rather than
/// as scattered `if` checks, and anything unclassified is treated as
/// [`ConsentClass::Privileged`] so a new command fails closed.
///
/// The class itself and the platform rule are defined once, in
/// `uplink_collectors::reachability::consent`: that crate holds the
/// reachability pillar's configure boundary and the agent depends on it, not
/// the other way round, so both pillars enforce the same code instead of two
/// implementations that can drift.
pub use uplink_collectors::reachability::consent::ConsentClass;

/// The declarative classification of every `Configure`-tier command.
pub struct ConsentPolicy;

impl ConsentPolicy {
    /// `(pillar, command variant, class)`. Adding a command without adding a
    /// row here leaves it [`ConsentClass::Privileged`] - the safe default -
    /// and fails `every_configure_command_is_classified`.
    const TABLE: &'static [(&'static str, &'static str, ConsentClass)] = &[
        // agent: log verbosity is agent-local, but the local REST API opens a
        // listening socket in the LocalSystem process and mints the only
        // credential guarding it - a standing machine-wide change,
        // so it keeps elevation.
        ("agent", "SetLogLevel", ConsentClass::LocalSetting),
        ("agent", "SetLocalApi", ConsentClass::Privileged),
        ("agent", "RotateLocalApiToken", ConsentClass::Privileged),
        // A shorter retention window or smaller size cap deletes every user's
        // history, so it keeps elevation.
        ("agent", "SetStorage", ConsentClass::Privileged),
        // Rewrites the machine-wide database and holds every user's history
        // writes until it ends, so it keeps elevation like `SetStorage`.
        ("agent", "CompactStore", ConsentClass::Privileged),
        // Whoever chooses the proxy sees the host names the agent contacts
        // for every user and can block updates and notifications. A test
        // signs in there with the stored password.
        ("agent", "SetProxy", ConsentClass::Privileged),
        ("agent", "TestProxy", ConsentClass::Privileged),
        // Installs a system package as root.
        ("agent", "SetUpDiskHealth", ConsentClass::Privileged),
        // An orderly stop that the service manager turns into a restart. It
        // changes no setting, and `updates` `Install` already lets any
        // interactive user restart the agent.
        ("agent", "Restart", ConsentClass::LocalSetting),
        // GeoIP databases: the agent fetches DB-IP's compile-time URL with no
        // caller data, and installs a file only after it opens as an mmdb
        // and answers a test lookup. On (the default) it already does so at
        // startup and monthly, so switching downloads on or off changes only
        // whether that happens, and a refresh only when; a refresh keeps
        // databases installed in the last few minutes, which bounds repeats.
        ("agent", "SetGeoipDownload", ConsentClass::LocalSetting),
        ("agent", "RefreshGeoip", ConsentClass::LocalSetting),
        // Writes one bounded Service Change event: fixed templates, times
        // clamped, rate limited and deduplicated in `connection_loss`. The
        // tier check already keeps Read-tier callers out.
        ("agent", "ReportConnectionLoss", ConsentClass::LocalSetting),
        // alerts: channel destinations and secrets drive outbound delivery on
        // the signed-in user's behalf - any interactive user, bounded by the `net_guard` SSRF policy.
        ("alerts", "UpsertRule", ConsentClass::LocalSetting),
        ("alerts", "DeleteRule", ConsentClass::LocalSetting),
        // UpsertChannel is refined per channel kind - see `channel_class`.
        ("alerts", "UpsertChannel", ConsentClass::Egress),
        ("alerts", "DeleteChannel", ConsentClass::LocalSetting),
        ("alerts", "SetChannelSecret", ConsentClass::Egress),
        ("alerts", "TestChannel", ConsentClass::Egress),
        ("alerts", "SetQuietHours", ConsentClass::LocalSetting),
        ("alerts", "AcknowledgeAlert", ConsentClass::LocalSetting),
        ("alerts", "SnoozeAlert", ConsentClass::LocalSetting),
        ("alerts", "UnsnoozeAlert", ConsentClass::LocalSetting),
        // The many-alert forms of the three above.
        ("alerts", "AcknowledgeAlerts", ConsentClass::LocalSetting),
        ("alerts", "SnoozeAlerts", ConsentClass::LocalSetting),
        ("alerts", "UnsnoozeAlerts", ConsentClass::LocalSetting),
        ("alerts", "AcknowledgeMatching", ConsentClass::LocalSetting),
        ("alerts", "SnoozeMatching", ConsentClass::LocalSetting),
        ("alerts", "UnsnoozeMatching", ConsentClass::LocalSetting),
        // events: read state is per calling user. SetSettings changes kinds,
        // throughput thresholds and exclusions only; `EventsService` refuses
        // one that changes the watched paths, silences System file changed or
        // changes its exclusions, which only SetWatchPaths carries. The
        // LocalSystem watcher opens every extra path with its own token and
        // ignores hide changes to watched files, so SetWatchPaths keeps
        // elevation (see `event_settings_class`).
        ("events", "MarkRead", ConsentClass::LocalSetting),
        ("events", "MarkUnread", ConsentClass::LocalSetting),
        ("events", "MarkAllRead", ConsentClass::LocalSetting),
        ("events", "SetSettings", ConsentClass::LocalSetting),
        ("events", "SetWatchPaths", ConsentClass::Privileged),
        // reachability: a target is a probe destination; RunNow fires one now.
        // Any interactive user, bounded by `ProbeLimits`.
        ("reachability", "UpsertTarget", ConsentClass::Egress),
        ("reachability", "RemoveTarget", ConsentClass::LocalSetting),
        ("reachability", "RunNow", ConsentClass::Egress),
        // updates: CheckNow fetches a compile-time constant
        // URL with no caller data - the request the agent makes on its check interval
        // anyway - so it is not a caller-steered egress.
        ("updates", "CheckNow", ConsentClass::LocalSetting),
        // Enabling auto_update lets the agent install unattended for every
        // user on the machine, but only what `Install` would accept: the
        // latest release from the fixed manifest, strictly newer, sha256 and
        // minisign verified. It changes when an authentic upgrade happens,
        // not what runs.
        ("updates", "SetSettings", ConsentClass::LocalSetting),
        // Install runs a SYSTEM installer, so it is not "local"
        // in effect - but nothing about it is caller-steered: the request is
        // a version string that must equal the latest release from the fixed
        // manifest URL, be strictly newer than the running agent, and pass
        // sha256 + minisign against the embedded key before anything runs.
        // The caller chooses only *when* an already-authentic upgrade
        // happens, so the one-click side-panel update works unelevated.
        ("updates", "Install", ConsentClass::LocalSetting),
        // actions: cancelling stops a job early and starts nothing. CancelJob
        // only reaches the caller's own jobs; CancelWatchedJob only the one
        // job bound to a token the caller holds.
        ("actions", "CancelJob", ConsentClass::LocalSetting),
        ("actions", "CancelWatchedJob", ConsentClass::LocalSetting),
        // resources, network, installs: what the agent reads and how often,
        // within the bounds each pillar enforces. Any interactive Windows
        // user; Linux still asks an administrator (see `request_class`).
        ("resources", "SetSettings", ConsentClass::LocalSetting),
        ("network", "SetSettings", ConsentClass::LocalSetting),
        ("installs", "SetSettings", ConsentClass::LocalSetting),
        // Re-reads the package sources now; it takes no caller input.
        ("installs", "Rescan", ConsentClass::LocalSetting),
    ];

    /// Fails closed: an unlisted command gets the strictest class.
    pub fn class_for(pillar: &str, command: &str) -> ConsentClass {
        Self::TABLE
            .iter()
            .find(|(p, c, _)| *p == pillar && *c == command)
            .map(|(_, _, class)| *class)
            .unwrap_or(ConsentClass::Privileged)
    }

    /// Whether `command` carries an explicit decision (as opposed to falling
    /// back to the default).
    pub fn is_classified(pillar: &str, command: &str) -> bool {
        Self::TABLE
            .iter()
            .any(|(p, c, _)| *p == pillar && *c == command)
    }

    /// The class of an encoded request `body` routed to `pillar`, derived by
    /// the dispatcher before the pillar runs, so the Linux authorizer can pick
    /// the polkit action.
    ///
    /// It is the same [`ConsentClassified::consent_class`] the pillars enforce,
    /// so it can never be weaker than their own gate. Fails closed to
    /// [`ConsentClass::Privileged`] for a `Read` command and a body that does
    /// not decode as `pillar`'s command. Installs, network and resources are
    /// deliberately left to that fallback although [`Self::TABLE`] has them as
    /// `LocalSetting`: on Linux they keep needing an administrator. Events
    /// `SetSettings` is `LocalSetting` here: the pillar refuses one that
    /// changes what only the `Privileged` `SetWatchPaths` may change.
    pub fn request_class(pillar: &str, body: &[u8]) -> ConsentClass {
        use uplink_proto::{actions, agent, alerts, events, reachability, updates};

        fn decoded<C: DeserializeOwned>(
            body: &[u8],
            configure_class: impl FnOnce(C) -> Option<ConsentClass>,
        ) -> ConsentClass {
            FrameCodec::decode::<C>(body)
                .ok()
                .and_then(configure_class)
                .unwrap_or(ConsentClass::Privileged)
        }

        match pillar {
            agent::PILLAR => decoded(body, |command: agent::Command| match command {
                agent::Command::Configure(c) => Some(c.consent_class()),
                agent::Command::Read(_) => None,
            }),
            alerts::PILLAR => decoded(body, |command: alerts::Command| match command {
                alerts::Command::Configure(c) => Some(c.consent_class()),
                alerts::Command::Read(_) => None,
            }),
            events::PILLAR => decoded(body, |command: events::Command| match command {
                events::Command::Configure(c) => Some(c.consent_class()),
                events::Command::Read(_) => None,
            }),
            reachability::PILLAR => decoded(body, |command: reachability::Command| match command {
                reachability::Command::Configure(c) => Some(c.consent_class()),
                reachability::Command::Read(_) => None,
            }),
            updates::PILLAR => decoded(body, |command: updates::Command| match command {
                updates::Command::Configure(c) => Some(c.consent_class()),
                updates::Command::Read(_) => None,
            }),
            actions::PILLAR => decoded(body, |command: actions::Command| match command {
                actions::Command::Configure(c) => Some(c.consent_class()),
                actions::Command::Read(_) | actions::Command::Act(_) => None,
            }),
            _ => ConsentClass::Privileged,
        }
    }

    /// Refines `UpsertChannel` and `TestChannel` by channel kind: a
    /// desktop-toast channel is delivered to the UI over the existing
    /// subscription and sends nothing, so creating or test-sending one is an
    /// ordinary settings change. Every kind with a remote destination is
    /// egress. `TestChannel` carries only an id, so `AlertsService::handle`
    /// resolves the stored channel's kind before calling this;
    /// an id with no stored channel is not passed here at all and stays
    /// `Egress` (fail closed).
    ///
    /// The match is exhaustive, so a new channel kind is a compile error here
    /// rather than silently inheriting the cheaper class.
    pub fn channel_class(kind: &uplink_proto::alerts::ChannelKind) -> ConsentClass {
        use uplink_proto::alerts::ChannelKind as K;
        match kind {
            K::DesktopToast => ConsentClass::LocalSetting,
            K::Webhook
            | K::Discord
            | K::Slack
            | K::Ntfy { .. }
            | K::Gotify { .. }
            | K::Smtp { .. } => ConsentClass::Egress,
        }
    }
}

impl ConsentPolicy {
    /// The class of an events settings change against the settings stored
    /// now. The LocalSystem watcher opens every `extra_paths` entry with its
    /// own token, so choosing paths decides what SYSTEM reads (and, for a
    /// network path, whom it authenticates to), and `ignore_paths` hides
    /// changes to files it watches; turning System file changed off,
    /// lowering its criticality, adding, removing or editing one of its
    /// exclusions, or switching the excluded mode while it has exclusions
    /// hides the same tampering signal. Each of those is
    /// [`ConsentClass::Privileged`] and is only accepted through
    /// `SetWatchPaths`; `EventsService` refuses it in `SetSettings`, and this
    /// still classifies it `Privileged` should one reach the gate. Every
    /// other kind's switch and criticality, and the throughput thresholds,
    /// are agent-local display and routing settings that never change what
    /// SYSTEM reads or contacts, so they keep the `SetSettings` row's class
    /// whichever way they move; the audit line in `EventsService` still
    /// records each kind turned off or lowered.
    pub fn event_settings_class(
        current: &uplink_proto::events::EventSettings,
        requested: &uplink_proto::events::EventSettings,
    ) -> ConsentClass {
        Self::event_change_class(&crate::events::service::SettingsChange::between(
            current, requested,
        ))
    }

    /// [`Self::event_settings_class`] for an already computed change.
    pub fn event_change_class(change: &crate::events::service::SettingsChange) -> ConsentClass {
        if Self::changes_watch_paths(change)
            || Self::silences_system_files(change)
            || Self::switches_system_file_exclusions(change)
            || Self::changes_system_file_exclusions(change)
        {
            ConsentClass::Privileged
        } else {
            Self::class_for(uplink_proto::events::PILLAR, "SetSettings")
        }
    }

    pub(crate) fn changes_watch_paths(change: &crate::events::service::SettingsChange) -> bool {
        change.extra_paths.is_some() || change.ignore_paths.is_some()
    }

    /// Whether `change` turns System file changed off or lowers its
    /// criticality.
    pub(crate) fn silences_system_files(change: &crate::events::service::SettingsChange) -> bool {
        use uplink_proto::events::EventKind;
        change.disabled.contains(&EventKind::SystemFileChanged)
            || change
                .lowered
                .iter()
                .any(|(kind, _, _)| *kind == EventKind::SystemFileChanged)
    }

    /// Whether `change` switches the excluded mode while System file changed
    /// has exclusions: going to `Ignore` drops the system file changes they
    /// match, and going to `Log` is the same decision in reverse.
    pub(crate) fn switches_system_file_exclusions(
        change: &crate::events::service::SettingsChange,
    ) -> bool {
        change.excluded_mode.is_some() && change.system_file_exclusions
    }

    /// Whether `change` adds, removes or changes the pattern of a System
    /// file changed exclusion, any of which can hide or reveal changes to
    /// watched system files.
    pub(crate) fn changes_system_file_exclusions(
        change: &crate::events::service::SettingsChange,
    ) -> bool {
        use uplink_proto::events::EventKind;
        change
            .exclusions
            .iter()
            .any(|(kind, ..)| *kind == EventKind::SystemFileChanged)
    }
}

/// A `Configure`-tier command enum that can be classified. The
/// [`Self::command_name`] match must be exhaustive, so adding a variant is a
/// compile error until it is named here, and an unlisted name then falls back
/// to [`ConsentClass::Privileged`].
pub trait ConsentClassified {
    const PILLAR: &'static str;

    fn command_name(&self) -> &'static str;

    fn consent_class(&self) -> ConsentClass {
        ConsentPolicy::class_for(Self::PILLAR, self.command_name())
    }
}

impl ConsentClassified for uplink_proto::agent::ConfigureCommand {
    const PILLAR: &'static str = uplink_proto::agent::PILLAR;

    fn command_name(&self) -> &'static str {
        use uplink_proto::agent::ConfigureCommand as C;
        match self {
            C::SetLogLevel { .. } => "SetLogLevel",
            C::SetLocalApi(_) => "SetLocalApi",
            C::RotateLocalApiToken => "RotateLocalApiToken",
            C::SetStorage(_) => "SetStorage",
            C::Restart => "Restart",
            C::SetGeoipDownload { .. } => "SetGeoipDownload",
            C::RefreshGeoip => "RefreshGeoip",
            C::ReportConnectionLoss(_) => "ReportConnectionLoss",
            C::CompactStore => "CompactStore",
            C::SetProxy(_) => "SetProxy",
            C::TestProxy => "TestProxy",
            C::SetUpDiskHealth => "SetUpDiskHealth",
        }
    }
}

impl ConsentClassified for uplink_proto::alerts::ConfigureCommand {
    const PILLAR: &'static str = uplink_proto::alerts::PILLAR;

    fn command_name(&self) -> &'static str {
        use uplink_proto::alerts::ConfigureCommand as C;
        match self {
            C::UpsertRule(_) => "UpsertRule",
            C::DeleteRule { .. } => "DeleteRule",
            C::UpsertChannel(_) => "UpsertChannel",
            C::DeleteChannel { .. } => "DeleteChannel",
            C::SetChannelSecret { .. } => "SetChannelSecret",
            C::TestChannel { .. } => "TestChannel",
            C::SetQuietHours(_) => "SetQuietHours",
            C::AcknowledgeAlert { .. } => "AcknowledgeAlert",
            C::SnoozeAlert { .. } => "SnoozeAlert",
            C::UnsnoozeAlert { .. } => "UnsnoozeAlert",
            C::AcknowledgeAlerts { .. } => "AcknowledgeAlerts",
            C::SnoozeAlerts { .. } => "SnoozeAlerts",
            C::UnsnoozeAlerts { .. } => "UnsnoozeAlerts",
            C::AcknowledgeMatching { .. } => "AcknowledgeMatching",
            C::SnoozeMatching { .. } => "SnoozeMatching",
            C::UnsnoozeMatching { .. } => "UnsnoozeMatching",
        }
    }

    /// As the table, except that `UpsertChannel` is refined by the channel's
    /// kind (see [`ConsentPolicy::channel_class`]).
    fn consent_class(&self) -> ConsentClass {
        match self {
            uplink_proto::alerts::ConfigureCommand::UpsertChannel(config) => {
                ConsentPolicy::channel_class(&config.kind)
            }
            _ => ConsentPolicy::class_for(Self::PILLAR, self.command_name()),
        }
    }
}

impl ConsentClassified for uplink_proto::events::ConfigureCommand {
    const PILLAR: &'static str = uplink_proto::events::PILLAR;

    fn command_name(&self) -> &'static str {
        use uplink_proto::events::ConfigureCommand as C;
        match self {
            C::MarkRead { .. } => "MarkRead",
            C::MarkUnread { .. } => "MarkUnread",
            C::MarkAllRead { .. } => "MarkAllRead",
            C::SetSettings(_) => "SetSettings",
            C::SetWatchPaths(_) => "SetWatchPaths",
        }
    }
}

impl ConsentClassified for uplink_proto::reachability::ConfigureCommand {
    const PILLAR: &'static str = uplink_proto::reachability::PILLAR;

    /// The collectors' own name for the command, so the agent's table and the
    /// pillar's classifier cannot call the same command two different things.
    fn command_name(&self) -> &'static str {
        uplink_collectors::reachability::consent::command_name(self)
    }

    /// Classified by the pillar that enforces it - this pillar's gate runs in
    /// `ReachabilityBackend::handle`, so the table here must not be able to
    /// say something different (`reachability_classification_has_one_source`).
    fn consent_class(&self) -> ConsentClass {
        ConsentClass::of_reachability(self)
    }
}

impl ConsentClassified for uplink_proto::updates::ConfigureCommand {
    const PILLAR: &'static str = uplink_proto::updates::PILLAR;

    fn command_name(&self) -> &'static str {
        use uplink_proto::updates::ConfigureCommand as C;
        match self {
            C::CheckNow => "CheckNow",
            C::SetSettings(_) => "SetSettings",
            C::Install { .. } => "Install",
        }
    }
}

impl ConsentClassified for uplink_proto::actions::ConfigureCommand {
    const PILLAR: &'static str = uplink_proto::actions::PILLAR;

    fn command_name(&self) -> &'static str {
        use uplink_proto::actions::ConfigureCommand as C;
        match self {
            C::CancelJob { .. } => "CancelJob",
            C::CancelWatchedJob { .. } => "CancelWatchedJob",
        }
    }
}

impl ConsentClassified for uplink_proto::resources::ConfigureCommand {
    const PILLAR: &'static str = uplink_proto::resources::PILLAR;

    fn command_name(&self) -> &'static str {
        match self {
            Self::SetSettings(_) => "SetSettings",
        }
    }
}

impl ConsentClassified for uplink_proto::network::ConfigureCommand {
    const PILLAR: &'static str = uplink_proto::network::PILLAR;

    fn command_name(&self) -> &'static str {
        match self {
            Self::SetSettings(_) => "SetSettings",
        }
    }
}

impl ConsentClassified for uplink_proto::installs::ConfigureCommand {
    const PILLAR: &'static str = uplink_proto::installs::PILLAR;

    fn command_name(&self) -> &'static str {
        match self {
            Self::SetSettings(_) => "SetSettings",
            Self::Rescan => "Rescan",
        }
    }
}

/// A pillar command the generic `BackendService` adapter can put through
/// [`ConsentGate`]. A pillar registered through the adapter does not compile
/// without it.
pub trait CommandConsent {
    /// The class of a `Configure` command; `None` for any other.
    fn configure_class(&self) -> Option<ConsentClass>;
}

macro_rules! command_consent {
    ($($command:ident),+) => {$(
        impl CommandConsent for uplink_proto::$command::Command {
            fn configure_class(&self) -> Option<ConsentClass> {
                match self {
                    Self::Configure(command) => Some(command.consent_class()),
                    Self::Read(_) => None,
                }
            }
        }
    )+};
}

command_consent!(agent, resources, network, installs, reachability);

impl CommandConsent for uplink_proto::host_changes::Command {
    fn configure_class(&self) -> Option<ConsentClass> {
        match self {
            Self::Read(_) => None,
        }
    }
}

/// Re-checks a tier at the point of a privileged call (defence in depth
/// behind the dispatcher), from the peer's own credentials rather than the
/// injected [`Authorizer`].
///
/// Windows: [`WindowsAuthorizer::granted_tier`] must satisfy `required`, so
/// a non-interactive token the pipe DACL let through (`Read`) is refused
/// even if the dispatcher's authorizer were misconfigured. Linux: allowed
/// here, because the dispatcher already evaluated the tier's polkit action
/// for this request against the pinned (pid, start-time) subject, and asking
/// again would be a second interactive prompt.
pub struct TierGate;

impl TierGate {
    pub fn check(peer: &PeerCredentials, required: PermissionTier) -> AuthzDecision {
        match peer {
            PeerCredentials::Windows(peer) => {
                let granted = WindowsAuthorizer::granted_tier(peer);
                if granted.satisfies(required) {
                    AuthzDecision::Allow
                } else {
                    AuthzDecision::deny(format!(
                        "caller is authorised for {granted:?}, operation requires {required:?}"
                    ))
                }
            }
            PeerCredentials::Unix(_) => AuthzDecision::Allow,
        }
    }
}

/// Enforces [`ConsentClass`] for the calling peer, after the tier check has
/// already passed.
pub struct ConsentGate;

impl ConsentGate {
    pub fn check_command<C: ConsentClassified>(
        peer: &PeerCredentials,
        command: &C,
    ) -> AuthzDecision {
        Self::check(peer, command.consent_class())
    }

    /// Windows: [`ConsentClass::Privileged`] needs an elevated administrator
    /// (or SYSTEM) token, matching Linux's `auth_admin`;
    /// [`ConsentClass::Egress`] needs an interactive, elevated or SYSTEM token;
    /// [`ConsentClass::LocalSetting`] is allowed for any caller
    /// the tier check admitted.
    ///
    /// Linux: always allowed here - the dispatcher already required the
    /// polkit action for this command's class ([`polkit_action_for_class`]),
    /// evaluated per request against the pinned (pid, start-time) subject, so
    /// a second check would add nothing.
    ///
    /// The rule itself is `uplink_collectors::reachability::consent`'s; this
    /// only adapts its refusal to [`AuthzDecision`].
    pub fn check(peer: &PeerCredentials, class: ConsentClass) -> AuthzDecision {
        match uplink_collectors::reachability::consent::ConsentGate::check(Some(peer), class) {
            Ok(()) => AuthzDecision::Allow,
            Err(err) => AuthzDecision::Deny {
                reason: err.message,
            },
        }
    }

    /// [`Self::check`] for an events `SetSettings` change classified by
    /// [`ConsentPolicy::event_change_class`]. When silencing System file
    /// changed, or changing its exclusions or what they do, is the reason it
    /// needs elevation and no watched path changes, the refusal names that
    /// kind instead of the generic machine-wide wording.
    pub fn check_event_change(
        peer: &PeerCredentials,
        change: &crate::events::service::SettingsChange,
    ) -> AuthzDecision {
        Self::explain_event_refusal(
            change,
            Self::check(peer, ConsentPolicy::event_change_class(change)),
        )
    }

    /// [`Self::check`] for events `SetWatchPaths`, whose table row is
    /// [`ConsentClass::Privileged`] whatever it changes. `change` only picks
    /// the refusal wording, as in [`Self::check_event_change`].
    pub fn check_watch_paths(
        peer: &PeerCredentials,
        change: &crate::events::service::SettingsChange,
    ) -> AuthzDecision {
        let class = ConsentPolicy::class_for(uplink_proto::events::PILLAR, "SetWatchPaths");
        Self::explain_event_refusal(change, Self::check(peer, class))
    }

    fn explain_event_refusal(
        change: &crate::events::service::SettingsChange,
        decision: AuthzDecision,
    ) -> AuthzDecision {
        match decision {
            AuthzDecision::Deny { .. }
                if !ConsentPolicy::changes_watch_paths(change)
                    && ConsentPolicy::silences_system_files(change) =>
            {
                AuthzDecision::deny(NEEDS_ELEVATION_TO_SILENCE_SYSTEM_FILES)
            }
            AuthzDecision::Deny { .. }
                if !ConsentPolicy::changes_watch_paths(change)
                    && (ConsentPolicy::changes_system_file_exclusions(change)
                        || ConsentPolicy::switches_system_file_exclusions(change)) =>
            {
                AuthzDecision::deny(NEEDS_ELEVATION_TO_EXCLUDE_SYSTEM_FILES)
            }
            decision => decision,
        }
    }
}

pub use uplink_proto::events::{
    NEEDS_ELEVATION_TO_EXCLUDE_SYSTEM_FILES, NEEDS_ELEVATION_TO_SILENCE_SYSTEM_FILES,
};

/// polkit action guarding a tier when the command's class is not known: the
/// strictest action for that tier.
pub fn polkit_action_for(tier: PermissionTier) -> Option<&'static str> {
    polkit_action_for_class(tier, ConsentClass::Privileged)
}

/// polkit action guarding a command of `class` at `tier`, if any. Only
/// `Configure` depends on the class, and the match on it is exhaustive so a
/// new class needs an explicit decision here.
pub fn polkit_action_for_class(tier: PermissionTier, class: ConsentClass) -> Option<&'static str> {
    match (tier, class) {
        (PermissionTier::Read, _) => None,
        (PermissionTier::Configure, ConsentClass::LocalSetting | ConsentClass::Egress) => {
            Some(POLKIT_ACTION_CONFIGURE_EGRESS)
        }
        (PermissionTier::Configure, ConsentClass::Privileged) => Some(POLKIT_ACTION_CONFIGURE),
        (PermissionTier::Act, _) => Some(POLKIT_ACTION_ACT),
    }
}

/// polkit action guarding an `Act` command of `class`. Exhaustive, so a new
/// class needs an explicit decision here.
pub fn polkit_action_for_act(class: ActClass) -> &'static str {
    match class {
        ActClass::Inspect => POLKIT_ACTION_INSPECT,
        ActClass::Change => POLKIT_ACTION_ACT,
    }
}

/// polkit `CheckAuthorization` for a `unix-process` subject.
#[async_trait]
pub trait PolkitAuthority: Send + Sync + 'static {
    /// `Ok(true)` only if polkit explicitly authorised the subject. Errors
    /// are treated as denial by the caller.
    async fn check_authorization(
        &self,
        action_id: &str,
        subject: &UnixPeer,
    ) -> Result<bool, String>;
}

/// Supplementary group lookup.
pub trait GroupMembership: Send + Sync + 'static {
    fn is_member(&self, uid: u32, primary_gid: u32, group_gid: u32) -> bool;
}

/// Linux tier policy (see module docs).
pub struct LinuxAuthorizer {
    agent_uid: u32,
    socket_gid: Option<u32>,
    groups: Arc<dyn GroupMembership>,
    polkit: Arc<dyn PolkitAuthority>,
}

impl LinuxAuthorizer {
    pub fn new(
        agent_uid: u32,
        socket_gid: Option<u32>,
        groups: Arc<dyn GroupMembership>,
        polkit: Arc<dyn PolkitAuthority>,
    ) -> Self {
        Self {
            agent_uid,
            socket_gid,
            groups,
            polkit,
        }
    }

    fn admission(&self, peer: &UnixPeer) -> AuthzDecision {
        if peer.uid == 0 || peer.uid == self.agent_uid {
            return AuthzDecision::Allow;
        }
        match self.socket_gid {
            Some(gid) if peer.gid == gid || self.groups.is_member(peer.uid, peer.gid, gid) => {
                AuthzDecision::Allow
            }
            Some(_) => AuthzDecision::deny(format!(
                "uid {} is not a member of the agent socket group",
                peer.uid
            )),
            None => AuthzDecision::deny(format!(
                "uid {} is neither root nor the agent user and no socket group is configured",
                peer.uid
            )),
        }
    }

    /// Admission first, then `action` (if any) for the pinned subject.
    async fn check(&self, peer: &PeerCredentials, action: Option<&'static str>) -> AuthzDecision {
        let PeerCredentials::Unix(peer) = peer else {
            return AuthzDecision::deny("non-Unix peer credentials");
        };
        let admitted = self.admission(peer);
        if !admitted.is_allowed() {
            return admitted;
        }
        let Some(action) = action else {
            return AuthzDecision::Allow;
        };
        if peer.pid.is_none() || peer.process_start_time.is_none() {
            return AuthzDecision::deny("peer process cannot be identified for polkit");
        }
        match self.polkit.check_authorization(action, peer).await {
            Ok(true) => AuthzDecision::Allow,
            Ok(false) => AuthzDecision::deny(format!("polkit denied {action}")),
            Err(err) => AuthzDecision::deny(format!("polkit check for {action} failed: {err}")),
        }
    }
}

#[async_trait]
impl Authorizer for LinuxAuthorizer {
    async fn admit(&self, peer: &PeerCredentials) -> AuthzDecision {
        match peer {
            PeerCredentials::Unix(peer) => self.admission(peer),
            PeerCredentials::Windows(_) => AuthzDecision::deny("non-Unix peer credentials"),
        }
    }

    async fn authorize(&self, peer: &PeerCredentials, required: PermissionTier) -> AuthzDecision {
        self.check(peer, polkit_action_for(required)).await
    }

    async fn authorize_command(
        &self,
        peer: &PeerCredentials,
        required: PermissionTier,
        class: ConsentClass,
    ) -> AuthzDecision {
        self.check(peer, polkit_action_for_class(required, class))
            .await
    }

    async fn authorize_act(&self, peer: &PeerCredentials, class: ActClass) -> AuthzDecision {
        self.check(peer, Some(polkit_action_for_act(class))).await
    }
}

/// Fallback for platforms the agent does not support: refuses everything.
#[derive(Debug, Clone, Copy, Default)]
pub struct DenyAllAuthorizer;

#[async_trait]
impl Authorizer for DenyAllAuthorizer {
    async fn admit(&self, _peer: &PeerCredentials) -> AuthzDecision {
        AuthzDecision::deny("unsupported platform")
    }

    async fn authorize(&self, _peer: &PeerCredentials, _required: PermissionTier) -> AuthzDecision {
        AuthzDecision::deny("unsupported platform")
    }
}

/// The production authorizer for the current OS.
#[cfg(windows)]
pub fn platform_authorizer(_socket_group: Option<&str>) -> Arc<dyn Authorizer> {
    Arc::new(WindowsAuthorizer)
}

/// The production authorizer for the current OS.
#[cfg(target_os = "linux")]
pub fn platform_authorizer(socket_group: Option<&str>) -> Arc<dyn Authorizer> {
    use crate::polkit::{NssGroupMembership, ZbusPolkitAuthority};
    let socket_gid = socket_group.and_then(|name| {
        nix::unistd::Group::from_name(name)
            .ok()
            .flatten()
            .map(|g| g.gid.as_raw())
    });
    Arc::new(LinuxAuthorizer::new(
        nix::unistd::geteuid().as_raw(),
        socket_gid,
        Arc::new(NssGroupMembership),
        Arc::new(ZbusPolkitAuthority::default()),
    ))
}

/// The production authorizer for the current OS.
#[cfg(not(any(windows, target_os = "linux")))]
pub fn platform_authorizer(_socket_group: Option<&str>) -> Arc<dyn Authorizer> {
    Arc::new(DenyAllAuthorizer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn windows_peer(system: bool, admin: bool, interactive: bool) -> PeerCredentials {
        PeerCredentials::Windows(WindowsPeer {
            pid: 42,
            user_sid: "S-1-5-21-1-2-3-1001".into(),
            is_local_system: system,
            is_elevated_admin: admin,
            is_interactive: interactive,
        })
    }

    #[tokio::test]
    async fn windows_tiers_follow_group_membership() {
        let authz = WindowsAuthorizer;
        let user = windows_peer(false, false, true);
        let elevated = windows_peer(false, true, true);
        let system = windows_peer(true, false, false);
        let non_interactive = windows_peer(false, false, false);

        assert!(authz.admit(&user).await.is_allowed());
        assert!(authz
            .authorize(&user, PermissionTier::Configure)
            .await
            .is_allowed());
        assert!(!authz
            .authorize(&user, PermissionTier::Act)
            .await
            .is_allowed());
        assert!(authz
            .authorize(&elevated, PermissionTier::Act)
            .await
            .is_allowed());
        assert!(authz
            .authorize(&system, PermissionTier::Act)
            .await
            .is_allowed());
        assert!(authz
            .authorize(&non_interactive, PermissionTier::Read)
            .await
            .is_allowed());
        assert!(!authz
            .authorize(&non_interactive, PermissionTier::Configure)
            .await
            .is_allowed());
    }

    /// Every `Configure`-tier command carries an explicit consent decision
    /// (finding F4). Adding a variant is already a compile error in
    /// `command_name`; adding one here without a `ConsentPolicy::TABLE` row
    /// fails this test - and until it is classified it defaults to requiring
    /// consent, so a new *sending* command can never ship unprompted by
    /// accident.
    #[test]
    fn every_configure_command_is_classified() {
        use uplink_proto::agent as ag;
        use uplink_proto::alerts as a;
        use uplink_proto::events as ev;
        use uplink_proto::reachability as r;

        let agent_commands: Vec<(ag::ConfigureCommand, ConsentClass)> = vec![
            (
                ag::ConfigureCommand::SetLogLevel {
                    level: ag::LogLevel::Info,
                },
                ConsentClass::LocalSetting,
            ),
            (
                // Opening a listening socket in the privileged process is a
                // standing machine-wide change, so it keeps elevation.
                ag::ConfigureCommand::SetLocalApi(ag::LocalApiConfig::default()),
                ConsentClass::Privileged,
            ),
            (
                ag::ConfigureCommand::RotateLocalApiToken,
                ConsentClass::Privileged,
            ),
            (
                ag::ConfigureCommand::SetStorage(ag::StorageSettings::default()),
                ConsentClass::Privileged,
            ),
            (ag::ConfigureCommand::Restart, ConsentClass::LocalSetting),
            (
                ag::ConfigureCommand::SetGeoipDownload { enabled: true },
                ConsentClass::LocalSetting,
            ),
            (
                ag::ConfigureCommand::RefreshGeoip,
                ConsentClass::LocalSetting,
            ),
            (
                ag::ConfigureCommand::ReportConnectionLoss(ag::ConnectionLossReport {
                    lost_at_ms: 1,
                    restored_at_ms: 2,
                    reason: ag::ConnectionLossReason::Closed,
                }),
                ConsentClass::LocalSetting,
            ),
            (ag::ConfigureCommand::CompactStore, ConsentClass::Privileged),
            (
                ag::ConfigureCommand::SetProxy(ag::ProxyChange::default()),
                ConsentClass::Privileged,
            ),
            (ag::ConfigureCommand::TestProxy, ConsentClass::Privileged),
            (
                ag::ConfigureCommand::SetUpDiskHealth,
                ConsentClass::Privileged,
            ),
        ];

        let rule = a::Rule {
            id: "r".into(),
            name: "r".into(),
            enabled: true,
            severity: a::Severity::Info,
            kind: a::RuleKind::MetricThreshold {
                series: "s".into(),
                comparison: a::Comparison::Above,
                threshold: 1.0,
                hysteresis: 0.0,
                for_ms: 0,
            },
            channels: vec![],
            cooldown_secs: 0,
        };
        let toast_channel = a::ChannelConfig {
            id: "c".into(),
            name: "c".into(),
            enabled: true,
            kind: a::ChannelKind::DesktopToast,
        };
        let webhook_channel = a::ChannelConfig {
            kind: a::ChannelKind::Webhook,
            ..toast_channel.clone()
        };
        let alerts: Vec<(a::ConfigureCommand, ConsentClass)> = vec![
            (
                a::ConfigureCommand::UpsertRule(rule),
                ConsentClass::LocalSetting,
            ),
            (
                a::ConfigureCommand::DeleteRule {
                    rule_id: "r".into(),
                },
                ConsentClass::LocalSetting,
            ),
            (
                // Refined by kind: a desktop toast has no remote destination.
                a::ConfigureCommand::UpsertChannel(toast_channel),
                ConsentClass::LocalSetting,
            ),
            (
                a::ConfigureCommand::DeleteChannel {
                    channel_id: "c".into(),
                },
                ConsentClass::LocalSetting,
            ),
            (
                a::ConfigureCommand::SetChannelSecret {
                    channel_id: "c".into(),
                    secret: a::Secret("s".into()),
                },
                ConsentClass::Egress,
            ),
            (
                a::ConfigureCommand::TestChannel {
                    channel_id: "c".into(),
                },
                ConsentClass::Egress,
            ),
            (
                a::ConfigureCommand::SetQuietHours(a::QuietHours::default()),
                ConsentClass::LocalSetting,
            ),
            (
                a::ConfigureCommand::AcknowledgeAlert { alert_id: 1 },
                ConsentClass::LocalSetting,
            ),
            (
                a::ConfigureCommand::SnoozeAlert {
                    alert_id: 1,
                    until_unix_ms: 2,
                },
                ConsentClass::LocalSetting,
            ),
            (
                a::ConfigureCommand::UnsnoozeAlert { alert_id: 1 },
                ConsentClass::LocalSetting,
            ),
            (
                a::ConfigureCommand::AcknowledgeAlerts {
                    alert_ids: vec![1, 2],
                },
                ConsentClass::LocalSetting,
            ),
            (
                a::ConfigureCommand::SnoozeAlerts {
                    alert_ids: vec![1, 2],
                    until_unix_ms: 2,
                },
                ConsentClass::LocalSetting,
            ),
            (
                a::ConfigureCommand::UnsnoozeAlerts {
                    alert_ids: vec![1, 2],
                },
                ConsentClass::LocalSetting,
            ),
            (
                a::ConfigureCommand::AcknowledgeMatching {
                    filter: a::AlertFilter::default(),
                    range: uplink_proto::query::TimeRange::new(0, 1),
                },
                ConsentClass::LocalSetting,
            ),
            (
                a::ConfigureCommand::SnoozeMatching {
                    filter: a::AlertFilter::default(),
                    range: uplink_proto::query::TimeRange::new(0, 1),
                    until_unix_ms: 2,
                },
                ConsentClass::LocalSetting,
            ),
            (
                a::ConfigureCommand::UnsnoozeMatching {
                    filter: a::AlertFilter::default(),
                    range: uplink_proto::query::TimeRange::new(0, 1),
                },
                ConsentClass::LocalSetting,
            ),
        ];
        // ... but the same command is egress as soon as the channel can reach
        // a remote endpoint: the refinement must not be one-way.
        assert_eq!(
            a::ConfigureCommand::UpsertChannel(webhook_channel).consent_class(),
            ConsentClass::Egress
        );
        let reachability: Vec<(r::ConfigureCommand, ConsentClass)> = vec![
            (
                r::ConfigureCommand::UpsertTarget(r::Target::new("t1", "1.1.1.1")),
                ConsentClass::Egress,
            ),
            (
                r::ConfigureCommand::RemoveTarget {
                    target_id: "t1".into(),
                },
                ConsentClass::LocalSetting,
            ),
            (
                r::ConfigureCommand::RunNow {
                    target_id: "t1".into(),
                },
                ConsentClass::Egress,
            ),
        ];

        use uplink_proto::updates as u;
        let updates: Vec<(u::ConfigureCommand, ConsentClass)> = vec![
            (u::ConfigureCommand::CheckNow, ConsentClass::LocalSetting),
            (
                // Version-only request for the pinned, verified release.
                u::ConfigureCommand::Install {
                    version: "1.0.0".into(),
                },
                ConsentClass::LocalSetting,
            ),
            (
                u::ConfigureCommand::SetSettings(u::UpdateSettings {
                    auto_update: true,
                    ..u::UpdateSettings::default()
                }),
                ConsentClass::LocalSetting,
            ),
        ];
        assert_eq!(
            u::ConfigureCommand::SetSettings(u::UpdateSettings::default()).consent_class(),
            ConsentClass::LocalSetting,
            "settings with auto_update off stay unprompted"
        );

        let mut classified = 0;
        for (command, expected) in &updates {
            let name = command.command_name();
            assert!(
                ConsentPolicy::is_classified(u::PILLAR, name),
                "updates command '{name}' has no ConsentPolicy::TABLE row"
            );
            assert_eq!(command.consent_class(), *expected, "updates '{name}'");
            classified += 1;
        }
        for (command, expected) in &agent_commands {
            let name = command.command_name();
            assert!(
                ConsentPolicy::is_classified(ag::PILLAR, name),
                "agent command '{name}' has no ConsentPolicy::TABLE row"
            );
            assert_eq!(command.consent_class(), *expected, "agent '{name}'");
            classified += 1;
        }
        for (command, expected) in &alerts {
            let name = command.command_name();
            assert!(
                ConsentPolicy::is_classified(a::PILLAR, name),
                "alerts command '{name}' has no ConsentPolicy::TABLE row"
            );
            assert_eq!(command.consent_class(), *expected, "alerts '{name}'");
            classified += 1;
        }
        let events: Vec<(ev::ConfigureCommand, ConsentClass)> = vec![
            (
                ev::ConfigureCommand::MarkRead { ids: vec![1] },
                ConsentClass::LocalSetting,
            ),
            (
                ev::ConfigureCommand::MarkUnread { ids: vec![1] },
                ConsentClass::LocalSetting,
            ),
            (
                ev::ConfigureCommand::MarkAllRead { up_to_id: 1 },
                ConsentClass::LocalSetting,
            ),
            (
                // The service refuses paths and silencing System file
                // changed here, so the table row is the class of every
                // accepted request.
                ev::ConfigureCommand::SetSettings(ev::EventSettings::default()),
                ConsentClass::LocalSetting,
            ),
            (
                ev::ConfigureCommand::SetWatchPaths(ev::WatchGuard::default()),
                ConsentClass::Privileged,
            ),
        ];
        for (command, expected) in &events {
            let name = command.command_name();
            assert!(
                ConsentPolicy::is_classified(ev::PILLAR, name),
                "events command '{name}' has no ConsentPolicy::TABLE row"
            );
            assert_eq!(command.consent_class(), *expected, "events '{name}'");
            classified += 1;
        }
        for (command, expected) in &reachability {
            let name = command.command_name();
            assert!(
                ConsentPolicy::is_classified(r::PILLAR, name),
                "reachability command '{name}' has no ConsentPolicy::TABLE row"
            );
            assert_eq!(command.consent_class(), *expected, "reachability '{name}'");
            classified += 1;
        }
        use uplink_proto::actions as act;
        let actions: Vec<(act::ConfigureCommand, ConsentClass)> = vec![
            (
                act::ConfigureCommand::CancelJob {
                    id: act::JobId::generate(),
                },
                ConsentClass::LocalSetting,
            ),
            (
                act::ConfigureCommand::CancelWatchedJob {
                    token: act::WatchToken::generate(),
                },
                ConsentClass::LocalSetting,
            ),
        ];
        for (command, expected) in &actions {
            let name = command.command_name();
            assert!(
                ConsentPolicy::is_classified(act::PILLAR, name),
                "actions command '{name}' has no ConsentPolicy::TABLE row"
            );
            assert_eq!(command.consent_class(), *expected, "actions '{name}'");
            classified += 1;
        }
        use uplink_proto::{installs as ins, network as net, resources as res};
        let resources = res::ConfigureCommand::SetSettings(res::ResourceSettings::default());
        let network = net::ConfigureCommand::SetSettings(net::NetworkSettings::default());
        let installs = [
            ins::ConfigureCommand::SetSettings(ins::InstallsSettings::default()),
            ins::ConfigureCommand::Rescan,
        ];
        let backend_pillars = [
            (
                res::PILLAR,
                resources.command_name(),
                resources.consent_class(),
            ),
            (net::PILLAR, network.command_name(), network.consent_class()),
        ]
        .into_iter()
        .chain(
            installs
                .iter()
                .map(|c| (ins::PILLAR, c.command_name(), c.consent_class())),
        );
        for (pillar, name, class) in backend_pillars {
            assert!(
                ConsentPolicy::is_classified(pillar, name),
                "{pillar} command '{name}' has no ConsentPolicy::TABLE row"
            );
            assert_eq!(class, ConsentClass::LocalSetting, "{pillar} '{name}'");
            classified += 1;
        }
        assert_eq!(
            classified,
            ConsentPolicy::TABLE.len(),
            "the classification table has rows for commands this test does not cover"
        );
        assert_eq!(
            ConsentPolicy::class_for("alerts", "SomeNewSendingCommand"),
            ConsentClass::Privileged,
            "an unclassified command must fail closed"
        );
    }

    /// Linux picks the polkit action from the request body: these settings
    /// keep the administrator prompt, whatever the Windows class is.
    #[test]
    fn linux_still_asks_an_administrator_for_backend_pillar_settings() {
        use uplink_proto::{installs as ins, network as net, resources as res};
        let requests = [
            (
                res::PILLAR,
                FrameCodec::encode(&res::Command::Configure(
                    res::ConfigureCommand::SetSettings(Default::default()),
                )),
            ),
            (
                net::PILLAR,
                FrameCodec::encode(&net::Command::Configure(
                    net::ConfigureCommand::SetSettings(Default::default()),
                )),
            ),
            (
                ins::PILLAR,
                FrameCodec::encode(&ins::Command::Configure(ins::ConfigureCommand::Rescan)),
            ),
        ];
        for (pillar, body) in requests {
            assert_eq!(
                ConsentPolicy::request_class(pillar, &body.unwrap()),
                ConsentClass::Privileged,
                "{pillar}"
            );
        }
    }

    /// The reachability pillar enforces consent in its own backend, so the
    /// table here must agree with the classifier that actually runs there -
    /// otherwise this file could say "egress" while the pillar lets a
    /// sending command through unprompted.
    #[test]
    fn reachability_classification_has_one_source() {
        use uplink_collectors::reachability::consent::ConsentClass as Pillar;
        use uplink_proto::reachability as r;

        for command in [
            r::ConfigureCommand::UpsertTarget(r::Target::new("t1", "1.1.1.1")),
            r::ConfigureCommand::RemoveTarget {
                target_id: "t1".into(),
            },
            r::ConfigureCommand::RunNow {
                target_id: "t1".into(),
            },
        ] {
            let name = command.command_name();
            assert_eq!(
                ConsentPolicy::class_for(r::PILLAR, name),
                Pillar::of_reachability(&command),
                "the agent's table and the pillar's classifier disagree about '{name}'"
            );
            assert_eq!(command.consent_class(), Pillar::of_reachability(&command));
        }
    }

    /// ("narrow" scope) every egress-capable command is admitted
    /// for an interactive, unelevated Windows user - the agent acts on their
    /// behalf - while a non-interactive token is still refused.
    #[test]
    fn windows_egress_is_admitted_for_any_interactive_user() {
        use uplink_proto::alerts as a;
        use uplink_proto::reachability as r;

        let standard = windows_peer(false, false, true);
        let non_interactive = windows_peer(false, false, false);
        let elevated = windows_peer(false, true, true);
        let system = windows_peer(true, false, false);
        let webhook = a::ChannelConfig {
            id: "c".into(),
            name: "c".into(),
            enabled: true,
            kind: a::ChannelKind::Webhook,
        };

        let alerts = [
            a::ConfigureCommand::UpsertChannel(webhook),
            a::ConfigureCommand::SetChannelSecret {
                channel_id: "c".into(),
                secret: a::Secret("s".into()),
            },
            a::ConfigureCommand::TestChannel {
                channel_id: "c".into(),
            },
        ];
        for command in &alerts {
            assert_eq!(command.consent_class(), ConsentClass::Egress, "{command:?}");
            assert!(
                ConsentGate::check_command(&standard, command).is_allowed(),
                "an interactive user may make the agent send: {command:?}"
            );
            assert!(
                !ConsentGate::check_command(&non_interactive, command).is_allowed(),
                "a non-interactive token must not make the agent send: {command:?}"
            );
            assert!(ConsentGate::check_command(&elevated, command).is_allowed());
            assert!(ConsentGate::check_command(&system, command).is_allowed());
        }

        let reachability = [
            r::ConfigureCommand::UpsertTarget(r::Target::new("t1", "1.1.1.1")),
            r::ConfigureCommand::RunNow {
                target_id: "t1".into(),
            },
        ];
        for command in &reachability {
            assert_eq!(command.consent_class(), ConsentClass::Egress, "{command:?}");
            assert!(
                ConsentGate::check_command(&standard, command).is_allowed(),
                "an interactive user may make the agent probe: {command:?}"
            );
            assert!(
                !ConsentGate::check_command(&non_interactive, command).is_allowed(),
                "a non-interactive token must not make the agent probe: {command:?}"
            );
        }
    }

    #[test]
    fn windows_privileged_changes_keep_elevation() {
        use uplink_proto::alerts::{ConfigureCommand, QuietHours};

        let standard = windows_peer(false, false, true);
        let elevated = windows_peer(false, true, true);
        let system = windows_peer(true, false, false);
        let quiet_hours = ConfigureCommand::SetQuietHours(QuietHours::default());
        assert!(
            ConsentGate::check_command(&standard, &quiet_hours).is_allowed(),
            "ordinary settings changes stay unprompted"
        );

        // Enabling the local REST API opens a listening socket in
        // the LocalSystem agent, and rotating its token mints the only
        // credential guarding that socket, so both keep elevation on Windows
        // (`Privileged`) - while changing the log level stays
        // unprompted.
        use uplink_proto::agent::{
            ConfigureCommand as AgentCommand, LocalApiConfig, LogLevel as AgentLogLevel,
        };
        let enable_local_api = AgentCommand::SetLocalApi(LocalApiConfig {
            enabled: true,
            port: 9713,
        });
        assert!(
            !ConsentGate::check_command(&standard, &enable_local_api).is_allowed(),
            "an unelevated interactive user must not open a listening socket in the agent"
        );
        assert!(
            !ConsentGate::check_command(&standard, &AgentCommand::RotateLocalApiToken).is_allowed(),
            "an unelevated interactive user must not mint the local API credential"
        );
        assert!(ConsentGate::check_command(&elevated, &enable_local_api).is_allowed());
        assert!(ConsentGate::check_command(&system, &enable_local_api).is_allowed());
        assert!(
            ConsentGate::check_command(&elevated, &AgentCommand::RotateLocalApiToken).is_allowed()
        );
        let set_storage = AgentCommand::SetStorage(uplink_proto::agent::StorageSettings::default());
        assert!(
            !ConsentGate::check_command(&standard, &set_storage).is_allowed(),
            "an unelevated interactive user must not shorten every user's history"
        );
        assert!(ConsentGate::check_command(&elevated, &set_storage).is_allowed());
        assert!(ConsentGate::check_command(&system, &set_storage).is_allowed());
        // Unclassified commands land on `Privileged`, so an interactive user
        // is refused and an elevated one admitted.
        let unclassified = ConsentPolicy::class_for("agent", "SomeNewCommand");
        assert_eq!(unclassified, ConsentClass::Privileged);
        assert!(!ConsentGate::check(&standard, unclassified).is_allowed());
        assert!(ConsentGate::check(&elevated, unclassified).is_allowed());
        assert!(ConsentGate::check_command(
            &standard,
            &AgentCommand::SetLogLevel {
                level: AgentLogLevel::Debug
            }
        )
        .is_allowed());
        // The tier check still admits the same caller for Configure - consent
        // is a second, narrower gate, not a tier change.
        assert_eq!(
            WindowsAuthorizer::granted_tier(match &standard {
                PeerCredentials::Windows(peer) => peer,
                _ => unreachable!(),
            }),
            PermissionTier::Configure
        );
    }

    /// Pins every `Privileged` row, so lowering a class is a deliberate,
    /// reviewed edit here rather than a side effect of another table change.
    #[test]
    fn privileged_rows_are_exactly_the_standing_machine_wide_changes() {
        let privileged: Vec<(&str, &str)> = ConsentPolicy::TABLE
            .iter()
            .filter(|(_, _, class)| *class == ConsentClass::Privileged)
            .map(|(pillar, command, _)| (*pillar, *command))
            .collect();
        assert_eq!(
            privileged,
            [
                ("agent", "SetLocalApi"),
                ("agent", "RotateLocalApiToken"),
                ("agent", "SetStorage"),
                ("agent", "CompactStore"),
                ("agent", "SetProxy"),
                ("agent", "TestProxy"),
                ("agent", "SetUpDiskHealth"),
                ("events", "SetWatchPaths"),
            ]
        );
    }

    #[test]
    fn the_tier_gate_follows_the_windows_token_and_defers_to_polkit_on_linux() {
        let configure = PermissionTier::Configure;
        let act = PermissionTier::Act;
        assert!(TierGate::check(&windows_peer(true, false, false), configure).is_allowed());
        assert!(TierGate::check(&windows_peer(false, true, true), configure).is_allowed());
        assert!(
            TierGate::check(&windows_peer(false, false, true), configure).is_allowed(),
            "an unelevated interactive user holds Configure"
        );
        assert!(
            !TierGate::check(&windows_peer(false, false, false), configure).is_allowed(),
            "a non-interactive (Read) token must not pass"
        );
        assert!(!TierGate::check(&windows_peer(false, false, true), act).is_allowed());
        assert!(TierGate::check(&windows_peer(false, true, true), act).is_allowed());
        // Linux: the dispatcher's polkit check for the tier already ran.
        assert!(TierGate::check(&unix_peer(1000, 1000), configure).is_allowed());
    }

    #[test]
    fn enabling_auto_update_is_a_local_setting_on_windows() {
        use uplink_proto::updates::{ConfigureCommand, UpdateSettings};
        let standard = windows_peer(false, false, true);
        let elevated = windows_peer(false, true, true);
        let non_interactive = windows_peer(false, false, false);
        let enable = ConfigureCommand::SetSettings(UpdateSettings {
            auto_update: true,
            ..UpdateSettings::default()
        });
        assert!(
            ConsentGate::check_command(&standard, &enable).is_allowed(),
            "an unelevated interactive user may enable auto-update"
        );
        assert!(ConsentGate::check_command(&elevated, &enable).is_allowed());
        // The tier gate, not consent, still refuses a non-interactive token.
        assert!(!TierGate::check(&non_interactive, PermissionTier::Configure).is_allowed());
        assert!(ConsentGate::check_command(
            &standard,
            &ConfigureCommand::SetSettings(UpdateSettings::default())
        )
        .is_allowed());
        assert!(ConsentGate::check_command(&standard, &ConfigureCommand::CheckNow).is_allowed());
        assert!(
            ConsentGate::check_command(
                &standard,
                &ConfigureCommand::Install {
                    version: "1.0.0".into()
                }
            )
            .is_allowed(),
            "a manual install of the pinned release needs no elevation"
        );
    }

    #[test]
    fn geoip_downloads_are_a_local_setting_on_both_platforms() {
        use uplink_proto::agent::{Command, ConfigureCommand};
        use uplink_proto::envelope::Request;

        let standard = windows_peer(false, false, true);
        let elevated = windows_peer(false, true, true);
        let non_interactive = windows_peer(false, false, false);
        for command in [
            ConfigureCommand::SetGeoipDownload { enabled: false },
            ConfigureCommand::SetGeoipDownload { enabled: true },
            ConfigureCommand::RefreshGeoip,
        ] {
            assert_eq!(command.consent_class(), ConsentClass::LocalSetting);
            assert!(
                ConsentGate::check_command(&standard, &command).is_allowed(),
                "an unelevated interactive user may run {command:?}"
            );
            assert!(ConsentGate::check_command(&elevated, &command).is_allowed());
            let request = Request::from_command(&Command::Configure(command)).unwrap();
            let class = ConsentPolicy::request_class(&request.pillar, &request.body);
            assert_eq!(class, ConsentClass::LocalSetting);
            assert_eq!(
                polkit_action_for_class(PermissionTier::Configure, class),
                Some(POLKIT_ACTION_CONFIGURE_EGRESS)
            );
        }
        // The tier gate, not consent, still refuses a non-interactive token.
        assert!(!TierGate::check(&non_interactive, PermissionTier::Configure).is_allowed());
    }

    /// Paths, ignores, and turning System file changed off or lowering it
    /// need elevation on Windows; every other kind's switch and criticality,
    /// raising or re-enabling System file changed, the per-direction
    /// throughput thresholds and app exclusions do not.
    #[test]
    fn event_settings_class_guards_paths_and_the_system_file_signal() {
        use uplink_proto::events::{Criticality, EventKind, EventSettings, KindSetting};

        type Case<'a> = (&'a str, &'a dyn Fn(&mut EventSettings));
        let current = EventSettings::default();
        let class = |edit: &dyn Fn(&mut EventSettings)| {
            let mut requested = current.clone();
            edit(&mut requested);
            ConsentPolicy::event_settings_class(&current, &requested)
        };
        let privileged: [Case; 5] = [
            ("extra path added", &|s| {
                s.system_files.extra_paths.push(r"C:\Data".into())
            }),
            ("ignore path added", &|s| {
                s.system_files.ignore_paths.push(r"C:\Data".into())
            }),
            ("system files turned off", &|s| {
                s.kinds.insert(
                    EventKind::SystemFileChanged,
                    KindSetting::new(false, Criticality::Notify),
                );
            }),
            ("system files lowered to Log", &|s| {
                s.kinds.insert(
                    EventKind::SystemFileChanged,
                    KindSetting::new(true, Criticality::Log),
                );
            }),
            (
                "system files notification taken away (Notify to Event)",
                &|s| {
                    s.kinds.insert(
                        EventKind::SystemFileChanged,
                        KindSetting::new(true, Criticality::Event),
                    );
                },
            ),
        ];
        for (name, edit) in privileged {
            assert_eq!(class(edit), ConsentClass::Privileged, "{name}");
        }

        let local: [Case; 13] = [
            ("nothing changed", &|_| {}),
            ("kind turned off", &|s| {
                s.kinds.insert(
                    EventKind::InstallAdded,
                    KindSetting::new(false, Criticality::Notify),
                );
            }),
            ("criticality lowered to Log", &|s| {
                s.kinds.insert(
                    EventKind::InstallAdded,
                    KindSetting::new(true, Criticality::Log),
                );
            }),
            ("notification taken away (Notify to Event)", &|s| {
                s.kinds.insert(
                    EventKind::InstallAdded,
                    KindSetting::new(true, Criticality::Event),
                );
            }),
            ("criticality raised", &|s| {
                s.kinds.insert(
                    EventKind::InstallAdded,
                    KindSetting::new(true, Criticality::Alert),
                );
            }),
            ("system files raised", &|s| {
                s.kinds.insert(
                    EventKind::SystemFileChanged,
                    KindSetting::new(true, Criticality::Alert),
                );
            }),
            ("notification added (Event to Notify)", &|s| {
                s.kinds.insert(
                    EventKind::ReachabilityIncident,
                    KindSetting::new(true, Criticality::Notify),
                );
            }),
            ("threshold changed", &|s| {
                s.network_throughput.combined.threshold_mbps = 900;
            }),
            ("inbound threshold changed", &|s| {
                s.network_throughput.inbound.threshold_mbps = 900;
            }),
            ("outbound direction turned off", &|s| {
                s.network_throughput.outbound.enabled = false;
            }),
            ("map emptied to the same defaults", &|s| s.kinds.clear()),
            ("throughput app excluded", &|s| {
                *s = s.with_exclusion(
                    &EventKind::NetworkThroughput,
                    uplink_proto::events::EntityExclusion::new("app-1", "App", None),
                );
            }),
            ("first-seen system apps recorded", &|s| {
                s.network_first_seen.ignore_system_apps = false;
            }),
        ];
        for (name, edit) in local {
            assert_eq!(class(edit), ConsentClass::LocalSetting, "{name}");
        }
        let excluded = current.with_exclusion(
            &EventKind::NetworkThroughput,
            uplink_proto::events::EntityExclusion::new("app-1", "App", None),
        );
        assert_eq!(
            ConsentPolicy::event_settings_class(&excluded, &current),
            ConsentClass::LocalSetting,
            "throughput exclusion removed"
        );

        // Turning a kind back on from an off state is unelevated, System file
        // changed included, and taking a path or an ignore away still needs
        // elevation (it changes what SYSTEM watches or reports).
        let mut off = EventSettings::default();
        for kind in [EventKind::InstallAdded, EventKind::SystemFileChanged] {
            off.kinds
                .insert(kind, KindSetting::new(false, Criticality::Notify));
        }
        off.system_files.extra_paths.push(r"C:\Data".into());
        off.system_files.ignore_paths.push(r"C:\Data\cache".into());
        for kind in [EventKind::InstallAdded, EventKind::SystemFileChanged] {
            let mut back_on = off.clone();
            back_on
                .kinds
                .insert(kind.clone(), KindSetting::new(true, Criticality::Notify));
            assert_eq!(
                ConsentPolicy::event_settings_class(&off, &back_on),
                ConsentClass::LocalSetting,
                "{kind:?} turned back on"
            );
        }
        let mut path_removed = off.clone();
        path_removed.system_files.extra_paths.clear();
        assert_eq!(
            ConsentPolicy::event_settings_class(&off, &path_removed),
            ConsentClass::Privileged
        );
        let mut ignore_removed = off.clone();
        ignore_removed.system_files.ignore_paths.clear();
        assert_eq!(
            ConsentPolicy::event_settings_class(&off, &ignore_removed),
            ConsentClass::Privileged
        );

        // A kind missing from the request falls back to its default, so
        // dropping a raised kind from the map is a lowering: local for an
        // ordinary kind, elevated for System file changed.
        for (kind, expected) in [
            (EventKind::InstallAdded, ConsentClass::LocalSetting),
            (EventKind::SystemFileChanged, ConsentClass::Privileged),
        ] {
            let mut raised = EventSettings::default();
            raised
                .kinds
                .insert(kind.clone(), KindSetting::new(true, Criticality::Alert));
            let mut dropped = raised.clone();
            dropped.kinds.remove(&kind);
            assert_eq!(
                ConsentPolicy::event_settings_class(&raised, &dropped),
                expected,
                "{kind:?} dropped from the map"
            );
        }

        let standard = windows_peer(false, false, true);
        let elevated = windows_peer(false, true, true);
        assert!(!ConsentGate::check(&standard, ConsentClass::Privileged).is_allowed());
        assert!(ConsentGate::check(&elevated, ConsentClass::Privileged).is_allowed());
        assert!(
            ConsentGate::check(&unix_peer(1000, 1000), ConsentClass::Privileged).is_allowed(),
            "Linux applies its polkit gate in the dispatcher"
        );
    }

    /// The refusal names System file changed when silencing it is the only
    /// reason, so the caller can tell the user why; a path change keeps the
    /// generic wording.
    #[test]
    fn an_event_change_refusal_names_system_files_only_when_they_are_the_reason() {
        use crate::events::service::SettingsChange;
        use uplink_proto::events::{Criticality, EventKind, EventSettings, KindSetting};

        let current = EventSettings::default();
        let mut silenced = current.clone();
        silenced.kinds.insert(
            EventKind::SystemFileChanged,
            KindSetting::new(false, Criticality::Notify),
        );
        let mut silenced_and_widened = silenced.clone();
        silenced_and_widened
            .system_files
            .extra_paths
            .push(r"C:\Data".into());
        let mut ordinary_off = current.clone();
        ordinary_off.kinds.insert(
            EventKind::InstallAdded,
            KindSetting::new(false, Criticality::Notify),
        );

        let standard = windows_peer(false, false, true);
        let elevated = windows_peer(false, true, true);
        let reason = |requested: &EventSettings| match ConsentGate::check_event_change(
            &standard,
            &SettingsChange::between(&current, requested),
        ) {
            AuthzDecision::Deny { reason } => Some(reason),
            AuthzDecision::Allow => None,
        };

        assert_eq!(
            reason(&silenced).as_deref(),
            Some(NEEDS_ELEVATION_TO_SILENCE_SYSTEM_FILES)
        );
        assert!(NEEDS_ELEVATION_TO_SILENCE_SYSTEM_FILES.contains("System file changed"));
        let widened = reason(&silenced_and_widened).expect("a path change needs elevation");
        assert_ne!(widened, NEEDS_ELEVATION_TO_SILENCE_SYSTEM_FILES);
        assert_eq!(reason(&ordinary_off), None);
        for requested in [&silenced, &silenced_and_widened] {
            assert!(ConsentGate::check_event_change(
                &elevated,
                &SettingsChange::between(&current, requested)
            )
            .is_allowed());
        }

        // SetWatchPaths is Privileged whatever it carries, with the same
        // wording rule.
        let watch_reason = |requested: &EventSettings| match ConsentGate::check_watch_paths(
            &standard,
            &SettingsChange::between(&current, requested),
        ) {
            AuthzDecision::Deny { reason } => Some(reason),
            AuthzDecision::Allow => None,
        };
        assert_eq!(
            watch_reason(&silenced).as_deref(),
            Some(NEEDS_ELEVATION_TO_SILENCE_SYSTEM_FILES)
        );
        let widened = watch_reason(&silenced_and_widened).expect("needs elevation");
        assert_ne!(widened, NEEDS_ELEVATION_TO_SILENCE_SYSTEM_FILES);
        let unchanged = watch_reason(&current).expect("even an unchanged watch needs elevation");
        assert_ne!(unchanged, NEEDS_ELEVATION_TO_SILENCE_SYSTEM_FILES);
        for requested in [&current, &silenced, &silenced_and_widened] {
            assert!(ConsentGate::check_watch_paths(
                &elevated,
                &SettingsChange::between(&current, requested)
            )
            .is_allowed());
        }
    }

    /// Switching what exclusions do could silence the system file changes
    /// System file changed excludes, so it needs elevation while that kind
    /// has exclusions, and is an ordinary local setting otherwise.
    #[test]
    fn switching_the_excluded_mode_is_privileged_while_system_files_have_exclusions() {
        use crate::events::service::SettingsChange;
        use uplink_proto::events::{EntityExclusion, EventKind, EventSettings, ExcludedMode};

        let with_mode = |settings: &EventSettings, excluded_mode| EventSettings {
            excluded_mode,
            ..settings.clone()
        };
        let plain = EventSettings::default();
        let plain_ignore = with_mode(&plain, ExcludedMode::Ignore);
        let mut guarded = plain.clone();
        guarded.exclusions.insert(
            EventKind::SystemFileChanged,
            [EntityExclusion::new("file-1", "hosts", None)]
                .into_iter()
                .collect(),
        );
        let guarded_ignore = with_mode(&guarded, ExcludedMode::Ignore);

        for (current, requested) in [(&plain, &plain_ignore), (&plain_ignore, &plain)] {
            assert_eq!(
                ConsentPolicy::event_settings_class(current, requested),
                ConsentClass::LocalSetting
            );
        }
        for (current, requested) in [
            (&guarded, &guarded_ignore),
            (&guarded_ignore, &guarded),
            (&guarded, &plain_ignore),
            (&plain, &guarded_ignore),
        ] {
            let change = SettingsChange::between(current, requested);
            assert!(change.system_file_exclusions);
            assert_eq!(
                ConsentPolicy::event_change_class(&change),
                ConsentClass::Privileged,
                "{change}"
            );
        }
        assert_eq!(
            ConsentPolicy::event_settings_class(&guarded_ignore, &guarded_ignore),
            ConsentClass::LocalSetting,
            "holding system file exclusions without switching changes nothing"
        );

        let standard = windows_peer(false, false, true);
        let elevated = windows_peer(false, true, true);
        let switch = SettingsChange::between(&guarded, &guarded_ignore);
        assert!(!ConsentGate::check_event_change(&standard, &switch).is_allowed());
        assert!(ConsentGate::check_event_change(&elevated, &switch).is_allowed());
        assert!(!ConsentGate::check_watch_paths(&standard, &switch).is_allowed());
        assert!(ConsentGate::check_watch_paths(&elevated, &switch).is_allowed());
        let plain_switch = SettingsChange::between(&plain, &plain_ignore);
        assert!(ConsentGate::check_event_change(&standard, &plain_switch).is_allowed());
        match ConsentGate::check_event_change(&standard, &switch) {
            AuthzDecision::Deny { reason } => {
                assert_eq!(reason, NEEDS_ELEVATION_TO_EXCLUDE_SYSTEM_FILES)
            }
            AuthzDecision::Allow => panic!("a mode switch with system file exclusions"),
        }
    }

    /// Any change to the System file changed exclusion list can hide changes
    /// to watched system files, so adding, removing or editing an entry is
    /// privileged; changing another kind's exclusions is not.
    #[test]
    fn changing_system_file_exclusions_is_privileged_and_other_kinds_are_not() {
        use crate::events::service::SettingsChange;
        use uplink_proto::events::{EntityExclusion, EventKind, EventSettings};

        let kind = EventKind::SystemFileChanged;
        let hosts = EntityExclusion::new("file-hosts", "hosts", None).with_pattern("^/etc/hosts$");
        let current = EventSettings::default().with_exclusion(&kind, hosts.clone());
        let added = current.with_exclusion(
            &kind,
            EntityExclusion::new("file-passwd", "passwd", None).with_pattern("^/etc/passwd$"),
        );
        let removed = current.without_exclusion(&kind, "file-hosts");
        let mut edited = current.clone();
        edited
            .exclusions
            .get_mut(&kind)
            .expect("list")
            .set_pattern("file-hosts", Some("^/etc/hosts.*$".into()));
        let relabelled = current
            .without_exclusion(&kind, "file-hosts")
            .with_exclusion(
                &kind,
                EntityExclusion {
                    label: "Hosts file".into(),
                    ..hosts
                },
            );
        let other_kind = current.with_exclusion(
            &EventKind::InstallAdded,
            EntityExclusion::new("pkg", "Pkg", None),
        );

        let standard = windows_peer(false, false, true);
        let elevated = windows_peer(false, true, true);
        for (requested, counts) in [
            (&added, (1, 0, 0)),
            (&removed, (0, 1, 0)),
            (&edited, (0, 0, 1)),
        ] {
            let change = SettingsChange::between(&current, requested);
            assert_eq!(
                change.exclusions,
                [(kind.clone(), counts.0, counts.1, counts.2)],
                "{change}"
            );
            assert!(ConsentPolicy::changes_system_file_exclusions(&change));
            assert_eq!(
                ConsentPolicy::event_change_class(&change),
                ConsentClass::Privileged,
                "{change}"
            );
            match ConsentGate::check_event_change(&standard, &change) {
                AuthzDecision::Deny { reason } => {
                    assert_eq!(reason, NEEDS_ELEVATION_TO_EXCLUDE_SYSTEM_FILES, "{change}")
                }
                AuthzDecision::Allow => panic!("{change} needs elevation"),
            }
            assert!(ConsentGate::check_event_change(&elevated, &change).is_allowed());
            assert!(!ConsentGate::check_watch_paths(&standard, &change).is_allowed());
            assert!(ConsentGate::check_watch_paths(&elevated, &change).is_allowed());
        }

        for requested in [&relabelled, &other_kind, &current] {
            let change = SettingsChange::between(&current, requested);
            assert!(!ConsentPolicy::changes_system_file_exclusions(&change));
            assert_eq!(
                ConsentPolicy::event_change_class(&change),
                ConsentClass::LocalSetting,
                "{change}"
            );
            assert!(ConsentGate::check_event_change(&standard, &change).is_allowed());
        }
    }

    #[test]
    fn linux_consent_defers_to_polkit() {
        use uplink_proto::alerts::ConfigureCommand;

        // The dispatcher already required the class's polkit action for this
        // peer, so no second gate is applied.
        assert!(ConsentGate::check_command(
            &unix_peer(1000, 1000),
            &ConfigureCommand::TestChannel {
                channel_id: "c".into()
            }
        )
        .is_allowed());
    }

    struct MockGroups(Vec<(u32, u32)>);

    impl GroupMembership for MockGroups {
        fn is_member(&self, uid: u32, _primary_gid: u32, group_gid: u32) -> bool {
            self.0.contains(&(uid, group_gid))
        }
    }

    #[derive(Default)]
    struct MockPolkit {
        allowed: Vec<&'static str>,
        fail: bool,
        calls: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl PolkitAuthority for MockPolkit {
        async fn check_authorization(
            &self,
            action_id: &str,
            _subject: &UnixPeer,
        ) -> Result<bool, String> {
            self.calls.lock().unwrap().push(action_id.to_string());
            if self.fail {
                return Err("no system bus".into());
            }
            Ok(self.allowed.contains(&action_id))
        }
    }

    const AGENT_UID: u32 = 990;
    const SOCKET_GID: u32 = 990;

    fn unix_peer(uid: u32, gid: u32) -> PeerCredentials {
        PeerCredentials::Unix(UnixPeer {
            pid: Some(1234),
            uid,
            gid,
            process_start_time: Some(5678),
        })
    }

    fn linux(polkit: Arc<MockPolkit>) -> LinuxAuthorizer {
        LinuxAuthorizer::new(
            AGENT_UID,
            Some(SOCKET_GID),
            Arc::new(MockGroups(vec![(1000, SOCKET_GID)])),
            polkit,
        )
    }

    #[tokio::test]
    async fn linux_admission_requires_root_agent_user_or_socket_group() {
        let authz = linux(Arc::new(MockPolkit::default()));
        assert!(authz.admit(&unix_peer(0, 0)).await.is_allowed());
        assert!(authz.admit(&unix_peer(AGENT_UID, 5)).await.is_allowed());
        assert!(
            authz.admit(&unix_peer(1000, 1000)).await.is_allowed(),
            "supplementary member"
        );
        assert!(
            authz.admit(&unix_peer(1001, SOCKET_GID)).await.is_allowed(),
            "primary group"
        );
        assert!(!authz.admit(&unix_peer(1002, 1002)).await.is_allowed());
        assert!(!authz
            .authorize(&unix_peer(1002, 1002), PermissionTier::Read)
            .await
            .is_allowed());
    }

    #[tokio::test]
    async fn linux_read_needs_no_polkit_but_configure_and_act_use_separate_actions() {
        let polkit = Arc::new(MockPolkit {
            allowed: vec![POLKIT_ACTION_CONFIGURE],
            ..Default::default()
        });
        let authz = linux(Arc::clone(&polkit));
        let member = unix_peer(1000, 1000);

        assert!(authz
            .authorize(&member, PermissionTier::Read)
            .await
            .is_allowed());
        assert!(polkit.calls.lock().unwrap().is_empty());

        assert!(authz
            .authorize(&member, PermissionTier::Configure)
            .await
            .is_allowed());
        assert!(!authz
            .authorize(&member, PermissionTier::Act)
            .await
            .is_allowed());
        assert_eq!(
            *polkit.calls.lock().unwrap(),
            vec![
                POLKIT_ACTION_CONFIGURE.to_string(),
                POLKIT_ACTION_ACT.to_string()
            ]
        );
        assert!(!polkit
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|a| a == "dev.arcaneuplink.manage"));
    }

    #[tokio::test]
    async fn linux_polkit_errors_and_unidentifiable_processes_deny() {
        let authz = linux(Arc::new(MockPolkit {
            allowed: vec![POLKIT_ACTION_CONFIGURE, POLKIT_ACTION_ACT],
            fail: true,
            ..Default::default()
        }));
        assert!(!authz
            .authorize(&unix_peer(0, 0), PermissionTier::Configure)
            .await
            .is_allowed());

        let authz = linux(Arc::new(MockPolkit {
            allowed: vec![POLKIT_ACTION_CONFIGURE],
            ..Default::default()
        }));
        let no_start_time = PeerCredentials::Unix(UnixPeer {
            pid: Some(1),
            uid: 1000,
            gid: 1000,
            process_start_time: None,
        });
        assert!(!authz
            .authorize(&no_start_time, PermissionTier::Configure)
            .await
            .is_allowed());
    }

    #[tokio::test]
    async fn platform_mismatch_and_deny_all_refuse() {
        let authz = linux(Arc::new(MockPolkit::default()));
        assert!(!authz
            .admit(&windows_peer(true, true, true))
            .await
            .is_allowed());
        assert!(!WindowsAuthorizer.admit(&unix_peer(0, 0)).await.is_allowed());
        assert!(!DenyAllAuthorizer.admit(&unix_peer(0, 0)).await.is_allowed());
    }

    #[test]
    fn polkit_action_follows_the_consent_class_only_for_configure() {
        use ConsentClass::{Egress, LocalSetting, Privileged};
        for class in [LocalSetting, Egress, Privileged] {
            assert_eq!(polkit_action_for_class(PermissionTier::Read, class), None);
            assert_eq!(
                polkit_action_for_class(PermissionTier::Act, class),
                Some(POLKIT_ACTION_ACT)
            );
        }
        assert_eq!(
            polkit_action_for_class(PermissionTier::Configure, LocalSetting),
            Some(POLKIT_ACTION_CONFIGURE_EGRESS)
        );
        assert_eq!(
            polkit_action_for_class(PermissionTier::Configure, Egress),
            Some(POLKIT_ACTION_CONFIGURE_EGRESS)
        );
        assert_eq!(
            polkit_action_for_class(PermissionTier::Configure, Privileged),
            Some(POLKIT_ACTION_CONFIGURE),
            "Privileged keeps the auth_admin action"
        );
        assert_eq!(
            polkit_action_for(PermissionTier::Configure),
            Some(POLKIT_ACTION_CONFIGURE),
            "a command of unknown class gets the strictest action"
        );
        assert_ne!(POLKIT_ACTION_CONFIGURE_EGRESS, POLKIT_ACTION_CONFIGURE);
    }

    #[test]
    fn act_classes_map_to_separate_polkit_actions() {
        assert_eq!(
            polkit_action_for_act(ActClass::Inspect),
            POLKIT_ACTION_INSPECT
        );
        assert_eq!(polkit_action_for_act(ActClass::Change), POLKIT_ACTION_ACT);
        assert_ne!(POLKIT_ACTION_INSPECT, POLKIT_ACTION_ACT);
    }

    #[tokio::test]
    async fn linux_act_uses_the_class_action_and_windows_needs_elevation() {
        let polkit = Arc::new(MockPolkit {
            allowed: vec![POLKIT_ACTION_INSPECT],
            ..Default::default()
        });
        let authz = linux(Arc::clone(&polkit));
        let member = unix_peer(1000, 1000);
        assert!(authz
            .authorize_act(&member, ActClass::Inspect)
            .await
            .is_allowed());
        assert!(!authz
            .authorize_act(&member, ActClass::Change)
            .await
            .is_allowed());
        assert_eq!(
            *polkit.calls.lock().unwrap(),
            vec![
                POLKIT_ACTION_INSPECT.to_string(),
                POLKIT_ACTION_ACT.to_string()
            ]
        );

        for class in [ActClass::Inspect, ActClass::Change] {
            assert!(!WindowsAuthorizer
                .authorize_act(&windows_peer(false, false, true), class)
                .await
                .is_allowed());
            assert!(WindowsAuthorizer
                .authorize_act(&windows_peer(false, true, true), class)
                .await
                .is_allowed());
            assert!(WindowsAuthorizer
                .authorize_act(&windows_peer(true, false, false), class)
                .await
                .is_allowed());
        }
    }

    #[test]
    fn act_class_of_a_request_fails_closed_to_change() {
        use uplink_proto::actions as act;
        let encode = |command: &act::Command| FrameCodec::encode(command).unwrap();
        let measure = act::Command::Act(act::ActRequest::direct(act::ActCommand::MeasureTree(
            act::MeasureTree {
                path: "/home".into(),
                depth: 1,
                top_files: 0,
            },
        )));
        let delete = act::Command::Act(act::ActRequest::direct(act::ActCommand::DeletePaths(
            act::DeletePaths {
                paths: vec!["/tmp/a".into()],
                acknowledge_warning: false,
            },
        )));
        assert_eq!(
            ActClassifier::request_class(act::PILLAR, &encode(&measure)),
            ActClass::Inspect
        );
        assert_eq!(
            ActClassifier::request_class(act::PILLAR, &encode(&delete)),
            ActClass::Change
        );
        assert_eq!(
            ActClassifier::request_class(act::PILLAR, &[0xC1]),
            ActClass::Change
        );
        assert_eq!(
            ActClassifier::request_class("agent", &encode(&measure)),
            ActClass::Change
        );
    }

    /// A socket-group member in an active session holds the
    /// `allow_active=yes` action but cannot pass `auth_admin`.
    #[tokio::test]
    async fn linux_member_runs_local_and_egress_commands_but_privileged_needs_auth_admin() {
        let polkit = Arc::new(MockPolkit {
            allowed: vec![POLKIT_ACTION_CONFIGURE_EGRESS],
            ..Default::default()
        });
        let authz = linux(Arc::clone(&polkit));
        let member = unix_peer(1000, 1000);
        let configure = PermissionTier::Configure;

        assert!(authz
            .authorize_command(&member, configure, ConsentClass::Egress)
            .await
            .is_allowed());
        assert!(authz
            .authorize_command(&member, configure, ConsentClass::LocalSetting)
            .await
            .is_allowed());
        assert_eq!(
            authz
                .authorize_command(&member, configure, ConsentClass::Privileged)
                .await,
            AuthzDecision::deny(format!("polkit denied {POLKIT_ACTION_CONFIGURE}"))
        );
        assert!(
            !authz.authorize(&member, configure).await.is_allowed(),
            "the class-less path stays on auth_admin"
        );
        assert_eq!(
            *polkit.calls.lock().unwrap(),
            vec![
                POLKIT_ACTION_CONFIGURE_EGRESS.to_string(),
                POLKIT_ACTION_CONFIGURE_EGRESS.to_string(),
                POLKIT_ACTION_CONFIGURE.to_string(),
                POLKIT_ACTION_CONFIGURE.to_string(),
            ]
        );

        // Act ignores the class.
        assert!(!authz
            .authorize_command(&member, PermissionTier::Act, ConsentClass::LocalSetting)
            .await
            .is_allowed());
        assert_eq!(
            polkit.calls.lock().unwrap().last().map(String::as_str),
            Some(POLKIT_ACTION_ACT)
        );
    }

    #[tokio::test]
    async fn linux_egress_action_still_needs_admission_and_an_identifiable_process() {
        let polkit = Arc::new(MockPolkit {
            allowed: vec![POLKIT_ACTION_CONFIGURE_EGRESS],
            ..Default::default()
        });
        let authz = linux(Arc::clone(&polkit));
        assert!(!authz
            .authorize_command(
                &unix_peer(1002, 1002),
                PermissionTier::Configure,
                ConsentClass::Egress
            )
            .await
            .is_allowed());
        let no_start_time = PeerCredentials::Unix(UnixPeer {
            pid: Some(1),
            uid: 1000,
            gid: 1000,
            process_start_time: None,
        });
        assert!(!authz
            .authorize_command(
                &no_start_time,
                PermissionTier::Configure,
                ConsentClass::LocalSetting
            )
            .await
            .is_allowed());
        assert!(
            polkit.calls.lock().unwrap().is_empty(),
            "refused before polkit is asked"
        );

        let failing = linux(Arc::new(MockPolkit {
            allowed: vec![POLKIT_ACTION_CONFIGURE_EGRESS],
            fail: true,
            ..Default::default()
        }));
        assert!(!failing
            .authorize_command(
                &unix_peer(1000, 1000),
                PermissionTier::Configure,
                ConsentClass::Egress
            )
            .await
            .is_allowed());
    }

    #[tokio::test]
    async fn windows_tier_check_ignores_the_class() {
        let interactive = windows_peer(false, false, true);
        let non_interactive = windows_peer(false, false, false);
        for class in [
            ConsentClass::LocalSetting,
            ConsentClass::Egress,
            ConsentClass::Privileged,
        ] {
            for peer in [&interactive, &non_interactive] {
                assert_eq!(
                    WindowsAuthorizer
                        .authorize_command(peer, PermissionTier::Configure, class)
                        .await,
                    WindowsAuthorizer
                        .authorize(peer, PermissionTier::Configure)
                        .await,
                    "{class:?}"
                );
            }
        }
    }

    #[test]
    fn request_class_matches_the_pillars_own_classification() {
        use uplink_proto::envelope::Request;
        use uplink_proto::pillar::PillarCommand;
        use uplink_proto::updates as u;
        use uplink_proto::{agent as ag, alerts as a, events as ev, reachability as r};

        fn class_of<C: PillarCommand>(command: &C) -> ConsentClass {
            let request = Request::from_command(command).unwrap();
            ConsentPolicy::request_class(&request.pillar, &request.body)
        }

        assert_eq!(
            class_of(&r::Command::Configure(r::ConfigureCommand::UpsertTarget(
                r::Target::new("t1", "1.1.1.1")
            ))),
            ConsentClass::Egress
        );
        assert_eq!(
            class_of(&r::Command::Configure(r::ConfigureCommand::RunNow {
                target_id: "t1".into()
            })),
            ConsentClass::Egress
        );
        assert_eq!(
            class_of(&r::Command::Configure(r::ConfigureCommand::RemoveTarget {
                target_id: "t1".into()
            })),
            ConsentClass::LocalSetting
        );
        assert_eq!(
            class_of(&a::Command::Configure(
                a::ConfigureCommand::SetChannelSecret {
                    channel_id: "c".into(),
                    secret: a::Secret("s".into()),
                }
            )),
            ConsentClass::Egress
        );
        assert_eq!(
            class_of(&a::Command::Configure(a::ConfigureCommand::TestChannel {
                channel_id: "c".into(),
            })),
            ConsentClass::Egress
        );
        assert_eq!(
            class_of(&ag::Command::Configure(ag::ConfigureCommand::SetLogLevel {
                level: ag::LogLevel::Info,
            })),
            ConsentClass::LocalSetting
        );
        assert_eq!(
            class_of(&u::Command::Configure(u::ConfigureCommand::CheckNow)),
            ConsentClass::LocalSetting
        );
        assert_eq!(
            class_of(&ev::Command::Configure(ev::ConfigureCommand::MarkAllRead {
                up_to_id: 1
            })),
            ConsentClass::LocalSetting
        );
        assert_eq!(
            class_of(&u::Command::Configure(u::ConfigureCommand::SetSettings(
                u::UpdateSettings {
                    auto_update: true,
                    ..u::UpdateSettings::default()
                },
            ))),
            ConsentClass::LocalSetting
        );
        // Linux parity: event types use the no-prompt action, the
        // system-file watch keeps auth_admin.
        let mut quieter = ev::EventSettings::default();
        quieter.kinds.insert(
            ev::EventKind::InstallAdded,
            ev::KindSetting::new(false, ev::Criticality::Log),
        );
        assert_eq!(
            class_of(&ev::Command::Configure(ev::ConfigureCommand::SetSettings(
                quieter
            ))),
            ConsentClass::LocalSetting
        );
        assert_eq!(
            polkit_action_for_class(
                PermissionTier::Configure,
                class_of(&ev::Command::Configure(ev::ConfigureCommand::SetSettings(
                    ev::EventSettings::default()
                )))
            ),
            Some(POLKIT_ACTION_CONFIGURE_EGRESS)
        );

        // Privileged commands keep the auth_admin action.
        for privileged in [
            class_of(&ag::Command::Configure(ag::ConfigureCommand::SetLocalApi(
                ag::LocalApiConfig::default(),
            ))),
            class_of(&ag::Command::Configure(
                ag::ConfigureCommand::RotateLocalApiToken,
            )),
            class_of(&ag::Command::Configure(ag::ConfigureCommand::SetStorage(
                ag::StorageSettings::default(),
            ))),
            class_of(&ag::Command::Configure(ag::ConfigureCommand::SetProxy(
                ag::ProxyChange::default(),
            ))),
            class_of(&ag::Command::Configure(ag::ConfigureCommand::TestProxy)),
            class_of(&ag::Command::Configure(
                ag::ConfigureCommand::SetUpDiskHealth,
            )),
            class_of(&ev::Command::Configure(
                ev::ConfigureCommand::SetWatchPaths(ev::WatchGuard::default()),
            )),
            class_of(&ev::Command::Configure(
                ev::ConfigureCommand::SetWatchPaths(ev::WatchGuard {
                    system_files: Some(ev::SystemFileWatch {
                        extra_paths: vec!["/srv".into()],
                        ignore_paths: Vec::new(),
                    }),
                    system_file_changed: None,
                    excluded_mode: None,
                    system_file_exclusions: None,
                }),
            )),
            class_of(&ev::Command::Configure(
                ev::ConfigureCommand::SetWatchPaths(ev::WatchGuard {
                    excluded_mode: Some(ev::ExcludedMode::Log),
                    ..ev::WatchGuard::default()
                }),
            )),
            class_of(&ev::Command::Configure(
                ev::ConfigureCommand::SetWatchPaths(ev::WatchGuard {
                    system_file_exclusions: Some(ev::ExclusionList::default()),
                    ..ev::WatchGuard::default()
                }),
            )),
        ] {
            assert_eq!(privileged, ConsentClass::Privileged);
        }

        // Fail closed: Read commands, pillars with no classified commands,
        // and bodies that are not the named pillar's command.
        assert_eq!(
            class_of(&ag::Command::Read(ag::ReadCommand::Status)),
            ConsentClass::Privileged
        );
        let egress = Request::from_command(&r::Command::Configure(
            r::ConfigureCommand::UpsertTarget(r::Target::new("t1", "1.1.1.1")),
        ))
        .unwrap();
        for pillar in ["network", "resources", "installs", "unknown"] {
            assert_eq!(
                ConsentPolicy::request_class(pillar, &egress.body),
                ConsentClass::Privileged,
                "{pillar}"
            );
        }
        assert_eq!(
            ConsentPolicy::request_class(r::PILLAR, b"\xc1 not msgpack"),
            ConsentClass::Privileged
        );
        assert_eq!(
            ConsentPolicy::request_class(r::PILLAR, &[]),
            ConsentClass::Privileged
        );
    }
}
