//! `agent` pillar: agent status, collector health and agent-level settings.
//! Also the reference example for how every other pillar module is shaped.

use serde::{Deserialize, Serialize};
use uplink_core::collector::{CollectorHealth, PrivilegeMode};
use uplink_core::tier::PermissionTier;

use crate::alerts::Secret;
use crate::error::{ErrorCode, RemoteError};
use crate::network::GeoIpStatus;
use crate::pillar::{PillarCommand, PillarTopic};

pub const PILLAR: &str = "agent";

/// Smallest accepted status push interval; lower requests are clamped.
pub const MIN_STATUS_INTERVAL_MS: u32 = 250;

/// Default port for the optional local REST API. Registered nowhere - the
/// API is loopback-only and off by default.
pub const DEFAULT_LOCAL_API_PORT: u16 = 9713;

/// All agent commands, namespaced by permission tier. There is deliberately
/// no `Act` namespace: no enforcement commands exist yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Command {
    Read(ReadCommand),
    Configure(ConfigureCommand),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReadCommand {
    /// Agent status including every registered collector's health.
    Status,
    /// Local REST API configuration and state. Never carries the token - see
    /// [`LocalApiView::token_set`].
    LocalApi,
    /// The persisted history retention windows and database size cap.
    Storage,
    /// The GeoIP download setting and database state ([`Response::Geoip`]).
    Geoip,
    /// The database compaction state ([`Response::Compaction`]).
    Compaction,
    /// The proxy setting and the proxy in use ([`Response::Proxy`]). Never
    /// carries the user name or password.
    Proxy,
    /// What disk health is missing and how its setup stands
    /// ([`Response::DiskHealthSetup`]). Linux only.
    DiskHealthSetup,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConfigureCommand {
    /// Change the agent's runtime log verbosity.
    SetLogLevel { level: LogLevel },
    /// Enable/disable the local REST API or change its port. Enabling it
    /// opens a listening socket in the privileged agent, so it is consent-
    /// gated on Windows (see `uplink_agent::authz::ConsentPolicy`).
    SetLocalApi(LocalApiConfig),
    /// Mints a fresh local API token and returns it exactly once
    /// ([`Response::LocalApiToken`]); any previous token stops working.
    RotateLocalApiToken,
    /// Replaces the history retention windows and database size cap. A
    /// shorter window deletes every user's history, so it is `Privileged`.
    /// Out-of-range or mis-ordered values are refused, never clamped.
    SetStorage(StorageSettings),
    /// Replies [`Response::Ack`], then stops the agent in an orderly way with
    /// a restart exit status so its service manager starts it again. The
    /// connection drops shortly after the reply.
    Restart,
    /// Turns the unattended GeoIP database downloads (at startup and once a
    /// database is a month old) on or off, persisted across restarts.
    /// Turning them on checks the databases at once. Replies
    /// [`Response::Geoip`].
    SetGeoipDownload { enabled: bool },
    /// Downloads the GeoIP databases now, whatever the download setting; a
    /// database installed in the last few minutes is kept. Replies
    /// [`Response::Geoip`] at once with [`GeoIpStatus::Updating`]; the
    /// outcome arrives through the `network` pillar's capabilities
    /// (`NetworkCapabilities::geoip`).
    RefreshGeoip,
    /// The app reports a connection to the agent that it lost and regained,
    /// so the agent can record an outage it could not observe itself.
    /// Replies [`Response::Ack`].
    ReportConnectionLoss(ConnectionLossReport),
    /// Rewrites the database file to drop its free space and, for a database
    /// created before cleanup could return free space, lets the cleanup do so
    /// from then on. Replies [`Response::Compaction`] at once with the
    /// compaction running; its progress and outcome are read with
    /// [`ReadCommand::Compaction`]. While one runs, another request replies
    /// with the running one.
    CompactStore,
    /// Replaces the proxy the service uses for its HTTP requests, from the
    /// next request on. Replies [`Response::Proxy`].
    SetProxy(ProxyChange),
    /// Requests the fixed update address with the saved proxy setting.
    /// Replies [`Response::ProxyTest`], or `ResourceExhausted` when the last
    /// test was only seconds ago.
    TestProxy,
    /// Installs `smartctl` and turns the disk health helper on, whichever is
    /// missing. Carries nothing on purpose: the root helper that does it takes
    /// no input. Replies [`Response::DiskHealthSetup`] at once; progress and
    /// outcome are read with [`ReadCommand::DiskHealthSetup`]. Starts nothing
    /// while a setup runs, when nothing is missing or when
    /// [`DiskHealthSetupView::blocked`] is set.
    SetUpDiskHealth,
}

/// An app's account of one lost connection to the agent. Carries no free text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionLossReport {
    /// Unix milliseconds the connection was lost.
    pub lost_at_ms: i64,
    /// Unix milliseconds it was restored.
    pub restored_at_ms: i64,
    pub reason: ConnectionLossReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectionLossReason {
    Closed,
    HandshakeFailed,
    Timeout,
    AccessDenied,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Response {
    Status(AgentStatus),
    Ack,
    LocalApi(LocalApiView),
    /// The only message that ever carries the local API token, returned once
    /// at generation. No read command can ask for it back.
    LocalApiToken(LocalApiToken),
    Storage(StorageSettings),
    Geoip(GeoIpView),
    Compaction(CompactionView),
    Proxy(ProxyView),
    ProxyTest(ProxyTest),
    DiskHealthSetup(DiskHealthSetupView),
}

/// What disk health is missing on this machine and how its setup stands.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DiskHealthSetupView {
    /// `smartctl` is missing: the setup installs the package `smartmontools`,
    /// which starts its own service `smartd`.
    pub install_tool: bool,
    /// The helper is stopped or disabled: the setup turns it on.
    pub repair_helper: bool,
    /// Why the setup cannot do that now; `None` when it can and when nothing
    /// is missing.
    pub blocked: Option<DiskHealthSetupBlock>,
    /// What an administrator can run for the same result, one command each.
    /// Empty when nothing is missing or no command is known.
    pub commands: Vec<String>,
    pub running: bool,
    /// How the latest setup ended. A failure is kept only while something is
    /// missing.
    pub last: Option<DiskHealthSetupOutcome>,
}

/// Why the disk health setup cannot run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiskHealthSetupBlock {
    /// An administrator masked the helper or the setup. That is never undone.
    HelperMasked,
    /// The system image is read-only, e.g. Fedora Silverblue.
    ImageBased,
    /// No package manager the setup knows.
    UnknownDistribution,
    /// An app update uses the package manager.
    UpdateRunning,
    /// The agent is not the installed service, or its units are not there.
    /// Also stands for reasons this build does not know.
    #[serde(other)]
    NotInstalled,
}

