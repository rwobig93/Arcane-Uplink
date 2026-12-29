//! Pillar bridge: one typed way to call and subscribe to any pillar, served
//! by the agent while connected and by the in-process fallback otherwise.
//!
//! Subscriptions re-route on mode changes and are removed on unsubscribe,
//! when their owner closes or once their sink is gone.

mod catalog;
mod fallback;
mod router;

use std::sync::Arc;

use async_trait::async_trait;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::watch;
use uplink_core::flatpak::Flatpak;
use uplink_core::tier::PermissionTier;
use uplink_proto::client::{ClientError, Connection};
use uplink_proto::error::RemoteError;

use self::catalog::PillarCatalog;
use self::fallback::FallbackRoute;
use self::router::{PillarRoute, RouteOutcome, RouteSubscription};
pub use self::router::{PillarRouter, RouteMode, SubscriptionSink};
use super::IpcClient;
use crate::events::{HostEvent, HostEvents};

/// Error returned by pillar calls.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PillarError {
    NotConnected,
    /// A change was sent but not answered; it may or may not have been made.
    OutcomeUnknown,
    UnknownPillar {
        pillar: String,
    },
    /// The payload does not match the pillar's generated type.
    BadRequest {
        message: String,
    },
    /// Client-side tier guard: `Configure` and `Act` need the agent.
    TierNotAllowed {
        tier: PermissionTier,
        mode: RouteMode,
    },
    /// Refused by the agent or a fallback collector.
    Rejected {
        code: String,
        message: String,
    },
    Failed {
        message: String,
    },
}

impl From<RemoteError> for PillarError {
    fn from(err: RemoteError) -> Self {
        PillarError::Rejected {
            code: err.code.to_string(),
            message: err.message,
        }
    }
}

impl From<ClientError> for PillarError {
    fn from(err: ClientError) -> Self {
        match err {
            ClientError::NotConnected | ClientError::Disconnected => PillarError::NotConnected,
            ClientError::OutcomeUnknown => PillarError::OutcomeUnknown,
            ClientError::Remote(remote) => remote.into(),
            other => PillarError::Failed {
                message: other.to_string(),
            },
        }
    }
}

/// Reply to a pillar request.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum PillarReply {
    /// `data` is the pillar's generated `Response` JSON.
    Ok { source: RouteMode, data: Value },
    /// The active route cannot serve this command; there is no value.
    Degraded { reason: String },
}

/// One message of a pillar subscription.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PillarMessage {
    /// `data` is the pillar's generated `Event` JSON.
    Event {
        source: RouteMode,
        data: Value,
    },
    Degraded {
        reason: String,
    },
    Error {
        error: PillarError,
    },
}

struct AgentRoute {
    ipc: Arc<IpcClient>,
    catalog: PillarCatalog,
}

impl AgentRoute {
    fn connection(&self) -> Result<Connection, PillarError> {
        self.ipc.connection().map_err(|_| PillarError::NotConnected)
    }
}

#[async_trait]
impl PillarRoute for AgentRoute {
    async fn request(&self, pillar: &str, command: Value) -> Result<RouteOutcome, PillarError> {
        let connection = self.connection()?;
        let entry = self.catalog.get(pillar)?;
        Ok(RouteOutcome::Data(
            entry.agent_request(&connection, command).await?,
        ))
    }

    async fn subscribe(
        &self,
        pillar: &str,
        topic: Value,
    ) -> Result<RouteSubscription, PillarError> {
        let connection = self.connection()?;
        let entry = self.catalog.get(pillar)?;
        Ok(RouteSubscription::Stream(
            entry.agent_subscribe(&connection, topic).await?,
        ))
    }
}

/// Builds the router over the agent client and starts reporting route
/// changes as [`HostEvent::PillarMode`]. Must be called inside a tokio
/// runtime.
pub fn start(ipc: &Arc<IpcClient>, events: Arc<dyn HostEvents>) -> Arc<PillarRouter> {
    let mut status = ipc.watch_status();
    let (connected_tx, connected) = watch::channel(status.borrow().is_connected());
    tokio::spawn(async move {
        while status.changed().await.is_ok() {
            let now = status.borrow_and_update().is_connected();
            connected_tx.send_if_modified(|current| std::mem::replace(current, now) != now);
        }
    });
    let catalog = PillarCatalog::default();
    let agent = Arc::new(AgentRoute {
        ipc: Arc::clone(ipc),
        catalog: catalog.clone(),
    });
    let router = Arc::new(PillarRouter::new(
        catalog,
        agent,
        Arc::new(FallbackRoute::new(Flatpak::is_active())),
        connected,
    ));
    tokio::spawn(Arc::clone(&router).watch_mode(move |mode| {
        events.emit(HostEvent::PillarMode {
            agent: mode == RouteMode::Agent,
        });
    }));
    router
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use uplink_proto::error::ErrorCode;

    use super::*;

    fn json(value: &impl Serialize) -> Value {
        serde_json::to_value(value).unwrap()
    }

    #[test]
    fn wire_shapes_match_the_frontend_mirrors() {
        assert_eq!(
            json(&PillarReply::Ok {
                source: RouteMode::Fallback,
                data: json!(1),
            }),
            json!({ "status": "ok", "source": "fallback", "data": 1 })
        );
        assert_eq!(
            json(&PillarReply::Degraded { reason: "r".into() }),
            json!({ "status": "degraded", "reason": "r" })
        );
        assert_eq!(
            json(&PillarMessage::Error {
                error: PillarError::TierNotAllowed {
                    tier: PermissionTier::Configure,
                    mode: RouteMode::Fallback,
                },
            }),
            json!({
                "kind": "error",
                "error": { "kind": "tierNotAllowed", "tier": "Configure", "mode": "fallback" }
            })
        );
        assert_eq!(
            json(&PillarMessage::Event {
                source: RouteMode::Agent,
                data: json!({ "Snapshot": {} }),
            }),
            json!({ "kind": "event", "source": "agent", "data": { "Snapshot": {} } })
        );
    }

    #[test]
    fn client_errors_map_to_pillar_errors() {
        assert_eq!(
            PillarError::from(ClientError::Disconnected),
            PillarError::NotConnected
        );
        assert_eq!(
            PillarError::from(ClientError::OutcomeUnknown),
            PillarError::OutcomeUnknown
        );
        assert_eq!(
            PillarError::from(ClientError::Remote(RemoteError::new(
                ErrorCode::PermissionDenied,
                "nope"
            ))),
            PillarError::Rejected {
                code: "PermissionDenied".into(),
                message: "nope".into(),
            }
        );
        assert!(matches!(
            PillarError::from(ClientError::Timeout),
            PillarError::Failed { .. }
        ));
    }
}
