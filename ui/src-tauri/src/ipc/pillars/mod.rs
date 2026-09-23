//! Pillar bridge: one typed way for the frontend to call and subscribe to any
//! pillar, served by the agent while connected and by the in-process
//! fallback ([`fallback`]) otherwise.
//!
//! - Commands: [`pillar_request`], [`pillar_subscribe`] (Tauri `Channel`
//!   streaming of [`PillarMessage`]), [`pillar_unsubscribe`], [`pillar_mode`].
//! - Event: [`EVENT_PILLAR_MODE`] (`pillar://mode`) - `"agent"` /
//!   `"fallback"` on every agent connect/disconnect.
//! - Subscriptions re-route on mode changes and are removed on unsubscribe,
//!   window destruction or once their channel is gone.

mod catalog;
mod fallback;
mod router;

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use serde::Serialize;
use serde_json::Value;
use tauri::ipc::Channel;
use tauri::{AppHandle, Emitter, Manager, State, Window, WindowEvent};
use tokio::sync::watch;
use uplink_core::tier::PermissionTier;
use uplink_proto::client::{ClientError, Connection, ConnectionStatus};
use uplink_proto::error::RemoteError;

use self::catalog::PillarCatalog;
use self::fallback::FallbackRoute;
pub use self::router::RouteMode;
use self::router::{PillarRoute, PillarRouter, RouteOutcome, RouteSubscription, SubscriptionSink};
use super::IpcState;
use crate::widgets::scope::caller_tier_allowed;

pub const EVENT_PILLAR_MODE: &str = "pillar://mode";

/// Error returned to the frontend by pillar commands.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PillarError {
    NotConnected,
    UnknownPillar {
        pillar: String,
    },
    /// The payload does not match the pillar's generated type.
    BadRequest {
        message: String,
    },
    /// Client-side tier guard: `Configure` and `Act` need the agent (widgets
    /// may only `Read`).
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
            ClientError::Remote(remote) => remote.into(),
            other => PillarError::Failed {
                message: other.to_string(),
            },
        }
    }
}

/// Reply to [`pillar_request`].
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum PillarReply {
    /// `data` is the pillar's generated `Response` JSON.
    Ok { source: RouteMode, data: Value },
    /// The active route cannot serve this command; there is no value.
    Degraded { reason: String },
}

/// One message on a [`pillar_subscribe`] channel.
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
    app: AppHandle,
    catalog: PillarCatalog,
}

impl AgentRoute {
    fn connection(&self) -> Result<Connection, PillarError> {
        self.app
            .state::<IpcState>()
            .connection()
            .map_err(|_| PillarError::NotConnected)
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

struct ChannelSink(Channel<PillarMessage>);

impl SubscriptionSink for ChannelSink {
    fn send(&self, message: PillarMessage) -> bool {
        self.0.send(message).is_ok()
    }
}

/// Sink for host-side (Rust) consumers; `false` from the closure ends the
/// subscription.
struct FnSink<F>(F);

impl<F: Fn(PillarMessage) -> bool + Send + Sync + 'static> SubscriptionSink for FnSink<F> {
    fn send(&self, message: PillarMessage) -> bool {
        (self.0)(message)
    }
}

/// Refuses `Configure`/`Act` from widget windows (see `widgets/scope.rs`) -
/// app commands are not covered by capabilities, so the caller is checked
/// here. Only widget callers pay for the extra decode.
fn guard_caller(
    window: &Window,
    mode: RouteMode,
    tier: impl FnOnce() -> Result<PermissionTier, PillarError>,
) -> Result<(), PillarError> {
    if !crate::widgets::scope::is_widget_label(window.label()) {
        return Ok(());
    }
    let tier = tier()?;
    if caller_tier_allowed(window.label(), tier) {
        Ok(())
    } else {
        Err(PillarError::TierNotAllowed { tier, mode })
    }
}

/// Managed Tauri state for the pillar bridge.
pub struct PillarState {
    router: Arc<PillarRouter>,
    watched_windows: Arc<Mutex<HashSet<String>>>,
}

impl PillarState {
    /// Subscribes a host-side consumer (no webview channel), e.g. the widget
    /// snapshot broadcast. Must be called inside the async runtime. `owner`
    /// must not be a window label, or that window's close would end it.
    pub fn subscribe_host(
        &self,
        owner: &str,
        pillar: &str,
        topic: Value,
        sink: impl Fn(PillarMessage) -> bool + Send + Sync + 'static,
    ) -> Result<u64, PillarError> {
        self.router.subscribe(owner, pillar, topic, FnSink(sink))
    }