/// How a disk health setup ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiskHealthSetupOutcome {
    Done,
    /// The system refused to let the service start the setup.
    NotAllowed,
    /// Another program kept the package manager busy.
    PackageManagerBusy,
    /// No network, or no reachable package source offers the package.
    DownloadFailed,
    /// Installing would have removed or changed other packages.
    WouldChangeOthers,
    /// The system's programs cannot be written.
    ReadOnlySystem,
    /// See `journalctl -u arcane-uplink-disk-setup`. Also stands for outcomes
    /// this build does not know.
    #[serde(other)]
    Failed,
}

/// Database compaction: the one running, the last outcome and whether the
/// cleanup already returns free space to the disk.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CompactionView {
    /// Database file size; `None` when it could not be read.
    pub file_bytes: Option<u64>,
    /// Whether the history cleanup returns the space it frees to the disk. A
    /// database created before it could only does so once compacted.
    pub reclaims_free_space: bool,
    /// Set while a compaction runs.
    pub running: Option<CompactionProgress>,
    /// The latest compaction or skipped compaction since the service started,
    /// including the automatic one at start.
    pub last: Option<CompactionRun>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionProgress {
    pub phase: CompactionPhase,
    /// Unix milliseconds the compaction was requested.
    pub started_at_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompactionPhase {
    /// Queued behind the database writes ahead of it.
    Waiting,
    /// Measuring the file and the free disk space.
    Checking,
    /// Rewriting the database; new readings wait until it ends.
    Compacting,
    /// Writing the rewritten database back into its file.
    Finishing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionRun {
    pub trigger: CompactionTrigger,
    /// Unix milliseconds it ended.
    pub finished_at_ms: i64,
    pub outcome: CompactionOutcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompactionTrigger {
    /// The automatic conversion when the service starts.
    Startup,
    /// [`ConfigureCommand::CompactStore`].
    Request,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompactionOutcome {
    Compacted {
        bytes_before: u64,
        bytes_after: u64,
        took_ms: u64,
    },
    /// Over the size the service compacts by itself at start.
    TooLarge { file_bytes: u64, limit_bytes: u64 },
    /// Not enough free disk space; `available_bytes` is `None` when it could
    /// not be read.
    LowDisk {
        needed_bytes: u64,
        available_bytes: Option<u64>,
    },
    /// The database is unchanged; `message` is for the log.
    Failed { message: String },
}

pub const DETAILED_HISTORY_HOURS: std::ops::RangeInclusive<u32> = 1..=168;
pub const MINUTE_HISTORY_DAYS: std::ops::RangeInclusive<u32> = 1..=365;
pub const HOURLY_HISTORY_DAYS: std::ops::RangeInclusive<u32> = 30..=1825;
pub const EVENT_LOG_DAYS: std::ops::RangeInclusive<u32> = 7..=365;
pub const PATH_HISTORY_DAYS: std::ops::RangeInclusive<u32> = 7..=365;
pub const PROBE_DETAIL_DAYS: std::ops::RangeInclusive<u32> = 1..=365;
pub const NETWORK_HISTORY_DAYS: std::ops::RangeInclusive<u32> = 1..=90;
pub const MAX_DATABASE_GB: std::ops::RangeInclusive<u32> = 1..=64;

/// How long history is kept and how large the database may grow. Applied by
/// the agent's retention job on its next pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageSettings {
    /// Raw (per-sample) history, in hours.
    pub detailed_history_hours: u32,
    /// One-minute rollups, in days.
    pub minute_history_days: u32,
    /// One-hour rollups, in days.
    pub hourly_history_days: u32,
    /// Event log age limit, in days.
    pub event_log_days: u32,
    /// Route change history age limit, in days.
    pub path_history_days: u32,
    /// Reachability probe run and hop detail age limit, in days.
    pub probe_detail_days: u32,
    /// Database size cap, in GiB.
    pub max_database_gb: u32,
    /// Network connection history age limit, in days.
    pub network_history_days: u32,
}

impl Default for StorageSettings {
    fn default() -> Self {
        Self {
            detailed_history_hours: 24,
            minute_history_days: 14,
            hourly_history_days: 365,
            event_log_days: 90,
            path_history_days: 90,
            probe_detail_days: 30,
            max_database_gb: 4,
            network_history_days: 14,
        }
    }
}

impl StorageSettings {
    /// Refuses out-of-range values and a detailed window longer than the
    /// minute window, or a minute window longer than the hourly one.
    pub fn validate(&self) -> Result<(), RemoteError> {
        let bad = |message: String| Err(RemoteError::new(ErrorCode::BadRequest, message));
        let ranges = [
            (
                "detailed history hours",
                self.detailed_history_hours,
                &DETAILED_HISTORY_HOURS,
            ),
            (
                "minute history days",
                self.minute_history_days,
                &MINUTE_HISTORY_DAYS,
            ),
            (
                "hourly history days",
                self.hourly_history_days,
                &HOURLY_HISTORY_DAYS,
            ),
            ("event log days", self.event_log_days, &EVENT_LOG_DAYS),
            (
                "route change history days",
                self.path_history_days,
                &PATH_HISTORY_DAYS,
            ),
            (
                "probe detail days",
                self.probe_detail_days,
                &PROBE_DETAIL_DAYS,
            ),
            ("max database GB", self.max_database_gb, &MAX_DATABASE_GB),
            (
                "network history days",
                self.network_history_days,
                &NETWORK_HISTORY_DAYS,
            ),
        ];
        for (name, value, range) in ranges {
            if !range.contains(&value) {
                return bad(format!(
                    "{name} must be between {} and {}, got {value}",
                    range.start(),
                    range.end()
                ));
            }
        }
        if self.detailed_history_hours > self.minute_history_days * 24
            || self.minute_history_days > self.hourly_history_days
        {
            return bad(
                "history windows must not shrink with resolution: detailed <= minute <= hourly"
                    .to_string(),
            );
        }
        Ok(())
    }
}

/// The GeoIP download setting and the database state when the reply was
/// built. The state keeps changing afterwards; follow it through the
/// `network` pillar's capabilities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeoIpView {
    /// Whether unattended downloads run.
    pub download_enabled: bool,
    pub status: GeoIpStatus,
}

impl Default for GeoIpView {
    fn default() -> Self {
        Self {
            download_enabled: true,
            status: GeoIpStatus::default(),
        }
    }
}

/// Local REST API knobs. Disabled by default, and the bind address is
/// deliberately absent: it is hardcoded to `127.0.0.1` in the agent, because
/// a configurable bind address is how such surfaces end up on `0.0.0.0`
/// (`docs/security/local-api-threat-model.md`, T1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalApiConfig {
    pub enabled: bool,
    pub port: u16,
}

impl Default for LocalApiConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            port: DEFAULT_LOCAL_API_PORT,
        }
    }
}

