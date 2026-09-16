//! `agent` pillar: agent status, collector health and agent-level settings.
//! Also the reference example for how every other pillar module is shaped.

use serde::{Deserialize, Serialize};
#[cfg(feature = "ts-export")]
use ts_rs::TS;
use uplink_core::collector::{CollectorHealth, PrivilegeMode};
use uplink_core::tier::PermissionTier;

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
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "agent/"))]
pub enum Command {
    Read(ReadCommand),
    Configure(ConfigureCommand),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "agent/"))]
pub enum ReadCommand {
    /// Agent status including every registered collector's health.
    Status,
    /// Local REST API configuration and state. Never carries the token - see
    /// [`LocalApiView::token_set`].
    LocalApi,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "agent/"))]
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "agent/"))]
pub enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "agent/"))]
pub enum Response {
    Status(AgentStatus),
    Ack,
    LocalApi(LocalApiView),
    /// The only message that ever carries the local API token, returned once
    /// at generation. No read command can ask for it back.
    LocalApiToken(LocalApiToken),
}

/// Local REST API knobs. Disabled by default, and the bind address is
/// deliberately absent: it is hardcoded to `127.0.0.1` in the agent, because
/// a configurable bind address is how such surfaces end up on `0.0.0.0`
/// (`docs/security/local-api-threat-model.md`, T1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "agent/"))]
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
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "agent/"))]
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
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "agent/"))]
#[serde(transparent)]
pub struct LocalApiToken(pub String);

impl std::fmt::Debug for LocalApiToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LocalApiToken(<redacted>)")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "agent/"))]
pub struct AgentStatus {
    pub agent_version: String,
    pub protocol_version: u16,
    pub uptime_secs: u64,
    #[cfg_attr(feature = "ts-export", ts(as = "crate::ts_shapes::TsPrivilegeMode"))]
    pub privilege_mode: PrivilegeMode,
    /// `true` while the service manager has paused the agent.
    pub paused: bool,
    pub collectors: Vec<CollectorStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "agent/"))]
pub struct CollectorStatus {
    pub name: String,
    #[cfg_attr(feature = "ts-export", ts(as = "crate::ts_shapes::TsCollectorHealth"))]
    pub health: CollectorHealth,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "agent/"))]
pub enum Topic {
    /// Periodic [`AgentStatus`] pushes (first push is immediate).
    Status { interval_ms: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "agent/"))]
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

    /// The pre-5-4 `ReadCommand`, which had `Status` alone.
    #[derive(Serialize)]
    enum LegacyReadCommand {
        Status,
    }

    /// The pre-5-4 `ConfigureCommand`, which had `SetLogLevel` alone.
    #[derive(Serialize)]
    enum LegacyConfigureCommand {
        SetLogLevel { level: LogLevel },
    }

    /// The pre-5-4 `Response`, which had no local API variants.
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

    /// The local API commands are appended, so frames written by a pre-5-4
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
}
