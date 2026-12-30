//! Built-in `agent` pillar: status + collector health (Read), log level,
//! local REST API configuration, storage, database compaction, GeoIP
//! downloads, the proxy, the disk health setup, restart and app connection
//! loss reports (Configure) and periodic status pushes.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::sync::mpsc;
use uplink_core::collector::{CollectorRegistry, PrivilegeMode};
use uplink_proto::agent::{
    AgentStatus, CollectorStatus, Command, CompactionView, ConfigureCommand, DiskHealthSetupView,
    Event, GeoIpView, LocalApiToken, LogLevel, ProxyChange, ProxyTest, ProxyView, ReadCommand,
    Response, StorageSettings, Topic, MIN_STATUS_INTERVAL_MS,
};
use uplink_proto::error::{ErrorCode, RemoteError};

use crate::authz::{AuthzDecision, ConsentGate};
use crate::connection_loss::{Admission, ConnectionLossGate, ConnectionOutage};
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

/// The pillar's handle on database compaction (implemented by
/// `runtime::compaction::StoreCompaction`).
#[async_trait]
pub trait CompactionControl: Send + Sync + 'static {
    async fn view(&self) -> Result<CompactionView, RemoteError>;

    /// Starts a compaction in the background, or joins the one running, and
    /// returns at once with it running.
    async fn start(&self) -> Result<CompactionView, RemoteError>;
}

/// Default for hosts that wire no store: every command is refused as
/// unimplemented.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailableCompaction;

impl UnavailableCompaction {
    fn refused() -> RemoteError {
        RemoteError::new(
            ErrorCode::Unimplemented,
            "this agent host does not compact a database",
        )
    }
}

#[async_trait]
impl CompactionControl for UnavailableCompaction {
    async fn view(&self) -> Result<CompactionView, RemoteError> {
        Err(Self::refused())
    }

    async fn start(&self) -> Result<CompactionView, RemoteError> {
        Err(Self::refused())
    }
}

/// The pillar's handle on the disk health setup (implemented by
/// `disk_setup::control::DiskHealthSetup`).
#[async_trait]
pub trait DiskHealthSetupControl: Send + Sync + 'static {
    async fn view(&self) -> Result<DiskHealthSetupView, RemoteError>;

    /// Starts the setup in the background when something is missing and
    /// nothing blocks it, and returns at once.
    async fn start(&self) -> Result<DiskHealthSetupView, RemoteError>;
}

/// Default for hosts without disk health: every command is refused as
/// unimplemented.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailableDiskHealthSetup;

impl UnavailableDiskHealthSetup {
    fn refused() -> RemoteError {
        RemoteError::new(
            ErrorCode::Unimplemented,
            "this agent host does not set up disk health",
        )
    }
}

#[async_trait]
impl DiskHealthSetupControl for UnavailableDiskHealthSetup {
    async fn view(&self) -> Result<DiskHealthSetupView, RemoteError> {
        Err(Self::refused())
    }

    async fn start(&self) -> Result<DiskHealthSetupView, RemoteError> {
        Err(Self::refused())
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

/// The pillar's handle on the proxy setting (implemented by
/// `runtime::proxy::ProxyService`). Nothing here returns the stored user name
/// or password, and no error may contain them.
#[async_trait]
pub trait ProxyControl: Send + Sync + 'static {
    async fn view(&self) -> Result<ProxyView, RemoteError>;

    /// Validates, stores and applies `change`; the next request uses it.
    async fn set(&self, change: ProxyChange) -> Result<ProxyView, RemoteError>;

    /// Requests the fixed update address with the saved setting.
    async fn test(&self) -> Result<ProxyTest, RemoteError>;
}

/// Default for hosts that wire no proxy setting: every command is refused as
/// unimplemented.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailableProxy;

impl UnavailableProxy {
    fn refused() -> RemoteError {
        RemoteError::new(
            ErrorCode::Unimplemented,
            "this agent host has no proxy setting",
        )
    }
}

#[async_trait]
impl ProxyControl for UnavailableProxy {
    async fn view(&self) -> Result<ProxyView, RemoteError> {
        Err(Self::refused())
    }

    async fn set(&self, _change: ProxyChange) -> Result<ProxyView, RemoteError> {
        Err(Self::refused())
    }

    async fn test(&self) -> Result<ProxyTest, RemoteError> {
        Err(Self::refused())
    }
}

/// Receives agent lifecycle transitions as they happen; the events adapter
/// implements it so the pillar carries no event logic.
pub trait ServiceLifecycle: Send + Sync + 'static {
    /// The agent entered (`true`) or left (`false`) the paused state.
    fn paused_changed(&self, paused: bool);

    /// An app's lost connection that [`ConnectionLossGate`] accepted.
    fn connection_lost(&self, outage: ConnectionOutage);
}