/// What a client may learn about the local API. Mirrors
/// [`crate::alerts::ChannelView`]'s write-only contract: the token is
/// reported as a boolean, never as a value.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalApiView {
    pub config: LocalApiConfig,
    /// Whether a token exists - never the token itself.
    pub token_set: bool,
    /// Whether the listener is accepting connections right now.
    pub listening: bool,
    /// Why the listener is not running while `config.enabled` is set (for
    /// example a missing or weak token). `None` when there is nothing to
    /// report, never an empty string.
    pub problem: Option<String>,
}

/// Write-only token value; `Debug` is redacted so it never reaches a log,
/// mirroring [`crate::alerts::Secret`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LocalApiToken(pub String);

impl std::fmt::Debug for LocalApiToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LocalApiToken(<redacted>)")
    }
}

pub const MAX_PROXY_ADDRESS_BYTES: usize = 300;
pub const MAX_PROXY_BYPASS_ENTRIES: usize = 128;
pub const MAX_PROXY_BYPASS_ENTRY_BYTES: usize = 255;
/// With the password and the address this has to fit into one entry of the
/// Windows Credential Manager, which holds 2560 bytes of UTF-16.
pub const MAX_PROXY_USERNAME_BYTES: usize = 128;
pub const MAX_PROXY_PASSWORD_BYTES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ProxyMode {
    /// The proxy environment variables of the service.
    #[default]
    System,
    /// [`ProxyConfig::address`], except for [`ProxyConfig::bypass`].
    Manual,
    Off,
}

