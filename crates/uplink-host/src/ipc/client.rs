//! The agent connection: reconnecting client, status forwarding and the
//! agent-level commands.
//!
//! The host never blocks on or requires the agent (degraded mode when
//! absent). Connection and agent status changes are pushed through
//! [`HostEvents`] as [`HostEvent::Connection`] and [`HostEvent::Agent`];
//! the agent status subscription is re-established after every reconnect.

use std::ffi::OsString;
use std::sync::Arc;

use serde::Serialize;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use uplink_core::build_identity::BuildIdentity;
use uplink_proto::agent;
use uplink_proto::client::{
    Backoff, ClientError, Connection, ConnectionConfig, ConnectionStatus, ReconnectingClient,
};
use uplink_proto::transport::{Endpoint, PlatformTransport, ServerTrust, TransportOptions};

use super::outage::{OutageTracker, ProblemLog};
use crate::events::{HostEvent, HostEvents};
use crate::hostlog::HostLog;

const AGENT_STATUS_INTERVAL_MS: u32 = 2_000;

/// Development builds only: override the endpoint to reach a console-mode agent
/// started with `uplink-agent console --endpoint <path>`.
const ENDPOINT_OVERRIDE_ENV: &str = "ARCANE_UPLINK_ENDPOINT";

/// Error returned by IPC-backed calls.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum IpcCommandError {
    /// No agent connection: the UI should fall back to degraded mode.
    NotConnected,
    /// A change was sent but not answered; it may or may not have been made.
    OutcomeUnknown,
    /// The agent refused the request (e.g. `PermissionDenied`).
    Rejected {
        code: String,
        message: String,
    },
    Failed {
        message: String,
    },
}

impl From<ClientError> for IpcCommandError {
    fn from(err: ClientError) -> Self {
        match err {
            ClientError::NotConnected | ClientError::Disconnected => IpcCommandError::NotConnected,
            ClientError::OutcomeUnknown => IpcCommandError::OutcomeUnknown,
            ClientError::Remote(remote) => IpcCommandError::Rejected {
                code: remote.code.to_string(),
                message: remote.message,
            },
            other => IpcCommandError::Failed {
                message: other.to_string(),
            },
        }
    }
}

/// A shipped build must accept only a privileged server; anything weaker lets
/// any process of the user pose as the service.
fn server_trust(identity: &BuildIdentity) -> ServerTrust {
    if identity.is_dev() {
        // Allows a console-mode agent running as the developer's own user.
        ServerTrust::PrivilegedOrCurrentUser
    } else {
        ServerTrust::Privileged
    }
}

/// `requested` reads the override. A shipped build never calls it.
fn endpoint(identity: &BuildIdentity, requested: impl FnOnce() -> Option<OsString>) -> Endpoint {
    if identity.is_dev() {
        if let Some(path) = requested() {
            return Endpoint::new(path);
        }
    }
    Endpoint::new(identity.endpoint())
}

/// The reconnecting agent client plus its status forwarders.
pub struct IpcClient {
    client: ReconnectingClient,
}

impl IpcClient {
    /// Starts connecting and forwarding. Must be called inside a tokio
    /// runtime; never fails because the agent is missing.
    pub fn start(events: Arc<dyn HostEvents>) -> Arc<Self> {
        let identity = BuildIdentity::current();
        let client = ReconnectingClient::spawn(
            PlatformTransport::new(TransportOptions {
                server_trust: server_trust(identity),
                unix_socket_group: None,
            }),
            endpoint(identity, || std::env::var_os(ENDPOINT_OVERRIDE_ENV)),
            ConnectionConfig {
                client_name: "uplink-ui".to_string(),
                ..ConnectionConfig::default()
            },
            Backoff::default(),
        );
        let this = Arc::new(Self { client });
        tokio::spawn(Arc::clone(&this).forward_connection_status(events));
        this
    }

    /// The live agent connection, or [`IpcCommandError::NotConnected`].
    pub fn connection(&self) -> Result<Connection, IpcCommandError> {
        self.client.connection().map_err(IpcCommandError::from)
    }

    /// Current connection state (also pushed as [`HostEvent::Connection`]).
    pub fn status(&self) -> ConnectionStatus {
        self.client.status()
    }

    pub fn watch_status(&self) -> watch::Receiver<ConnectionStatus> {
        self.client.watch_status()
    }

    /// Agent status and collector health (`Read` tier).
    pub async fn agent_status(&self) -> Result<agent::AgentStatus, IpcCommandError> {
        let response = self
            .connection()?
            .request(&agent::Command::Read(agent::ReadCommand::Status))
            .await?;
        match response {
            agent::Response::Status(status) => Ok(status),
            other => Err(IpcCommandError::Failed {
                message: format!("unexpected agent response: {other:?}"),
            }),
        }
    }

    /// Changes the agent's log level (`Configure` tier; may trigger a polkit
    /// prompt on Linux).
    pub async fn set_log_level(&self, level: agent::LogLevel) -> Result<(), IpcCommandError> {
        self.connection()?
            .request(&agent::Command::Configure(
                agent::ConfigureCommand::SetLogLevel { level },
            ))
            .await?;
        Ok(())
    }

