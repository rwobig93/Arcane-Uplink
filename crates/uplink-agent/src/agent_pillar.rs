//! Built-in `agent` pillar: status + collector health (Read), log level,
//! local REST API configuration, storage, GeoIP downloads and restart
//! (Configure) and periodic status pushes.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::sync::mpsc;
use uplink_core::collector::{CollectorRegistry, PrivilegeMode};
use uplink_proto::agent::{
    AgentStatus, CollectorStatus, Command, ConfigureCommand, Event, GeoIpView, LocalApiToken,
    LogLevel, ReadCommand, Response, StorageSettings, Topic, MIN_STATUS_INTERVAL_MS,
};
use uplink_proto::error::{ErrorCode, RemoteError};

use crate::authz::{AuthzDecision, ConsentGate};
use crate::dispatch::{PillarService, RequestContext};
use crate::local_api::control::{LocalApiControl, UnavailableLocalApi};
use crate::shutdown::{ShutdownControl, StopReason};

/// How long `Restart` waits after replying before it requests the stop, so
/// the reply reaches the caller before the connection closes.
pub const RESTART_DELAY: Duration = Duration::from_millis(500);

/// Runtime log verbosity control (implemented by [`crate::logging`]).
pub trait LogControl: Send + Sync + 'static {
    fn set_level(&self, level: LogLevel) -> Result<(), String>;
}

/// No-op log control for embedders that manage logging themselves.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoLogControl;

impl LogControl for NoLogControl {
    fn set_level(&self, _level: LogLevel) -> Result<(), String> {
        Ok(())
    }
}

/// The pillar's handle on the persisted history retention settings
/// (implemented by `runtime::config::StorageSettingsCell`).
#[async_trait]
pub trait StorageControl: Send + Sync + 'static {
    async fn view(&self) -> Result<StorageSettings, String>;

    /// Validates, persists and applies `settings`; the agent runs a
    /// retention pass promptly afterwards.
    async fn set(&self, settings: StorageSettings) -> Result<StorageSettings, String>;
}

/// Default for hosts that wire no retention settings: reads and writes are
/// refused.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailableStorage;

const STORAGE_UNAVAILABLE: &str = "this agent host has no storage settings wired";

#[async_trait]
impl StorageControl for UnavailableStorage {
    async fn view(&self) -> Result<StorageSettings, String> {
        Err(STORAGE_UNAVAILABLE.to_string())
    }

    async fn set(&self, _settings: StorageSettings) -> Result<StorageSettings, String> {
        Err(STORAGE_UNAVAILABLE.to_string())
    }
}

/// The pillar's handle on the GeoIP database downloads (implemented by
/// `runtime::geoip_provisioner::GeoIpControlService`).
#[async_trait]
pub trait GeoIpControl: Send + Sync + 'static {
    fn view(&self) -> Result<GeoIpView, RemoteError>;

    /// Persists the unattended download setting, then applies it.
    async fn set_download(&self, enabled: bool) -> Result<GeoIpView, RemoteError>;

    /// Starts a download in the background and returns at once with the
    /// status `Updating`.
    fn refresh(&self) -> Result<GeoIpView, RemoteError>;
}

/// Default for hosts that wire no GeoIP provisioner: every command is
/// refused as unimplemented.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailableGeoIp;

impl UnavailableGeoIp {
    fn refused() -> RemoteError {
        RemoteError::new(
            ErrorCode::Unimplemented,
            "this agent host does not manage GeoIP databases",
        )
    }
}

#[async_trait]
impl GeoIpControl for UnavailableGeoIp {
    fn view(&self) -> Result<GeoIpView, RemoteError> {
        Err(Self::refused())
    }

    async fn set_download(&self, _enabled: bool) -> Result<GeoIpView, RemoteError> {
        Err(Self::refused())
    }

    fn refresh(&self) -> Result<GeoIpView, RemoteError> {
        Err(Self::refused())
    }
}

/// Receives agent lifecycle transitions as they happen; the events adapter
/// implements it so the pillar carries no event logic.
pub trait ServiceLifecycle: Send + Sync + 'static {
    /// The agent entered (`true`) or left (`false`) the paused state.
    fn paused_changed(&self, paused: bool);
}

/// Shared agent state observable over IPC.
pub struct AgentState {
    started: Instant,
    registry: Arc<CollectorRegistry>,
    privilege_mode: PrivilegeMode,
    paused: AtomicBool,
    lifecycle: OnceLock<Arc<dyn ServiceLifecycle>>,
}