/// The proxy setting without sign-in data.
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProxyConfig {
    pub mode: ProxyMode,
    /// `http://` or `https://`, host and port. Kept while another mode is
    /// chosen; only `Manual` needs one.
    pub address: String,
    /// Hosts, domains, IP addresses and address ranges that are always
    /// contacted directly.
    pub bypass: Vec<String>,
}

/// An address that was typed with a password in it is refused, but only after
/// it has been in here.
impl std::fmt::Debug for ProxyConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let address = match self.address.rsplit_once('@') {
            Some((_, host)) => format!("<redacted>@{host}"),
            None => self.address.clone(),
        };
        f.debug_struct("ProxyConfig")
            .field("mode", &self.mode)
            .field("address", &address)
            .field("bypass", &self.bypass)
            .finish()
    }
}

/// What [`ConfigureCommand::SetProxy`] does with the stored user name and
/// password.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ProxyLoginChange {
    /// Keeps them while the address stays the same. They belong to one
    /// address, so any other scheme, host or port deletes them.
    #[default]
    Keep,
    Remove,
    Set {
        username: Secret,
        /// May be empty.
        password: Secret,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProxyChange {
    pub config: ProxyConfig,
    pub login: ProxyLoginChange,
}

impl ProxyChange {
    /// Refuses values over the length limits. Whether the address and the
    /// bypass entries can be used is checked by the service.
    pub fn validate(&self) -> Result<(), RemoteError> {
        let too_long = |what: &str, limit: usize| {
            Err(RemoteError::new(
                ErrorCode::BadRequest,
                format!("{what} must not be longer than {limit} bytes"),
            ))
        };
        let ProxyConfig {
            address, bypass, ..
        } = &self.config;
        if address.len() > MAX_PROXY_ADDRESS_BYTES {
            return too_long("the proxy address", MAX_PROXY_ADDRESS_BYTES);
        }
        if bypass.len() > MAX_PROXY_BYPASS_ENTRIES {
            return Err(RemoteError::new(
                ErrorCode::BadRequest,
                format!(
                    "at most {MAX_PROXY_BYPASS_ENTRIES} addresses can be excluded from the proxy"
                ),
            ));
        }
        if bypass
            .iter()
            .any(|entry| entry.len() > MAX_PROXY_BYPASS_ENTRY_BYTES)
        {
            return too_long(
                "an address excluded from the proxy",
                MAX_PROXY_BYPASS_ENTRY_BYTES,
            );
        }
        if let ProxyLoginChange::Set { username, password } = &self.login {
            if username.0.len() > MAX_PROXY_USERNAME_BYTES {
                return too_long("the proxy user name", MAX_PROXY_USERNAME_BYTES);
            }
            if password.0.len() > MAX_PROXY_PASSWORD_BYTES {
                return too_long("the proxy password", MAX_PROXY_PASSWORD_BYTES);
            }
        }
        Ok(())
    }
}

/// What a client may learn about the proxy: that a user name and password are
/// stored, never their values.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProxyView {
    pub config: ProxyConfig,
    pub username_set: bool,
    pub password_set: bool,
    /// The proxy in use for `http://` addresses, `None` for a direct
    /// connection. Local and bypassed destinations always go direct.
    pub http: Option<EffectiveProxy>,
    /// The same for `https://` addresses.
    pub https: Option<EffectiveProxy>,
    /// Why the saved setting, user name or password is not in use.
    pub problem: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveProxy {
    /// Without sign-in data. `None` when the proxy cannot be used; requests
    /// that need it fail instead of connecting directly.
    pub address: Option<String>,
    /// Whether the service sends a user name and password to it.
    pub signs_in: bool,
    pub origin: ProxyOrigin,
}

/// Where the proxy in use was set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProxyOrigin {
    /// [`ProxyConfig`].
    Setting,
    /// The environment variable with this name.
    Variable(String),
}

