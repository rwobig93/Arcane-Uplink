//! Typed access to the agent-backed settings: the resources, network and agent pillars.
//!
//! `SetSettings` replaces a pillar's whole settings object, so callers load the agent's current
//! value, change one field and send the result back. The agent refuses invalid values with a
//! `BadRequest`, whose message is surfaced as is.

use std::sync::Arc;

use uplink_host::ipc::HostHandle;
use uplink_proto::agent::{
    self, CompactionView, DiskHealthSetupView, LocalApiConfig, LocalApiToken, LocalApiView,
    LogLevel, ProxyChange, ProxyTest, ProxyView, StorageSettings,
};
use uplink_proto::network::{self, NetworkSettings};
use uplink_proto::resources::{
    self, DiskStats, InterfaceStats, ResourceCapabilities, ResourceSettings,
};

pub use crate::client::Failure;
use crate::client::PillarClient;

/// The parts of a resources snapshot the settings screens use.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HardwareView {
    pub interfaces: Vec<InterfaceStats>,
    pub disks: Vec<DiskStats>,
    pub capabilities: ResourceCapabilities,
}

#[derive(Debug, Clone)]
pub struct SettingsClient {
    pillar: PillarClient,
}

impl SettingsClient {
    pub fn new(host: Arc<HostHandle>) -> Self {
        Self {
            pillar: PillarClient::new(host),
        }
    }

    pub async fn hardware(self) -> Result<HardwareView, Failure> {
        let command = resources::Command::Read(resources::ReadCommand::Snapshot);
        match self.pillar.request(command).await? {
            resources::Response::Snapshot(snapshot) => Ok(HardwareView {
                interfaces: snapshot.interfaces,
                disks: snapshot.disks,
                capabilities: snapshot.capabilities,
            }),
            other => Err(Failure::unexpected(resources::PILLAR, &other)),
        }
    }