impl AgentState {
    pub fn new(registry: Arc<CollectorRegistry>, privilege_mode: PrivilegeMode) -> Self {
        Self {
            started: Instant::now(),
            registry,
            privilege_mode,
            paused: AtomicBool::new(false),
            lifecycle: OnceLock::new(),
        }
    }

    pub fn registry(&self) -> &Arc<CollectorRegistry> {
        &self.registry
    }

    /// Wires the lifecycle sink; the first one wins.
    pub fn set_lifecycle(&self, lifecycle: Arc<dyn ServiceLifecycle>) {
        let _ = self.lifecycle.set(lifecycle);
    }

    pub fn set_paused(&self, paused: bool) {
        let was = self.paused.swap(paused, Ordering::SeqCst);
        if was != paused {
            if let Some(lifecycle) = self.lifecycle.get() {
                lifecycle.paused_changed(paused);
            }
        }
    }

    pub fn status(&self, protocol_version: u16) -> AgentStatus {
        AgentStatus {
            agent_version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_version,
            uptime_secs: self.started.elapsed().as_secs(),
            privilege_mode: self.privilege_mode,
            paused: self.paused.load(Ordering::SeqCst),
            collectors: self
                .registry
                .health_snapshot()
                .into_iter()
                .map(|(name, health)| CollectorStatus { name, health })
                .collect(),
        }
    }
}

pub struct AgentPillarService {
    state: Arc<AgentState>,
    log_control: Arc<dyn LogControl>,
    local_api: Arc<dyn LocalApiControl>,
    storage: Arc<dyn StorageControl>,
    geoip: Arc<dyn GeoIpControl>,
    shutdown: Option<Arc<dyn ShutdownControl>>,
}

impl AgentPillarService {
    /// Without [`Self::with_local_api`] the local API reports as unavailable
    /// and every change to it is refused, so a host that wires nothing can
    /// never appear to have one enabled.
    pub fn new(state: Arc<AgentState>, log_control: Arc<dyn LogControl>) -> Self {
        Self {
            state,
            log_control,
            local_api: Arc::new(UnavailableLocalApi),
            storage: Arc::new(UnavailableStorage),
            geoip: Arc::new(UnavailableGeoIp),
            shutdown: None,
        }
    }

    pub fn with_local_api(mut self, local_api: Arc<dyn LocalApiControl>) -> Self {
        self.local_api = local_api;
        self
    }

    pub fn with_storage(mut self, storage: Arc<dyn StorageControl>) -> Self {
        self.storage = storage;
        self
    }

    pub fn with_geoip(mut self, geoip: Arc<dyn GeoIpControl>) -> Self {
        self.geoip = geoip;
        self
    }

    /// Wires the host's stop hook. Without it `Restart` is refused, because
    /// nothing would act on the request.
    pub fn with_shutdown(mut self, shutdown: Arc<dyn ShutdownControl>) -> Self {
        self.shutdown = Some(shutdown);
        self
    }

    fn denied(reason: String) -> RemoteError {
        RemoteError::new(ErrorCode::PermissionDenied, reason)
    }

    fn failed(reason: String) -> RemoteError {
        RemoteError::new(ErrorCode::Internal, reason)
    }