/// Shared agent state observable over IPC.
pub struct AgentState {
    started: Instant,
    started_at_ms: i64,
    registry: Arc<CollectorRegistry>,
    privilege_mode: PrivilegeMode,
    paused: AtomicBool,
    lifecycle: OnceLock<Arc<dyn ServiceLifecycle>>,
}

impl AgentState {
    pub fn new(registry: Arc<CollectorRegistry>, privilege_mode: PrivilegeMode) -> Self {
        Self {
            started: Instant::now(),
            started_at_ms: uplink_core::time::now_unix_ms(),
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

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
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
    connection_loss: ConnectionLossGate,
    compaction: Arc<dyn CompactionControl>,
    proxy: Arc<dyn ProxyControl>,
    disk_health_setup: Arc<dyn DiskHealthSetupControl>,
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
            connection_loss: ConnectionLossGate::new(),
            compaction: Arc::new(UnavailableCompaction),
            proxy: Arc::new(UnavailableProxy),
            disk_health_setup: Arc::new(UnavailableDiskHealthSetup),
        }
    }

    pub fn with_disk_health_setup(mut self, setup: Arc<dyn DiskHealthSetupControl>) -> Self {
        self.disk_health_setup = setup;
        self
    }

    pub fn with_proxy(mut self, proxy: Arc<dyn ProxyControl>) -> Self {
        self.proxy = proxy;
        self
    }

    pub fn with_compaction(mut self, compaction: Arc<dyn CompactionControl>) -> Self {
        self.compaction = compaction;
        self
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
            ConfigureCommand::ReportConnectionLoss(report) => {
                let Some(lifecycle) = self.state.lifecycle.get() else {
                    return Err(RemoteError::new(
                        ErrorCode::Unimplemented,
                        "this agent host records no service events",
                    ));
                };
                let admission = self.connection_loss.admit(
                    report,
                    uplink_core::time::now_unix_ms(),
                    Instant::now(),
                    self.state.started_at_ms,
                )?;
                // The peer goes to the log only; the event never names the
                // reporting user.
                match admission {
                    Admission::Accept(outage) => {
                        tracing::info!(
                            peer = %ctx.peer,
                            reason = ?outage.reason,
                            duration_ms = outage.duration_ms(),
                            "connection loss reported over ipc"
                        );
                        lifecycle.connection_lost(outage);
                    }
                    dropped => {
                        tracing::debug!(peer = %ctx.peer, ?dropped, "connection loss report not recorded");
                    }
                }
                Ok(Response::Ack)
            }
            ConfigureCommand::CompactStore => {
                let view = self.compaction.start().await?;
                tracing::info!(peer = %ctx.peer, "database compaction requested over ipc");
                Ok(Response::Compaction(view))
            }
            ConfigureCommand::SetProxy(change) => {
                // On a task of its own, because a caller that disconnects
                // would otherwise stop it between storing and applying.
                let proxy = Arc::clone(&self.proxy);
                let view = tokio::spawn(async move { proxy.set(change).await })
                    .await
                    .map_err(|_| Self::failed("the proxy setting was not applied".into()))??;
                tracing::info!(
                    peer = %ctx.peer,
                    mode = ?view.config.mode,
                    address = %view.config.address,
                    signs_in = view.username_set,
                    "proxy setting changed over ipc"
                );
                Ok(Response::Proxy(view))
            }
            ConfigureCommand::TestProxy => {
                let test = self.proxy.test().await?;
                tracing::info!(peer = %ctx.peer, ?test, "proxy tested over ipc");
                Ok(Response::ProxyTest(test))
            }
            ConfigureCommand::SetUpDiskHealth => {
                let view = self.disk_health_setup.start().await?;
                tracing::info!(peer = %ctx.peer, ?view, "disk health setup requested over ipc");
                Ok(Response::DiskHealthSetup(view))
            }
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
            Command::Read(ReadCommand::Compaction) => {
                Ok(Response::Compaction(self.compaction.view().await?))
            }
            Command::Read(ReadCommand::Proxy) => Ok(Response::Proxy(self.proxy.view().await?)),
            Command::Read(ReadCommand::DiskHealthSetup) => Ok(Response::DiskHealthSetup(
                self.disk_health_setup.view().await?,
            )),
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

    #[derive(Default)]
    struct FakeCompaction {
        starts: std::sync::atomic::AtomicUsize,
    }

    #[async_trait]
    impl CompactionControl for FakeCompaction {
        async fn view(&self) -> Result<CompactionView, RemoteError> {
            Ok(CompactionView {
                reclaims_free_space: self.starts.load(Ordering::SeqCst) > 0,
                ..CompactionView::default()
            })
        }

        async fn start(&self) -> Result<CompactionView, RemoteError> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            Ok(CompactionView {
                running: Some(uplink_proto::agent::CompactionProgress {
                    phase: uplink_proto::agent::CompactionPhase::Waiting,
                    started_at_ms: 1,
                }),
                ..CompactionView::default()
            })
        }
    }