    pub async fn resource_settings(self) -> Result<ResourceSettings, Failure> {
        let command = resources::Command::Read(resources::ReadCommand::Settings);
        match self.pillar.request(command).await? {
            resources::Response::Settings(settings) => Ok(settings),
            other => Err(Failure::unexpected(resources::PILLAR, &other)),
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
        match self.pillar.request(command).await? {
            resources::Response::Ack => Ok(settings),
            resources::Response::Settings(saved) => Ok(saved),
            other => Err(Failure::unexpected(resources::PILLAR, &other)),
        }
    }

    pub async fn network_settings(self) -> Result<NetworkSettings, Failure> {
        let command = network::Command::Read(network::ReadCommand::Settings);
        match self.pillar.request(command).await? {
            network::Response::Settings(settings) => Ok(settings),
            other => Err(Failure::unexpected(network::PILLAR, &other)),
        }
    }

    pub async fn save_network_settings(
        self,
        settings: NetworkSettings,
    ) -> Result<NetworkSettings, Failure> {
        let command =
            network::Command::Configure(network::ConfigureCommand::SetSettings(settings.clone()));
        match self.pillar.request(command).await? {
            network::Response::Ack => Ok(settings),
            network::Response::Settings(saved) => Ok(saved),
            other => Err(Failure::unexpected(network::PILLAR, &other)),
        }
    }

    pub async fn local_api(self) -> Result<LocalApiView, Failure> {
        let command = agent::Command::Read(agent::ReadCommand::LocalApi);
        local_api_view(self.pillar.request(command).await?)
    }

    pub async fn set_local_api(self, config: LocalApiConfig) -> Result<LocalApiView, Failure> {
        let command = agent::Command::Configure(agent::ConfigureCommand::SetLocalApi(config));
        local_api_view(self.pillar.request(command).await?)
    }

    /// Mints a token. The value exists only in the reply and is never stored by the client.
    pub async fn rotate_local_api_token(self) -> Result<LocalApiToken, Failure> {
        let command = agent::Command::Configure(agent::ConfigureCommand::RotateLocalApiToken);
        match self.pillar.request(command).await? {
            agent::Response::LocalApiToken(token) => Ok(token),
            other => Err(Failure::unexpected(agent::PILLAR, &other)),
        }
    }

    pub async fn proxy(self) -> Result<ProxyView, Failure> {
        let command = agent::Command::Read(agent::ReadCommand::Proxy);
        proxy_view(self.pillar.request(command).await?)
    }

    pub async fn set_proxy(self, change: ProxyChange) -> Result<ProxyView, Failure> {
        let command = agent::Command::Configure(agent::ConfigureCommand::SetProxy(change));
        proxy_view(self.pillar.request(command).await?)
    }

    /// Has the service request the update address with its saved proxy setting.
    pub async fn test_proxy(self) -> Result<ProxyTest, Failure> {
        let command = agent::Command::Configure(agent::ConfigureCommand::TestProxy);
        match self.pillar.request(command).await? {
            agent::Response::ProxyTest(test) => Ok(test),
            other => Err(Failure::unexpected(agent::PILLAR, &other)),
        }
    }

    pub async fn disk_health_setup(self) -> Result<DiskHealthSetupView, Failure> {
        let command = agent::Command::Read(agent::ReadCommand::DiskHealthSetup);
        disk_health_setup_view(self.pillar.request(command).await?)
    }

    /// Starts the setup; the reply arrives at once with it running.
    pub async fn set_up_disk_health(self) -> Result<DiskHealthSetupView, Failure> {
        let command = agent::Command::Configure(agent::ConfigureCommand::SetUpDiskHealth);
        disk_health_setup_view(self.pillar.request(command).await?)
    }

    /// Asks the service to restart; the reply arrives just before the connection drops.
    pub async fn restart_agent(self) -> Result<(), Failure> {
        let command = agent::Command::Configure(agent::ConfigureCommand::Restart);
        match self.pillar.request(command).await? {
            agent::Response::Ack => Ok(()),
            other => Err(Failure::unexpected(agent::PILLAR, &other)),
        }
    }

    /// The service's uptime in seconds; succeeds only while it answers, so it tells a restarted
    /// service from the one that was asked to restart.
    pub async fn probe_agent(self) -> Result<u64, Failure> {
        let command = agent::Command::Read(agent::ReadCommand::Status);
        match self.pillar.request(command).await? {
            agent::Response::Status(status) => Ok(status.uptime_secs),
            other => Err(Failure::unexpected(agent::PILLAR, &other)),
        }
    }

    pub async fn storage(self) -> Result<StorageSettings, Failure> {
        let command = agent::Command::Read(agent::ReadCommand::Storage);
        storage_settings(self.pillar.request(command).await?)
    }

    /// Saves the retention windows and size cap; the reply is the value the agent now holds.
    pub async fn set_storage(self, settings: StorageSettings) -> Result<StorageSettings, Failure> {
        let command = agent::Command::Configure(agent::ConfigureCommand::SetStorage(settings));
        match self.pillar.request(command).await? {
            agent::Response::Ack => Ok(settings),
            other => storage_settings(other),
        }
    }

    /// The database compaction state: file size, whether cleanup returns free space, the
    /// compaction running and the last outcome.
    pub async fn compaction(self) -> Result<CompactionView, Failure> {
        let command = agent::Command::Read(agent::ReadCommand::Compaction);
        compaction_view(self.pillar.request(command).await?)
    }

    /// Starts compacting the database; the reply arrives at once with the compaction running.
    pub async fn compact_store(self) -> Result<CompactionView, Failure> {
        let command = agent::Command::Configure(agent::ConfigureCommand::CompactStore);
        compaction_view(self.pillar.request(command).await?)
    }

    pub async fn set_log_level(self, level: LogLevel) -> Result<(), Failure> {
        self.pillar
            .host()
            .set_agent_log_level(level)
            .await
            .map_err(|error| {
                tracing::warn!(?error, "setting the agent log level failed");
                Failure::from(error)
            })
    }
}

fn local_api_view(response: agent::Response) -> Result<LocalApiView, Failure> {
    match response {
        agent::Response::LocalApi(view) => Ok(view),
        other => Err(Failure::unexpected(agent::PILLAR, &other)),
    }
}

fn proxy_view(response: agent::Response) -> Result<ProxyView, Failure> {
    match response {
        agent::Response::Proxy(view) => Ok(view),
        other => Err(Failure::unexpected(agent::PILLAR, &other)),
    }
}

fn disk_health_setup_view(response: agent::Response) -> Result<DiskHealthSetupView, Failure> {
    match response {
        agent::Response::DiskHealthSetup(view) => Ok(view),
        other => Err(Failure::unexpected(agent::PILLAR, &other)),
    }
}

fn compaction_view(response: agent::Response) -> Result<CompactionView, Failure> {
    match response {
        agent::Response::Compaction(view) => Ok(view),
        other => Err(Failure::unexpected(agent::PILLAR, &other)),
    }
}

fn storage_settings(response: agent::Response) -> Result<StorageSettings, Failure> {
    match response {
        agent::Response::Storage(settings) => Ok(settings),
        other => Err(Failure::unexpected(agent::PILLAR, &other)),
    }
}

#[cfg(test)]
mod tests {
    use uplink_host::ipc::{IpcCommandError, PillarError};

    use super::*;

    #[test]
    fn an_agent_validation_message_is_shown_verbatim() {
        let failure = Failure::from(PillarError::Rejected {
            code: "BadRequest".into(),
            message: "Link speed override for eth0 must be 1-5 bits/s.".into(),
        });
        assert_eq!(
            failure.message(),
            "Link speed override for eth0 must be 1-5 bits/s."
        );
    }

    #[test]
    fn missing_agent_is_unavailable() {
        assert!(Failure::from(PillarError::NotConnected).is_unavailable());
        assert!(Failure::from(IpcCommandError::NotConnected).is_unavailable());
    }

    #[test]
    fn mismatched_replies_are_unexpected() {
        assert_eq!(
            local_api_view(agent::Response::Ack),
            Err(Failure::UnexpectedReply)
        );
        assert!(local_api_view(agent::Response::LocalApi(LocalApiView::default())).is_ok());
        assert_eq!(
            storage_settings(agent::Response::Ack),
            Err(Failure::UnexpectedReply)
        );
        assert_eq!(
            compaction_view(agent::Response::Ack),
            Err(Failure::UnexpectedReply)
        );
        assert!(compaction_view(agent::Response::Compaction(CompactionView::default())).is_ok());
    }
}