    /// Runs one `Configure` command. The consent gate has already passed.
    async fn configure(
        &self,
        command: ConfigureCommand,
        ctx: &RequestContext,
    ) -> Result<Response, RemoteError> {
        match command {
            ConfigureCommand::SetLogLevel { level } => {
                self.log_control.set_level(level).map_err(Self::failed)?;
                tracing::info!(peer = %ctx.peer, ?level, "log level changed over ipc");
                Ok(Response::Ack)
            }
            ConfigureCommand::SetLocalApi(config) => {
                let view = self
                    .local_api
                    .set_config(config)
                    .await
                    .map_err(Self::failed)?;
                // Logs the decision, never the token.
                tracing::info!(
                    peer = %ctx.peer,
                    enabled = view.config.enabled,
                    port = view.config.port,
                    listening = view.listening,
                    "local api configuration changed over ipc"
                );
                Ok(Response::LocalApi(view))
            }
            ConfigureCommand::RotateLocalApiToken => {
                let token = self.local_api.rotate_token().await.map_err(Self::failed)?;
                tracing::info!(peer = %ctx.peer, "local api token rotated over ipc");
                // The one and only time a token crosses the IPC boundary.
                Ok(Response::LocalApiToken(LocalApiToken(token)))
            }
            ConfigureCommand::SetStorage(settings) => {
                settings.validate()?;
                let stored = self.storage.set(settings).await.map_err(Self::failed)?;
                tracing::info!(peer = %ctx.peer, ?stored, "storage settings changed over ipc");
                Ok(Response::Storage(stored))
            }
            ConfigureCommand::Restart => {
                let Some(shutdown) = self.shutdown.clone() else {
                    return Err(RemoteError::new(
                        ErrorCode::Unimplemented,
                        "this agent host cannot restart itself",
                    ));
                };
                tracing::warn!(peer = %ctx.peer, "agent restart requested over ipc");
                tokio::spawn(async move {
                    tokio::time::sleep(RESTART_DELAY).await;
                    shutdown.request_stop(StopReason::Restart);
                });
                Ok(Response::Ack)
            }
            ConfigureCommand::SetGeoipDownload { enabled } => {
                let view = self.geoip.set_download(enabled).await?;
                tracing::info!(peer = %ctx.peer, enabled, "geoip download setting changed over ipc");
                Ok(Response::Geoip(view))
            }
            ConfigureCommand::RefreshGeoip => {
                let view = self.geoip.refresh()?;
                tracing::info!(peer = %ctx.peer, "geoip refresh requested over ipc");
                Ok(Response::Geoip(view))
            }
            ConfigureCommand::ReportConnectionLoss(_) => Err(RemoteError::new(
                ErrorCode::Unimplemented,
                "connection loss reports are not handled by this agent",
            )),
        }
    }
}

#[async_trait]
impl PillarService for AgentPillarService {
    type Command = Command;
    type Topic = Topic;

    async fn handle(
        &self,
        command: Command,
        ctx: &RequestContext,
    ) -> Result<Response, RemoteError> {
        match command {
            Command::Read(ReadCommand::Status) => {
                Ok(Response::Status(self.state.status(ctx.protocol_version)))
            }
            Command::Read(ReadCommand::LocalApi) => {
                Ok(Response::LocalApi(self.local_api.view().await))
            }
            Command::Read(ReadCommand::Storage) => Ok(Response::Storage(
                self.storage.view().await.map_err(Self::failed)?,
            )),
            Command::Read(ReadCommand::Geoip) => Ok(Response::Geoip(self.geoip.view()?)),
            Command::Configure(command) => {
                // Second, narrower gate than the tier check: on Windows the
                // commands that make the LocalSystem agent listen (the local
                // REST API and its token) are `Privileged` and need an
                // elevated token.
                if let AuthzDecision::Deny { reason } =
                    ConsentGate::check_command(&ctx.peer, &command)
                {
                    return Err(Self::denied(reason));
                }
                self.configure(command, ctx).await
            }
        }
    }

