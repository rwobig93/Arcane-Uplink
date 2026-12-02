//! Typed access to the agent-backed settings: the resources, network and agent pillars.
//!
//! `SetSettings` replaces a pillar's whole settings object, so callers load the agent's current
//! value, change one field and send the result back. The agent refuses invalid values with a
//! `BadRequest`, whose message is surfaced as is.

use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde::Serialize;
use uplink_host::ipc::{HostHandle, IpcCommandError, PillarError, PillarReply};
use uplink_proto::agent::{
    self, LocalApiConfig, LocalApiToken, LocalApiView, LogLevel, StorageSettings,
    PILLAR as AGENT_PILLAR,
};
use uplink_proto::network::{self, NetworkSettings, PILLAR as NETWORK_PILLAR};
use uplink_proto::resources::{
    self, DiskStats, InterfaceStats, ResourceSettings, PILLAR as RESOURCES_PILLAR,
};

/// Why a pillar call produced no value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The agent is not serving the pillar right now.
    Unavailable(String),
    Failed(String),
    /// The agent or the OS refused the request for lack of privilege.
    Denied(String),
}

impl Failure {
    pub fn message(&self) -> String {
        match self {
            Failure::Unavailable(message) | Failure::Failed(message) => message.clone(),
            Failure::Denied(message) => format!(
                "{message} Approve the elevation prompt or run the app with administrator rights, then try again."
            ),
        }
    }

    pub fn is_unavailable(&self) -> bool {
        matches!(self, Failure::Unavailable(_))
    }

    fn rejected(code: &str, message: String) -> Self {
        if code.to_ascii_lowercase().contains("permission") {
            Failure::Denied(message)
        } else {
            Failure::Failed(message)
        }
    }
}

impl From<PillarError> for Failure {
    fn from(error: PillarError) -> Self {
        match error {
            PillarError::NotConnected => Failure::Unavailable("the agent is not connected".into()),
            PillarError::UnknownPillar { .. } => {
                Failure::Unavailable("the agent does not provide this setting".into())
            }
            PillarError::TierNotAllowed { .. } => {
                Failure::Denied("This action needs the agent.".into())
            }
            PillarError::Rejected { code, message } => Failure::rejected(&code, message),
            PillarError::BadRequest { message } | PillarError::Failed { message } => {
                Failure::Failed(message)
            }
        }
    }
}

impl From<IpcCommandError> for Failure {
    fn from(error: IpcCommandError) -> Self {
        match error {
            IpcCommandError::NotConnected => {
                Failure::Unavailable("the agent is not connected".into())
            }
            IpcCommandError::Rejected { code, message } => Failure::rejected(&code, message),
            IpcCommandError::Failed { message } => Failure::Failed(message),
        }
    }
}

/// The parts of a resources snapshot the settings screens use.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HardwareView {
    pub interfaces: Vec<InterfaceStats>,
    pub disks: Vec<DiskStats>,
}

#[derive(Clone)]
pub struct SettingsClient {
    host: Arc<HostHandle>,
}

impl std::fmt::Debug for SettingsClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SettingsClient")
    }
}

impl SettingsClient {
    pub fn new(host: Arc<HostHandle>) -> Self {
        Self { host }
    }

    async fn call<C: Serialize, R: DeserializeOwned>(
        &self,
        pillar: &str,
        command: &C,
    ) -> Result<R, Failure> {
        let value = serde_json::to_value(command).map_err(|e| Failure::Failed(e.to_string()))?;
        match self.host.request(pillar, value).await? {
            PillarReply::Ok { data, .. } => {
                serde_json::from_value(data).map_err(|e| Failure::Failed(e.to_string()))
            }
            PillarReply::Degraded { reason } => Err(Failure::Unavailable(reason)),
        }
    }

    pub async fn hardware(self) -> Result<HardwareView, Failure> {
        let command = resources::Command::Read(resources::ReadCommand::Snapshot);
        match self.call(RESOURCES_PILLAR, &command).await? {
            resources::Response::Snapshot(snapshot) => Ok(HardwareView {
                interfaces: snapshot.interfaces,
                disks: snapshot.disks,
            }),
            _ => Err(unexpected("the resources snapshot")),
        }
    }

    pub async fn resource_settings(self) -> Result<ResourceSettings, Failure> {
        let command = resources::Command::Read(resources::ReadCommand::Settings);
        match self.call(RESOURCES_PILLAR, &command).await? {
            resources::Response::Settings(settings) => Ok(settings),
            _ => Err(unexpected("the resources settings")),
        }
    }

    /// Saves the whole settings object and answers the value the agent now holds.
    pub async fn save_resource_settings(
        self,
        settings: ResourceSettings,
    ) -> Result<ResourceSettings, Failure> {
        let command = resources::Command::Configure(resources::ConfigureCommand::SetSettings(
            settings.clone(),
        ));
        match self.call(RESOURCES_PILLAR, &command).await? {
            resources::Response::Ack => Ok(settings),
            resources::Response::Settings(saved) => Ok(saved),
            _ => Err(unexpected("the resources settings confirmation")),
        }
    }