    async fn forward_connection_status(self: Arc<Self>, events: Arc<dyn HostEvents>) {
        let mut status = self.client.watch_status();
        let mut agent_status_task: Option<JoinHandle<()>> = None;
        let mut update_exit_task: Option<JoinHandle<()>> = None;
        let mut outages = OutageTracker::default();
        let mut problems = ProblemLog::default();
        loop {
            let current = status.borrow_and_update().clone();
            events.emit(HostEvent::Connection(current.clone()));
            if let Some(problem) = problems.observe(&current) {
                HostLog::record(format_args!("service: not connected ({problem})"));
            }
            if let Some(report) = outages.observe(&current, Self::now_ms()) {
                if let Ok(connection) = self.connection() {
                    tokio::spawn(Self::report_connection_loss(connection, report));
                }
            }
            // Leave cleanly when the agent starts an update install; only
            // Windows installs replace the running binary.
            if cfg!(windows)
                && current.is_connected()
                && update_exit_task
                    .as_ref()
                    .is_none_or(JoinHandle::is_finished)
            {
                if let Ok(connection) = self.connection() {
                    update_exit_task = Some(tokio::spawn(crate::update_exit::UpdateExit::watch(
                        connection,
                        Arc::clone(&events),
                    )));
                }
            }
            if current.is_connected()
                && agent_status_task
                    .as_ref()
                    .is_none_or(JoinHandle::is_finished)
            {
                if let Ok(connection) = self.connection() {
                    agent_status_task = Some(tokio::spawn(Self::forward_agent_status(
                        connection,
                        Arc::clone(&events),
                    )));
                }
            }
            if status.changed().await.is_err() {
                break;
            }
        }
    }

    fn now_ms() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| {
                i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
            })
    }

    /// Sent once per outage; any rejection (older agent, consent denied, rate
    /// limit) is final.
    async fn report_connection_loss(connection: Connection, report: agent::ConnectionLossReport) {
        let command =
            agent::Command::Configure(agent::ConfigureCommand::ReportConnectionLoss(report));
        if let Err(err) = connection.request(&command).await {
            tracing::debug!(error = %err, "agent did not accept the connection loss report");
        }
    }

    async fn forward_agent_status(connection: Connection, events: Arc<dyn HostEvents>) {
        let topic = agent::Topic::Status {
            interval_ms: AGENT_STATUS_INTERVAL_MS,
        };
        let Ok(mut subscription) = connection.subscribe(&topic).await else {
            return;
        };
        let mut last: Option<agent::AgentStatus> = None;
        while let Some(Ok(agent::Event::Status(status))) = subscription.next().await {
            if !status_changed(last.as_ref(), &status) {
                continue;
            }
            last = Some(status.clone());
            events.emit(HostEvent::Agent(status));
        }
    }
}

/// Whether `next` differs from the last forwarded status in a field a consumer shows. Uptime
/// counts only per whole minute, the resolution the UI displays it at.
fn status_changed(last: Option<&agent::AgentStatus>, next: &agent::AgentStatus) -> bool {
    let Some(last) = last else {
        return true;
    };
    last.agent_version != next.agent_version
        || last.protocol_version != next.protocol_version
        || last.privilege_mode != next.privilege_mode
        || last.paused != next.paused
        || last.collectors != next.collectors
        || last.uptime_secs / 60 != next.uptime_secs / 60
        || next.uptime_secs < last.uptime_secs
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_proto::error::{ErrorCode, RemoteError};

    #[test]
    fn client_errors_map_to_frontend_errors() {
        assert!(matches!(
            IpcCommandError::from(ClientError::NotConnected),
            IpcCommandError::NotConnected
        ));
        let rejected = IpcCommandError::from(ClientError::Remote(RemoteError::new(
            ErrorCode::PermissionDenied,
            "nope",
        )));
        let json = serde_json::to_string(&rejected).unwrap();
        assert_eq!(
            json,
            r#"{"kind":"rejected","code":"PermissionDenied","message":"nope"}"#
        );
    }

    #[test]
    fn a_shipped_build_trusts_only_a_privileged_server_and_ignores_the_override() {
        let installed = &BuildIdentity::INSTALLED;
        assert_eq!(server_trust(installed), ServerTrust::Privileged);
        let endpoint = endpoint(installed, || panic!("the override was read"));
        assert_eq!(endpoint, Endpoint::new(installed.endpoint()));
    }

    #[test]
    fn the_trust_and_override_of_this_build_follow_its_identity() {
        let current = BuildIdentity::current();
        let requested = Endpoint::new("requested");
        let endpoint_used = endpoint(current, || Some("requested".into()));
        assert_eq!(endpoint_used == requested, current.is_dev());
        assert_eq!(
            server_trust(current) == ServerTrust::PrivilegedOrCurrentUser,
            current.is_dev()
        );
        assert_eq!(endpoint(current, || None), Endpoint::platform_default());
    }

    fn status(uptime_secs: u64) -> agent::AgentStatus {
        agent::AgentStatus {
            agent_version: "0.1.0".into(),
            protocol_version: 1,
            uptime_secs,
            privilege_mode: uplink_core::collector::PrivilegeMode::Privileged,
            paused: false,
            collectors: Vec::new(),
        }
    }

    #[test]
    fn an_unchanged_status_is_not_forwarded() {
        let first = status(10);
        assert!(status_changed(None, &first));
        assert!(!status_changed(Some(&first), &status(12)));
        assert!(status_changed(Some(&first), &status(65)));
        assert!(status_changed(Some(&status(100)), &status(5)), "restart");
        let mut paused = status(12);
        paused.paused = true;
        assert!(status_changed(Some(&first), &paused));
    }

    #[test]
    fn connection_status_json_shape_is_stable_for_the_frontend() {
        let json = serde_json::to_string(&ConnectionStatus::Connected {
            protocol_version: 1,
            agent_version: "0.1.0".into(),
        })
        .unwrap();
        assert_eq!(
            json,
            r#"{"state":"connected","protocolVersion":1,"agentVersion":"0.1.0"}"#
        );
    }
}