    fn elevated_ctx() -> RequestContext {
        RequestContext {
            peer: PeerCredentials::Windows(WindowsPeer {
                pid: 4242,
                user_sid: "S-1-5-21-1-2-3-1001".into(),
                is_local_system: false,
                is_elevated_admin: true,
                is_interactive: true,
            }),
            protocol_version: uplink_proto::handshake::PROTOCOL_VERSION,
        }
    }

    #[tokio::test]
    async fn compaction_is_read_by_anyone_and_started_only_with_elevation() {
        let compaction = Arc::new(FakeCompaction::default());
        let pillar = pillar().with_compaction(compaction.clone());

        let read = pillar
            .handle(Command::Read(ReadCommand::Compaction), &unelevated_ctx())
            .await
            .expect("reading the state is a plain read");
        assert!(matches!(read, Response::Compaction(view) if view.running.is_none()));

        let err = pillar
            .handle(
                Command::Configure(ConfigureCommand::CompactStore),
                &unelevated_ctx(),
            )
            .await
            .expect_err("compacting holds every user's history writes");
        assert_eq!(err.code, ErrorCode::PermissionDenied);
        assert_eq!(compaction.starts.load(Ordering::SeqCst), 0);

        let started = pillar
            .handle(
                Command::Configure(ConfigureCommand::CompactStore),
                &elevated_ctx(),
            )
            .await
            .expect("an elevated user may compact");
        assert!(matches!(started, Response::Compaction(view) if view.running.is_some()));
        assert_eq!(compaction.starts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn compaction_without_a_store_is_unimplemented() {
        for command in [
            Command::Read(ReadCommand::Compaction),
            Command::Configure(ConfigureCommand::CompactStore),
        ] {
            let err = pillar().handle(command, &elevated_ctx()).await.unwrap_err();
            assert_eq!(err.code, ErrorCode::Unimplemented);
        }
    }

    #[derive(Default)]
    struct FakeDiskHealthSetup {
        starts: std::sync::atomic::AtomicUsize,
    }

    #[async_trait]
    impl DiskHealthSetupControl for FakeDiskHealthSetup {
        async fn view(&self) -> Result<DiskHealthSetupView, RemoteError> {
            Ok(DiskHealthSetupView {
                install_tool: true,
                running: self.starts.load(Ordering::SeqCst) > 0,
                ..DiskHealthSetupView::default()
            })
        }

        async fn start(&self) -> Result<DiskHealthSetupView, RemoteError> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            self.view().await
        }
    }

    #[tokio::test]
    async fn the_disk_health_setup_starts_only_with_elevation() {
        let setup = Arc::new(FakeDiskHealthSetup::default());
        let pillar = pillar().with_disk_health_setup(setup.clone());
        let start = || Command::Configure(ConfigureCommand::SetUpDiskHealth);

        let read = Command::Read(ReadCommand::DiskHealthSetup);
        let read = pillar.handle(read, &unelevated_ctx()).await.unwrap();
        assert!(matches!(read, Response::DiskHealthSetup(view) if !view.running));

        let refused = pillar.handle(start(), &unelevated_ctx()).await;
        assert_eq!(refused.unwrap_err().code, ErrorCode::PermissionDenied);
        assert_eq!(setup.starts.load(Ordering::SeqCst), 0);

        let started = pillar.handle(start(), &elevated_ctx()).await.unwrap();
        assert!(matches!(started, Response::DiskHealthSetup(view) if view.running));
    }

    #[tokio::test]
    async fn a_host_without_disk_health_has_no_setup() {
        for command in [
            Command::Read(ReadCommand::DiskHealthSetup),
            Command::Configure(ConfigureCommand::SetUpDiskHealth),
        ] {
            let err = pillar().handle(command, &elevated_ctx()).await.unwrap_err();
            assert_eq!(err.code, ErrorCode::Unimplemented);
        }
    }

    #[derive(Default)]
    struct RecordingLifecycle {
        outages: std::sync::Mutex<Vec<ConnectionOutage>>,
    }

    impl RecordingLifecycle {
        fn outages(&self) -> Vec<ConnectionOutage> {
            self.outages.lock().unwrap().clone()
        }
    }

    impl ServiceLifecycle for RecordingLifecycle {
        fn paused_changed(&self, _paused: bool) {}

        fn connection_lost(&self, outage: ConnectionOutage) {
            self.outages.lock().unwrap().push(outage);
        }
    }

    /// A pillar whose agent started at `started_at_ms`, recording accepted
    /// outages.
    fn reporting_pillar(started_at_ms: i64) -> (AgentPillarService, Arc<RecordingLifecycle>) {
        let mut state =
            AgentState::new(Arc::new(CollectorRegistry::new()), PrivilegeMode::Degraded);
        state.started_at_ms = started_at_ms;
        let lifecycle = Arc::new(RecordingLifecycle::default());
        state.set_lifecycle(lifecycle.clone());
        let pillar = AgentPillarService::new(Arc::new(state), Arc::new(NoLogControl));
        (pillar, lifecycle)
    }

    fn report_command(lost_at_ms: i64, restored_at_ms: i64) -> Command {
        Command::Configure(ConfigureCommand::ReportConnectionLoss(
            uplink_proto::agent::ConnectionLossReport {
                lost_at_ms,
                restored_at_ms,
                reason: uplink_proto::agent::ConnectionLossReason::Closed,
            },
        ))
    }

    #[tokio::test]
    async fn a_read_tier_caller_cannot_report_a_connection_loss() {
        use uplink_proto::envelope::{Request, Response as Envelope};

        let (pillar, lifecycle) = reporting_pillar(0);
        let mut dispatcher =
            crate::dispatch::Dispatcher::new(Arc::new(crate::authz::WindowsAuthorizer));
        dispatcher.register(pillar).unwrap();
        let now = uplink_core::time::now_unix_ms();
        let request = Request::from_command(&report_command(now - 60_000, now)).unwrap();

        // A non-interactive token (service, network or batch logon) holds
        // only the Read tier.
        let mut read_ctx = unelevated_ctx();
        if let PeerCredentials::Windows(peer) = &mut read_ctx.peer {
            peer.is_interactive = false;
        }
        let response = dispatcher.handle_request(&request, &read_ctx).await;
        assert!(
            matches!(&response, Envelope::Error(err) if err.code == ErrorCode::PermissionDenied),
            "got {response:?}"
        );

        // Nor can the command be smuggled under a Read label.
        let relabelled = Request {
            tier: uplink_core::tier::PermissionTier::Read,
            ..request.clone()
        };
        let response = dispatcher.handle_request(&relabelled, &read_ctx).await;
        assert!(
            matches!(&response, Envelope::Error(err) if err.code == ErrorCode::TierMismatch),
            "got {response:?}"
        );
        assert!(lifecycle.outages().is_empty());

        let response = dispatcher.handle_request(&request, &unelevated_ctx()).await;
        assert!(matches!(response, Envelope::Ok { .. }), "got {response:?}");
        assert_eq!(lifecycle.outages().len(), 1);
    }

    #[tokio::test]
    async fn an_outage_reported_by_two_apps_is_recorded_once() {
        let (pillar, lifecycle) = reporting_pillar(0);
        let now = uplink_core::time::now_unix_ms();
        for lost_at in [now - 60_000, now - 58_000] {
            let response = pillar
                .handle(report_command(lost_at, now), &unelevated_ctx())
                .await
                .expect("an interactive user may report a connection loss");
            assert_eq!(response, Response::Ack);
        }
        let outages = lifecycle.outages();
        assert_eq!(outages.len(), 1);
        assert_eq!(outages[0].lost_at_ms, now - 60_000);
        assert_eq!(outages[0].restored_at_ms, now);
    }

    #[tokio::test]
    async fn an_outage_from_before_the_agent_started_is_not_recorded() {
        let now = uplink_core::time::now_unix_ms();
        let (pillar, lifecycle) = reporting_pillar(now - 10_000);
        let response = pillar
            .handle(report_command(now - 60_000, now), &unelevated_ctx())
            .await
            .unwrap();
        assert_eq!(response, Response::Ack);
        assert!(lifecycle.outages().is_empty());
    }

    #[tokio::test]
    async fn a_malformed_or_too_frequent_report_is_refused() {
        let (pillar, lifecycle) = reporting_pillar(0);
        let now = uplink_core::time::now_unix_ms();
        let err = pillar
            .handle(report_command(now, now - 1), &unelevated_ctx())
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::BadRequest);

        pillar
            .handle(
                report_command(now - 600_000, now - 590_000),
                &unelevated_ctx(),
            )
            .await
            .unwrap();
        let err = pillar
            .handle(report_command(now - 60_000, now), &unelevated_ctx())
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::ResourceExhausted);
        assert_eq!(lifecycle.outages().len(), 1);
    }

    #[tokio::test]
    async fn connection_loss_without_service_events_is_unimplemented() {
        let now = uplink_core::time::now_unix_ms();
        let err = pillar()
            .handle(report_command(now - 60_000, now), &unelevated_ctx())
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Unimplemented);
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