    async fn subscribe(
        &self,
        topic: Topic,
        ctx: &RequestContext,
    ) -> Result<mpsc::Receiver<Event>, RemoteError> {
        let Topic::Status { interval_ms } = topic;
        let interval = Duration::from_millis(u64::from(interval_ms.max(MIN_STATUS_INTERVAL_MS)));
        let (tx, rx) = mpsc::channel(4);
        let state = Arc::clone(&self.state);
        let version = ctx.protocol_version;
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                if tx.send(Event::Status(state.status(version))).await.is_err() {
                    break;
                }
            }
        });
        Ok(rx)
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::transport::{PeerCredentials, WindowsPeer};

    use super::*;
    use crate::shutdown::{ShutdownSignal, RESTART_EXIT_CODE};

    fn pillar() -> AgentPillarService {
        AgentPillarService::new(
            Arc::new(AgentState::new(
                Arc::new(CollectorRegistry::new()),
                PrivilegeMode::Degraded,
            )),
            Arc::new(NoLogControl),
        )
    }

    /// An unelevated interactive Windows user: `Restart` is `LocalSetting`,
    /// so it needs no elevation.
    fn unelevated_ctx() -> RequestContext {
        RequestContext {
            peer: PeerCredentials::Windows(WindowsPeer {
                pid: 4242,
                user_sid: "S-1-5-21-1-2-3-1001".into(),
                is_local_system: false,
                is_elevated_admin: false,
                is_interactive: true,
            }),
            protocol_version: uplink_proto::handshake::PROTOCOL_VERSION,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn restart_replies_first_then_requests_a_restart_stop() {
        let signal = ShutdownSignal::new();
        let pillar = pillar().with_shutdown(Arc::new(signal.clone()));
        let started = tokio::time::Instant::now();

        let response = pillar
            .handle(
                Command::Configure(ConfigureCommand::Restart),
                &unelevated_ctx(),
            )
            .await
            .expect("an unelevated interactive caller may restart the agent");
        assert_eq!(response, Response::Ack);
        assert_eq!(
            signal.requested(),
            None,
            "the stop must not be requested before the reply is sent"
        );

        let reason = tokio::time::timeout(Duration::from_secs(5), signal.wait())
            .await
            .expect("the stop is requested after the delay");
        assert_eq!(reason, StopReason::Restart);
        assert_eq!(reason.exit_code(), RESTART_EXIT_CODE);
        assert_eq!(RESTART_EXIT_CODE, 75);
        assert!(started.elapsed() >= RESTART_DELAY);
    }

    /// Records the download setting; a refresh reports `Updating`.
    #[derive(Default)]
    struct FakeGeoIp {
        enabled: AtomicBool,
        refreshes: std::sync::atomic::AtomicUsize,
    }

    impl FakeGeoIp {
        fn current(&self, status: uplink_proto::network::GeoIpStatus) -> GeoIpView {
            GeoIpView {
                download_enabled: self.enabled.load(Ordering::SeqCst),
                status,
            }
        }
    }

    #[async_trait]
    impl GeoIpControl for FakeGeoIp {
        fn view(&self) -> Result<GeoIpView, RemoteError> {
            Ok(self.current(Default::default()))
        }

        async fn set_download(&self, enabled: bool) -> Result<GeoIpView, RemoteError> {
            self.enabled.store(enabled, Ordering::SeqCst);
            self.view()
        }

        fn refresh(&self) -> Result<GeoIpView, RemoteError> {
            self.refreshes.fetch_add(1, Ordering::SeqCst);
            Ok(self.current(uplink_proto::network::GeoIpStatus::Updating))
        }
    }

    #[tokio::test]
    async fn an_unelevated_user_may_switch_geoip_downloads_and_refresh() {
        let geoip = Arc::new(FakeGeoIp::default());
        let pillar = pillar().with_geoip(geoip.clone());
        let ctx = unelevated_ctx();

        for enabled in [false, true] {
            let response = pillar
                .handle(
                    Command::Configure(ConfigureCommand::SetGeoipDownload { enabled }),
                    &ctx,
                )
                .await
                .expect("the download setting is a local setting");
            let Response::Geoip(view) = response else {
                panic!("expected the geoip view, got {response:?}");
            };
            assert_eq!(view.download_enabled, enabled);
        }

        let response = pillar
            .handle(Command::Configure(ConfigureCommand::RefreshGeoip), &ctx)
            .await
            .expect("a refresh is a local setting");
        assert_eq!(
            response,
            Response::Geoip(GeoIpView {
                download_enabled: true,
                status: uplink_proto::network::GeoIpStatus::Updating,
            })
        );
        assert_eq!(geoip.refreshes.load(Ordering::SeqCst), 1);
        let read = pillar
            .handle(Command::Read(ReadCommand::Geoip), &ctx)
            .await
            .unwrap();
        assert!(matches!(read, Response::Geoip(view) if view.download_enabled));
    }

    #[tokio::test]
    async fn geoip_commands_without_a_provisioner_are_unimplemented() {
        let ctx = unelevated_ctx();
        for command in [
            Command::Read(ReadCommand::Geoip),
            Command::Configure(ConfigureCommand::SetGeoipDownload { enabled: false }),
            Command::Configure(ConfigureCommand::RefreshGeoip),
        ] {
            let err = pillar().handle(command, &ctx).await.unwrap_err();
            assert_eq!(err.code, ErrorCode::Unimplemented);
        }
    }

    #[tokio::test]
    async fn restart_without_a_stop_hook_is_refused() {
        let err = pillar()
            .handle(
                Command::Configure(ConfigureCommand::Restart),
                &unelevated_ctx(),
            )
            .await
            .expect_err("nothing would act on the request");
        assert_eq!(err.code, ErrorCode::Unimplemented);
    }
}
