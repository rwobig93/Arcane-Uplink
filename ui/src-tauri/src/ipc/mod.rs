//! UI-side IPC client for the privileged agent.
//!
//! - Connects in the background with reconnect-and-backoff
//!   ([`uplink_proto::client::ReconnectingClient`]); the UI never blocks on
//!   or requires the agent (degraded mode when absent).
//! - Events:
//!   - [`EVENT_CONNECTION_STATUS`] (`ipc://connection-status`) - payload
//!     `ConnectionStatus` (`{ state: "connecting" | "connected" |
//!     "disconnected", ... }`), emitted on every change; used for
//!     degraded-mode detection.
//!   - [`EVENT_AGENT_STATUS`] (`agent://status`) - `AgentStatus` pushed while
//!     connected (re-subscribed automatically after reconnects).
//! - Commands: [`ipc_connection_status`], [`agent_status`],
//!   [`agent_set_log_level`].
//!
//! Pillar calls and subscriptions (agent or in-process fallback) go through
//! [`pillars`]; features never need their own Tauri commands.

pub mod pillars;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use uplink_proto::agent;
use uplink_proto::client::{
    Backoff, ClientError, Connection, ConnectionConfig, ConnectionStatus, ReconnectingClient,
};
use uplink_proto::transport::{Endpoint, PlatformTransport, ServerTrust, TransportOptions};

pub const EVENT_CONNECTION_STATUS: &str = "ipc://connection-status";
pub const EVENT_AGENT_STATUS: &str = "agent://status";

const AGENT_STATUS_INTERVAL_MS: u32 = 2_000;

/// Debug builds only: override the endpoint to reach a console-mode agent
/// started with `uplink-agent console --endpoint <path>`.
const ENDPOINT_OVERRIDE_ENV: &str = "ARCANE_UPLINK_ENDPOINT";

/// Managed Tauri state holding the reconnecting client.
pub struct IpcState {
    client: ReconnectingClient,
}

impl IpcState {
    /// The live agent connection, or [`IpcCommandError::NotConnected`].
    pub fn connection(&self) -> Result<Connection, IpcCommandError> {
        self.client.connection().map_err(IpcCommandError::from)
    }
}

/// Error returned to the frontend by IPC-backed commands.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum IpcCommandError {
    /// No agent connection: the UI should fall back to degraded mode.
    NotConnected,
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

fn server_trust() -> ServerTrust {
    if cfg!(debug_assertions) {
        // Allows a console-mode agent running as the developer's own user.
        ServerTrust::PrivilegedOrCurrentUser
    } else {
        ServerTrust::Privileged
    }
}

fn endpoint() -> Endpoint {
    if cfg!(debug_assertions) {
        if let Some(path) = std::env::var_os(ENDPOINT_OVERRIDE_ENV) {
            return Endpoint::new(path);
        }
    }
    Endpoint::platform_default()
}

/// Tauri `setup` hook: starts the client and the event forwarders. Never
/// fails because the agent is missing.
pub fn setup(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let client = tauri::async_runtime::block_on(async {
        ReconnectingClient::spawn(
            PlatformTransport::new(TransportOptions {
                server_trust: server_trust(),
                unix_socket_group: None,
            }),
            endpoint(),
            ConnectionConfig {
                client_name: "uplink-ui".to_string(),
                ..ConnectionConfig::default()
            },
            Backoff::default(),
        )
    });
    let status = client.watch_status();
    pillars::setup(app, client.watch_status());
    app.manage(IpcState { client });
    tauri::async_runtime::spawn(forward_connection_status(app.handle().clone(), status));
    Ok(())
}

async fn forward_connection_status(app: AppHandle, mut status: watch::Receiver<ConnectionStatus>) {
    let mut agent_status_task: Option<JoinHandle<()>> = None;
    #[cfg(windows)]
    let mut update_exit_task: Option<JoinHandle<()>> = None;
    loop {
        let current = status.borrow_and_update().clone();
        if let Err(err) = app.emit(EVENT_CONNECTION_STATUS, &current) {
            tracing_fallback(&format!("failed to emit connection status: {err}"));
        }
        // Leave cleanly when the agent starts an update install (12-3).
        #[cfg(windows)]
        {
            if current.is_connected()
                && update_exit_task
                    .as_ref()
                    .is_none_or(JoinHandle::is_finished)
            {
                update_exit_task = Some(tokio::spawn(crate::update_exit::UpdateExit::watch(
                    app.clone(),
                )));
            }
        }
        if current.is_connected()
            && agent_status_task
                .as_ref()
                .is_none_or(JoinHandle::is_finished)
        {
            agent_status_task = Some(tokio::spawn(forward_agent_status(app.clone())));
        }
        if status.changed().await.is_err() {
            break;
        }
    }
}

async fn forward_agent_status(app: AppHandle) {
    let Ok(connection) = app.state::<IpcState>().connection() else {
        return;
    };
    let topic = agent::Topic::Status {
        interval_ms: AGENT_STATUS_INTERVAL_MS,
    };
    let Ok(mut subscription) = connection.subscribe(&topic).await else {
        return;
    };
    while let Some(Ok(agent::Event::Status(status))) = subscription.next().await {
        if app.emit(EVENT_AGENT_STATUS, &status).is_err() {
            break;
        }
    }
}

fn tracing_fallback(message: &str) {
    eprintln!("uplink-ui ipc: {message}");
}

/// Current agent connection state (also pushed via [`EVENT_CONNECTION_STATUS`]).
#[tauri::command]
pub fn ipc_connection_status(state: State<'_, IpcState>) -> ConnectionStatus {
    state.client.status()
}

/// Agent status and collector health (`Read` tier).
#[tauri::command]
pub async fn agent_status(
    state: State<'_, IpcState>,
) -> Result<agent::AgentStatus, IpcCommandError> {
    let response = state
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
#[tauri::command]
pub async fn agent_set_log_level(
    window: tauri::Window,
    state: State<'_, IpcState>,
    level: agent::LogLevel,
) -> Result<(), IpcCommandError> {
    // Widget windows are read-only (see `widgets/scope.rs`).
    if !crate::widgets::scope::caller_tier_allowed(
        window.label(),
        uplink_core::tier::PermissionTier::Configure,
    ) {
        return Err(IpcCommandError::Rejected {
            code: "PermissionDenied".to_string(),
            message: "widget windows cannot change agent settings".to_string(),
        });
    }
    state
        .connection()?
        .request(&agent::Command::Configure(
            agent::ConfigureCommand::SetLogLevel { level },
        ))
        .await?;
    Ok(())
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