/// The outcome of [`ConfigureCommand::TestProxy`]. Carries nothing the update
/// server or the proxy sent except the HTTP status.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProxyTest {
    /// Whether the request went to the proxy; `false` for a direct
    /// connection.
    pub proxied: bool,
    /// Why the update address was not reached; `None` when it was.
    pub problem: Option<String>,
    /// The test failed before anything was sent, on the proxy setting or on the
    /// proxy's address.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unsent: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentStatus {
    pub agent_version: String,
    pub protocol_version: u16,
    pub uptime_secs: u64,
    pub privilege_mode: PrivilegeMode,
    /// `true` while the service manager has paused the agent.
    pub paused: bool,
    pub collectors: Vec<CollectorStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectorStatus {
    pub name: String,
    pub health: CollectorHealth,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Topic {
    /// Periodic [`AgentStatus`] pushes (first push is immediate).
    Status { interval_ms: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Event {
    Status(AgentStatus),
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
    use crate::codec::FrameCodec;
    use crate::envelope::Request;

    /// The pre-change `ReadCommand`, which had `Status` alone.
    #[derive(Serialize)]
    enum LegacyReadCommand {
        Status,
    }

    /// The pre-change `ConfigureCommand`, which had `SetLogLevel` alone.
    #[derive(Serialize)]
    enum LegacyConfigureCommand {
        SetLogLevel { level: LogLevel },
    }

    /// The pre-change `Response`, which had no local API variants.
    #[derive(Serialize)]
    enum LegacyResponse {
        Status(AgentStatus),
        Ack,
    }

    fn status() -> AgentStatus {
        AgentStatus {
            agent_version: "0.1.0".into(),
            protocol_version: 1,
            uptime_secs: 5,
            privilege_mode: PrivilegeMode::Degraded,
            paused: false,
            collectors: vec![],
        }
    }

    /// The local API commands are appended, so frames written by an older
    /// peer still decode: variants added at the end never shift the ones
    /// before them.
    #[test]
    fn messages_written_before_the_local_api_still_deserialise() {
        let encoded = FrameCodec::encode(&LegacyReadCommand::Status).expect("legacy read encodes");
        assert_eq!(
            FrameCodec::decode::<ReadCommand>(&encoded).expect("legacy read decodes"),
            ReadCommand::Status
        );

        let encoded = FrameCodec::encode(&LegacyConfigureCommand::SetLogLevel {
            level: LogLevel::Debug,
        })
        .expect("legacy configure encodes");
        assert_eq!(
            FrameCodec::decode::<ConfigureCommand>(&encoded).expect("legacy configure decodes"),
            ConfigureCommand::SetLogLevel {
                level: LogLevel::Debug
            }
        );

        for legacy in [LegacyResponse::Ack, LegacyResponse::Status(status())] {
            let encoded = FrameCodec::encode(&legacy).expect("legacy response encodes");
            FrameCodec::decode::<Response>(&encoded).expect("legacy response decodes");
        }
    }

    /// A stored config written before a future field is added must still
    /// load, and an absent value must be the disabled default rather than a
    /// silently enabled API.
    #[test]
    fn local_api_config_defaults_to_disabled_and_tolerates_missing_fields() {
        #[derive(Serialize)]
        struct PartialConfig {
            enabled: bool,
        }

        assert_eq!(
            LocalApiConfig::default(),
            LocalApiConfig {
                enabled: false,
                port: DEFAULT_LOCAL_API_PORT
            }
        );
        let encoded = FrameCodec::encode(&PartialConfig { enabled: false }).expect("encodes");
        let decoded: LocalApiConfig = FrameCodec::decode(&encoded).expect("partial config decodes");
        assert_eq!(decoded, LocalApiConfig::default());
        assert!(!LocalApiView::default().token_set);
        assert_eq!(LocalApiView::default().problem, None);
    }

    /// The token must never be printable: a redacted `Debug` is the last line
    /// of defence for a value that reaches a tracing field or panic message.
    #[test]
    fn the_token_is_redacted_in_debug_output() {
        let token = LocalApiToken("super-secret-token-value".into());
        assert_eq!(format!("{token:?}"), "LocalApiToken(<redacted>)");
        let response = Response::LocalApiToken(token);
        assert!(!format!("{response:?}").contains("super-secret-token-value"));
    }

    #[test]
    fn restart_round_trips_is_configure_tier_and_is_appended() {
        let command = Command::Configure(ConfigureCommand::Restart);
        let encoded = FrameCodec::encode(&command).expect("encodes");
        assert_eq!(FrameCodec::decode::<Command>(&encoded).unwrap(), command);
        let request = Request::from_command(&command).unwrap();
        assert_eq!(request.tier, PermissionTier::Configure);
        assert_eq!(request.pillar, PILLAR);

        // Earlier variants keep their positions.
        let settings = StorageSettings::default();
        let encoded = FrameCodec::encode(&ConfigureCommand::SetStorage(settings)).unwrap();
        assert_eq!(
            FrameCodec::decode::<ConfigureCommand>(&encoded).unwrap(),
            ConfigureCommand::SetStorage(settings)
        );
        let encoded = FrameCodec::encode(&LegacyConfigureCommand::SetLogLevel {
            level: LogLevel::Warn,
        })
        .unwrap();
        assert_eq!(
            FrameCodec::decode::<ConfigureCommand>(&encoded).unwrap(),
            ConfigureCommand::SetLogLevel {
                level: LogLevel::Warn
            }
        );
    }

    #[test]
    fn storage_commands_round_trip_and_are_appended() {
        let settings = StorageSettings {
            detailed_history_hours: 48,
            ..StorageSettings::default()
        };
        for command in [
            Command::Read(ReadCommand::Storage),
            Command::Configure(ConfigureCommand::SetStorage(settings)),
        ] {
            let encoded = FrameCodec::encode(&command).expect("encodes");
            assert_eq!(FrameCodec::decode::<Command>(&encoded).unwrap(), command);
        }
        let encoded = FrameCodec::encode(&Response::Storage(settings)).expect("encodes");
        assert_eq!(
            FrameCodec::decode::<Response>(&encoded).unwrap(),
            Response::Storage(settings)
        );
        // Earlier variants keep their positions.
        let encoded = FrameCodec::encode(&LegacyReadCommand::Status).unwrap();
        assert_eq!(
            FrameCodec::decode::<ReadCommand>(&encoded).unwrap(),
            ReadCommand::Status
        );
        let read = Request::from_command(&Command::Read(ReadCommand::Storage)).unwrap();
        assert_eq!(read.tier, PermissionTier::Read);
        let set =
            Request::from_command(&Command::Configure(ConfigureCommand::SetStorage(settings)))
                .unwrap();
        assert_eq!(set.tier, PermissionTier::Configure);
    }

    #[test]
    fn storage_settings_tolerate_old_payloads_and_default_valid() {
        #[derive(Serialize)]
        struct Old {
            detailed_history_hours: u32,
        }
        let encoded = FrameCodec::encode(&Old {
            detailed_history_hours: 12,
        })
        .unwrap();
        let decoded: StorageSettings = FrameCodec::decode(&encoded).unwrap();
        assert_eq!(decoded.detailed_history_hours, 12);
        assert_eq!(decoded.max_database_gb, 4);
        assert_eq!(decoded.minute_history_days, 14);
        assert!(StorageSettings::default().validate().is_ok());
    }

    #[test]
    fn an_explicit_minute_history_survives_the_frame_round_trip() {
        let saved = StorageSettings {
            minute_history_days: 30,
            ..StorageSettings::default()
        };
        let decoded: StorageSettings =
            FrameCodec::decode(&FrameCodec::encode(&saved).unwrap()).unwrap();
        assert_eq!(decoded.minute_history_days, 30);
        assert!(decoded.validate().is_ok());
    }

    #[test]
    fn storage_settings_refuse_out_of_range_and_misordered_values() {
        let base = StorageSettings::default();
        let invalid = [
            StorageSettings {
                detailed_history_hours: 0,
                ..base
            },
            StorageSettings {
                detailed_history_hours: 169,
                ..base
            },
            StorageSettings {
                minute_history_days: 366,
                ..base
            },
            StorageSettings {
                hourly_history_days: 29,
                ..base
            },
            StorageSettings {
                hourly_history_days: 1826,
                ..base
            },
            StorageSettings {
                event_log_days: 6,
                ..base
            },
            StorageSettings {
                path_history_days: 6,
                ..base
            },
            StorageSettings {
                path_history_days: 366,
                ..base
            },
            StorageSettings {
                probe_detail_days: 0,
                ..base
            },
            StorageSettings {
                probe_detail_days: 366,
                ..base
            },
            StorageSettings {
                network_history_days: 0,
                ..base
            },
            StorageSettings {
                network_history_days: 91,
                ..base
            },
            StorageSettings {
                max_database_gb: 0,
                ..base
            },
            StorageSettings {
                max_database_gb: 65,
                ..base
            },
            // 72 h of detail but only 2 days of minute rollups.
            StorageSettings {
                detailed_history_hours: 72,
                minute_history_days: 2,
                ..base
            },
            StorageSettings {
                minute_history_days: 60,
                hourly_history_days: 45,
                ..base
            },
        ];
        for settings in invalid {
            let err = settings.validate().expect_err("refused");
            assert_eq!(err.code, ErrorCode::BadRequest, "{settings:?}");
        }
        let edge = StorageSettings {
            detailed_history_hours: 48,
            minute_history_days: 2,
            hourly_history_days: 30,
            event_log_days: 7,
            path_history_days: 365,
            probe_detail_days: 1,
            max_database_gb: 64,
            network_history_days: 90,
        };
        assert!(edge.validate().is_ok(), "boundaries are inclusive");
        assert!(StorageSettings {
            network_history_days: 1,
            ..edge
        }
        .validate()
        .is_ok());
    }

    #[test]
    fn storage_settings_without_network_history_default_to_14_days() {
        let settings: StorageSettings =
            serde_json::from_str(r#"{"event_log_days":30}"#).expect("legacy settings decode");
        assert_eq!(settings.network_history_days, 14);
    }

    #[test]
    fn storage_settings_without_probe_detail_default_to_30_days() {
        let settings: StorageSettings =
            serde_json::from_str(r#"{"event_log_days":30}"#).expect("legacy settings decode");
        assert_eq!(settings.probe_detail_days, 30);
    }

    #[test]
    fn storage_settings_without_path_history_default_to_90_days() {
        let settings: StorageSettings =
            serde_json::from_str(r#"{"event_log_days":30}"#).expect("legacy settings decode");
        assert_eq!(settings.path_history_days, 90);
        assert_eq!(settings.event_log_days, 30);
    }

    #[test]
    fn tier_is_derived_from_the_namespace() {
        let read = Request::from_command(&Command::Read(ReadCommand::Status)).unwrap();
        assert_eq!(read.tier, PermissionTier::Read);
        assert_eq!(read.pillar, "agent");

        let configure = Request::from_command(&Command::Configure(ConfigureCommand::SetLogLevel {
            level: LogLevel::Debug,
        }))
        .unwrap();
        assert_eq!(configure.tier, PermissionTier::Configure);

        // Reading the local API's state is Read tier; changing it is not, so
        // the dispatcher's tier check alone already refuses an unprivileged
        // caller trying to open the listener.
        let read_local_api = Request::from_command(&Command::Read(ReadCommand::LocalApi)).unwrap();
        assert_eq!(read_local_api.tier, PermissionTier::Read);
        for command in [
            ConfigureCommand::SetLocalApi(LocalApiConfig::default()),
            ConfigureCommand::RotateLocalApiToken,
        ] {
            let request = Request::from_command(&Command::Configure(command)).unwrap();
            assert_eq!(request.tier, PermissionTier::Configure);
        }
    }

    #[test]
    fn connection_loss_report_round_trips() {
        for reason in [
            ConnectionLossReason::Closed,
            ConnectionLossReason::HandshakeFailed,
            ConnectionLossReason::Timeout,
            ConnectionLossReason::AccessDenied,
            ConnectionLossReason::Other,
        ] {
            let command = Command::Configure(ConfigureCommand::ReportConnectionLoss(
                ConnectionLossReport {
                    lost_at_ms: 1_700_000_000_000,
                    restored_at_ms: 1_700_000_005_000,
                    reason,
                },
            ));
            let encoded = FrameCodec::encode(&command).expect("encodes");
            assert_eq!(FrameCodec::decode::<Command>(&encoded).unwrap(), command);
            assert_eq!(
                Request::from_command(&command).unwrap().tier,
                PermissionTier::Configure
            );
        }
    }

    #[test]
    fn geoip_commands_round_trip_and_are_appended() {
        let commands = [
            Command::Read(ReadCommand::Geoip),
            Command::Configure(ConfigureCommand::SetGeoipDownload { enabled: false }),
            Command::Configure(ConfigureCommand::SetGeoipDownload { enabled: true }),
            Command::Configure(ConfigureCommand::RefreshGeoip),
        ];
        for command in commands {
            let encoded = FrameCodec::encode(&command).expect("encodes");
            assert_eq!(FrameCodec::decode::<Command>(&encoded).unwrap(), command);
            let expected = match command {
                Command::Read(_) => PermissionTier::Read,
                Command::Configure(_) => PermissionTier::Configure,
            };
            assert_eq!(Request::from_command(&command).unwrap().tier, expected);
        }

        for status in [
            GeoIpStatus::Updating,
            GeoIpStatus::UpdateFailed("http 503".into()),
            GeoIpStatus::Present {
                city_age_secs: Some(60),
                asn_age_secs: None,
                city_present: true,
                asn_present: false,
            },
        ] {
            let response = Response::Geoip(GeoIpView {
                download_enabled: false,
                status,
            });
            let encoded = FrameCodec::encode(&response).expect("encodes");
            assert_eq!(FrameCodec::decode::<Response>(&encoded).unwrap(), response);
        }

        // Earlier variants keep their positions.
        let encoded = FrameCodec::encode(&LegacyConfigureCommand::SetLogLevel {
            level: LogLevel::Error,
        })
        .unwrap();
        assert_eq!(
            FrameCodec::decode::<ConfigureCommand>(&encoded).unwrap(),
            ConfigureCommand::SetLogLevel {
                level: LogLevel::Error
            }
        );
        let encoded = FrameCodec::encode(&LegacyReadCommand::Status).unwrap();
        assert_eq!(
            FrameCodec::decode::<ReadCommand>(&encoded).unwrap(),
            ReadCommand::Status
        );
    }

    #[test]
    fn proxy_debug_output_hides_sign_in_data() {
        let change = ProxyChange {
            config: ProxyConfig {
                address: "http://svc-user:hunter2@proxy.example.com:3128".into(),
                ..ProxyConfig::default()
            },
            login: ProxyLoginChange::Set {
                username: Secret("svc-user".into()),
                password: Secret("hunter2".into()),
            },
        };
        let rendered = format!("{:?}", ConfigureCommand::SetProxy(change));
        assert!(rendered.contains("proxy.example.com:3128"), "{rendered}");
        for secret in ["svc-user", "hunter2"] {
            assert!(!rendered.contains(secret), "{rendered}");
        }
    }

    #[test]
    fn proxy_settings_have_length_limits() {
        let config = |address: usize, entries: usize, entry: usize| ProxyChange {
            config: ProxyConfig {
                address: "a".repeat(address),
                bypass: vec!["b".repeat(entry); entries],
                ..ProxyConfig::default()
            },
            login: ProxyLoginChange::Keep,
        };
        let login = |username: usize, password: usize| ProxyChange {
            login: ProxyLoginChange::Set {
                username: Secret("u".repeat(username)),
                password: Secret("p".repeat(password)),
            },
            ..ProxyChange::default()
        };
        assert_eq!(config(300, 128, 255).validate(), Ok(()));
        assert_eq!(login(128, 256).validate(), Ok(()));
        for too_long in [
            config(301, 0, 0),
            config(0, 129, 1),
            config(0, 1, 256),
            login(129, 1),
            login(1, 257),
        ] {
            let err = too_long.validate().expect_err("over a limit");
            assert_eq!(err.code, ErrorCode::BadRequest);
        }
    }

    #[test]
    fn a_proxy_change_without_a_login_keeps_the_stored_one() {
        #[derive(Serialize)]
        struct Partial {
            config: ProxyConfig,
        }
        let encoded = FrameCodec::encode(&Partial {
            config: ProxyConfig::default(),
        })
        .unwrap();
        let change: ProxyChange = FrameCodec::decode(&encoded).unwrap();
        assert_eq!(change.login, ProxyLoginChange::Keep);
        assert_eq!(change.config.mode, ProxyMode::System);
    }

    #[test]
    fn disk_health_setup_values_of_a_newer_agent_decode() {
        #[derive(Serialize)]
        enum Newer {
            SomethingNew,
        }
        #[derive(Serialize)]
        struct NewerView {
            blocked: Newer,
            last: Newer,
        }
        let encoded = FrameCodec::encode(&NewerView {
            blocked: Newer::SomethingNew,
            last: Newer::SomethingNew,
        })
        .unwrap();
        let view: DiskHealthSetupView = FrameCodec::decode(&encoded).unwrap();
        assert_eq!(view.blocked, Some(DiskHealthSetupBlock::NotInstalled));
        assert_eq!(view.last, Some(DiskHealthSetupOutcome::Failed));
    }

    #[test]
    fn a_geoip_view_without_fields_reads_as_downloads_on() {
        #[derive(Serialize)]
        struct Empty {}
        let encoded = FrameCodec::encode(&Empty {}).unwrap();
        let decoded: GeoIpView = FrameCodec::decode(&encoded).unwrap();
        assert!(decoded.download_enabled);
        assert_eq!(decoded.status, GeoIpStatus::Missing);
    }
}