    pub async fn network_settings(self) -> Result<NetworkSettings, Failure> {
        let command = network::Command::Read(network::ReadCommand::Settings);
        match self.call(NETWORK_PILLAR, &command).await? {
            network::Response::Settings(settings) => Ok(settings),
            _ => Err(unexpected("the network settings")),
        }
    }

    pub async fn save_network_settings(
        self,
        settings: NetworkSettings,
    ) -> Result<NetworkSettings, Failure> {
        let command =
            network::Command::Configure(network::ConfigureCommand::SetSettings(settings.clone()));
        match self.call(NETWORK_PILLAR, &command).await? {
            network::Response::Ack => Ok(settings),
            network::Response::Settings(saved) => Ok(saved),
            _ => Err(unexpected("the network settings confirmation")),
        }
    }

    pub async fn local_api(self) -> Result<LocalApiView, Failure> {
        let command = agent::Command::Read(agent::ReadCommand::LocalApi);
        local_api_view(self.call(AGENT_PILLAR, &command).await?)
    }

    pub async fn set_local_api(self, config: LocalApiConfig) -> Result<LocalApiView, Failure> {
        let command = agent::Command::Configure(agent::ConfigureCommand::SetLocalApi(config));
        local_api_view(self.call(AGENT_PILLAR, &command).await?)
    }

    /// Mints a token. The value exists only in the reply and is never stored by the client.
    pub async fn rotate_local_api_token(self) -> Result<LocalApiToken, Failure> {
        let command = agent::Command::Configure(agent::ConfigureCommand::RotateLocalApiToken);
        match self.call(AGENT_PILLAR, &command).await? {
            agent::Response::LocalApiToken(token) => Ok(token),
            _ => Err(Failure::Failed(
                "The agent did not return a new token.".into(),
            )),
        }
    }

    pub async fn storage(self) -> Result<StorageSettings, Failure> {
        let command = agent::Command::Read(agent::ReadCommand::Storage);
        storage_settings(self.call(AGENT_PILLAR, &command).await?)
    }

    /// Saves the retention windows and size cap; the reply is the value the agent now holds.
    pub async fn set_storage(self, settings: StorageSettings) -> Result<StorageSettings, Failure> {
        let command = agent::Command::Configure(agent::ConfigureCommand::SetStorage(settings));
        match self.call(AGENT_PILLAR, &command).await? {
            agent::Response::Ack => Ok(settings),
            other => storage_settings(other),
        }
    }

    pub async fn set_log_level(self, level: LogLevel) -> Result<(), Failure> {
        self.host.set_agent_log_level(level).await?;
        Ok(())
    }
}

fn local_api_view(response: agent::Response) -> Result<LocalApiView, Failure> {
    match response {
        agent::Response::LocalApi(view) => Ok(view),
        _ => Err(Failure::Failed(
            "The agent did not report the local API state.".into(),
        )),
    }
}

fn storage_settings(response: agent::Response) -> Result<StorageSettings, Failure> {
    match response {
        agent::Response::Storage(settings) => Ok(settings),
        _ => Err(unexpected("the data storage settings")),
    }
}

fn unexpected(what: &str) -> Failure {
    Failure::Failed(format!("The agent did not report {what}."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_refusals_become_denied() {
        let denied = PillarError::Rejected {
            code: "PermissionDenied".into(),
            message: "no".into(),
        };
        assert!(matches!(Failure::from(denied), Failure::Denied(_)));
        let other = PillarError::Rejected {
            code: "busy".into(),
            message: "no".into(),
        };
        assert!(matches!(Failure::from(other), Failure::Failed(_)));
    }

    #[test]
    fn bad_request_message_is_shown_verbatim() {
        let failure = Failure::from(PillarError::BadRequest {
            message: "link speed override for 'eth0' must be 1-5 bits/s".into(),
        });
        assert_eq!(
            failure.message(),
            "link speed override for 'eth0' must be 1-5 bits/s"
        );
    }

    #[test]
    fn denied_failures_carry_elevation_guidance() {
        let message = Failure::Denied("Refused.".into()).message();
        assert!(message.starts_with("Refused."));
        assert!(message.contains("elevation"));
    }

    #[test]
    fn missing_agent_is_unavailable() {
        assert!(Failure::from(PillarError::NotConnected).is_unavailable());
        assert!(Failure::from(IpcCommandError::NotConnected).is_unavailable());
    }

    #[test]
    fn mismatched_local_api_reply_fails() {
        assert!(local_api_view(agent::Response::Ack).is_err());
        assert!(local_api_view(agent::Response::LocalApi(LocalApiView::default())).is_ok());
    }
}