    /// Ends a [`Self::subscribe_host`] subscription; `false` when not active.
    pub fn unsubscribe_host(&self, id: u64) -> bool {
        self.router.unsubscribe(id)
    }

    /// Sends one command on behalf of the host itself (no webview), e.g. the
    /// widget sparkline seed's history reads. Tier rules are the router's, the
    /// same as for [`pillar_request`]; there is no caller window to check.
    pub async fn request_host(
        &self,
        pillar: &str,
        command: Value,
    ) -> Result<PillarReply, PillarError> {
        self.router.request(pillar, command).await
    }

    /// Drops a window's subscriptions once it is destroyed (hooked once per label).
    fn watch_window(&self, window: &Window) {
        let label = window.label().to_string();
        let watched = Arc::clone(&self.watched_windows);
        if !watched
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(label.clone())
        {
            return;
        }
        let router = Arc::clone(&self.router);
        window.on_window_event(move |event| {
            if matches!(event, WindowEvent::Destroyed) {
                router.close_owner(&label);
                watched
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&label);
            }
        });
    }
}

/// Called from [`super::setup`] with the agent connection status.
pub fn setup(app: &mut tauri::App, mut status: watch::Receiver<ConnectionStatus>) {
    let (connected_tx, connected) = watch::channel(status.borrow().is_connected());
    tauri::async_runtime::spawn(async move {
        while status.changed().await.is_ok() {
            let now = status.borrow_and_update().is_connected();
            connected_tx.send_if_modified(|current| std::mem::replace(current, now) != now);
        }
    });
    let catalog = PillarCatalog::default();
    let agent = Arc::new(AgentRoute {
        app: app.handle().clone(),
        catalog: catalog.clone(),
    });
    let router = Arc::new(PillarRouter::new(
        catalog,
        agent,
        Arc::new(FallbackRoute::default()),
        connected,
    ));
    let handle = app.handle().clone();
    tauri::async_runtime::spawn(Arc::clone(&router).watch_mode(move |mode| {
        let _ = handle.emit(EVENT_PILLAR_MODE, mode);
    }));
    app.manage(PillarState {
        router,
        watched_windows: Arc::default(),
    });
}

/// Sends one command (`command` is the pillar's generated `Command` JSON).
#[tauri::command]
pub async fn pillar_request(
    window: Window,
    state: State<'_, PillarState>,
    pillar: String,
    command: Value,
) -> Result<PillarReply, PillarError> {
    guard_caller(&window, state.router.mode(), || {
        state.router.command_tier(&pillar, &command)
    })?;
    state.router.request(&pillar, command).await
}

/// Streams `topic` (the pillar's generated `Topic` JSON) into `on_event`;
/// returns the subscription id.
#[tauri::command]
pub async fn pillar_subscribe(
    window: Window,
    state: State<'_, PillarState>,
    pillar: String,
    topic: Value,
    on_event: Channel<PillarMessage>,
) -> Result<u64, PillarError> {
    guard_caller(&window, state.router.mode(), || {
        state.router.topic_tier(&pillar, &topic)
    })?;
    let id = state
        .router
        .subscribe(window.label(), &pillar, topic, ChannelSink(on_event))?;
    state.watch_window(&window);
    Ok(id)
}

/// `false` when `id` was not active.
#[tauri::command]
pub fn pillar_unsubscribe(state: State<'_, PillarState>, id: u64) -> bool {
    state.router.unsubscribe(id)
}

/// Current route (also pushed via [`EVENT_PILLAR_MODE`]).
#[tauri::command]
pub fn pillar_mode(state: State<'_, PillarState>) -> RouteMode {
    state.router.mode()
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
