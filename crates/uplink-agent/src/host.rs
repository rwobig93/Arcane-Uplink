//! [`AgentHost`]: wires collectors, pillar services, authorisation and the
//! IPC server together. Used identically by console mode, the Windows
//! service, the systemd daemon and integration tests.
//!
//! ```ignore
//! let host = AgentHost::builder()
//!     .collector(Arc::new(CpuCollector::new()))      // uplink_core::collector::Collector
//!     .pillar(ResourcesService::new(..))             // dispatch::PillarService
//!     .build()?;
//! let running = host.start(&PlatformTransport::default(), &Endpoint::platform_default()).await?;
//! // ...
//! running.shutdown().await?;
//! ```

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uplink_core::collector::{Collector, CollectorRegistry, CollectorRestart, PrivilegeMode};
use uplink_proto::transport::{Endpoint, Transport};

use crate::agent_pillar::{
    AgentPillarService, AgentState, CompactionControl, GeoIpControl, LogControl, NoLogControl,
    StorageControl, UnavailableCompaction, UnavailableGeoIp, UnavailableStorage,
};
use crate::authz::{platform_authorizer, Authorizer};
use crate::dispatch::{Dispatcher, PillarService, RegistrationError};
use crate::local_api::control::{LocalApiControl, UnavailableLocalApi};
use crate::server::AgentServer;
use crate::session::SessionConfig;
use crate::shutdown::ShutdownControl;

type PillarRegistration = Box<dyn FnOnce(&mut Dispatcher) -> Result<(), RegistrationError> + Send>;

pub struct AgentHostBuilder {
    registry: Arc<CollectorRegistry>,
    privilege_mode: PrivilegeMode,
    authorizer: Option<Arc<dyn Authorizer>>,
    log_control: Arc<dyn LogControl>,
    local_api: Arc<dyn LocalApiControl>,
    storage: Arc<dyn StorageControl>,
    geoip: Arc<dyn GeoIpControl>,
    compaction: Arc<dyn CompactionControl>,
    shutdown: Option<Arc<dyn ShutdownControl>>,
    session: SessionConfig,
    pillars: Vec<PillarRegistration>,
}

impl AgentHostBuilder {
    /// Registers a collector with the shared [`CollectorRegistry`]; its
    /// health is reported by the `agent` pillar.
    pub fn collector(self, collector: Arc<dyn Collector>) -> Self {
        self.registry.register(collector);
        self
    }

    /// Registers a pillar service behind the authorisation middleware.
    pub fn pillar<S: PillarService>(mut self, service: S) -> Self {
        self.pillars
            .push(Box::new(move |dispatcher| dispatcher.register(service)));
        self
    }

    /// Overrides the platform authorizer (tests, embedders).
    pub fn authorizer(mut self, authorizer: Arc<dyn Authorizer>) -> Self {
        self.authorizer = Some(authorizer);
        self
    }

    pub fn log_control(mut self, log_control: Arc<dyn LogControl>) -> Self {
        self.log_control = log_control;
        self
    }

    /// Wires the optional local REST API's control surface into the `agent`
    /// pillar. Left unset, the pillar reports it as unavailable and refuses
    /// every change.
    pub fn local_api(mut self, local_api: Arc<dyn LocalApiControl>) -> Self {
        self.local_api = local_api;
        self
    }

    /// Wires the history retention settings into the `agent` pillar. Left
    /// unset, reading and changing them is refused.
    pub fn storage(mut self, storage: Arc<dyn StorageControl>) -> Self {
        self.storage = storage;
        self
    }

    /// Wires the GeoIP download setting and refresh into the `agent` pillar.
    /// Left unset, reading and changing them is refused.
    pub fn geoip(mut self, geoip: Arc<dyn GeoIpControl>) -> Self {
        self.geoip = geoip;
        self
    }

    /// Wires database compaction into the `agent` pillar. Left unset, reading
    /// and starting it are refused.
    pub fn compaction(mut self, compaction: Arc<dyn CompactionControl>) -> Self {
        self.compaction = compaction;
        self
    }

    /// Lets the `agent` pillar's `Restart` ask the host to stop. Left unset,
    /// `Restart` is refused.
    pub fn shutdown(mut self, shutdown: Arc<dyn ShutdownControl>) -> Self {
        self.shutdown = Some(shutdown);
        self
    }

    pub fn privilege_mode(mut self, mode: PrivilegeMode) -> Self {
        self.privilege_mode = mode;
        self
    }

    pub fn session_config(mut self, config: SessionConfig) -> Self {
        self.session = config;
        self
    }

    pub fn build(self) -> Result<AgentHost, RegistrationError> {
        let state = Arc::new(AgentState::new(
            Arc::clone(&self.registry),
            self.privilege_mode,
        ));
        let authorizer = self.authorizer.unwrap_or_else(|| platform_authorizer(None));
        let mut dispatcher = Dispatcher::new(authorizer);
        let mut agent_pillar = AgentPillarService::new(Arc::clone(&state), self.log_control)
            .with_local_api(self.local_api)
            .with_storage(self.storage)
            .with_geoip(self.geoip)
            .with_compaction(self.compaction);
        if let Some(shutdown) = self.shutdown {
            agent_pillar = agent_pillar.with_shutdown(shutdown);
        }
        dispatcher.register(agent_pillar)?;
        for register in self.pillars {
            register(&mut dispatcher)?;
        }
        Ok(AgentHost {
            state,
            server: AgentServer::new(dispatcher, self.session),
        })
    }
}

pub struct AgentHost {
    state: Arc<AgentState>,
    server: AgentServer,
}

impl AgentHost {
    pub fn builder() -> AgentHostBuilder {
        AgentHostBuilder {
            registry: Arc::new(CollectorRegistry::new()),
            privilege_mode: PrivilegeMode::Degraded,
            authorizer: None,
            log_control: Arc::new(NoLogControl),
            local_api: Arc::new(UnavailableLocalApi),
            storage: Arc::new(UnavailableStorage),
            geoip: Arc::new(UnavailableGeoIp),
            compaction: Arc::new(UnavailableCompaction),
            shutdown: None,
            session: SessionConfig::default(),
            pillars: Vec::new(),
        }
    }

    pub fn state(&self) -> &Arc<AgentState> {
        &self.state
    }

    /// Registered pillar names, sorted.
    pub fn pillar_names(&self) -> Vec<&'static str> {
        self.server.dispatcher().pillar_names()
    }

    /// Binds the endpoint, starts all collectors and begins serving. A
    /// collector that fails to start is logged, reported via its health and
    /// restarted with backoff; it does not stop the agent.
    pub async fn start<T: Transport>(
        self,
        transport: &T,
        endpoint: &Endpoint,
    ) -> anyhow::Result<RunningAgent> {
        let listener = transport
            .bind(endpoint)
            .with_context(|| format!("binding ipc endpoint {endpoint}"))?;
        for err in self.state.registry().start_all().await {
            tracing::warn!(%err, "collector failed to start; retrying with backoff");
        }
        let watchdog = CollectorWatchdog::spawn(Arc::clone(self.state.registry()));
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let server = self.server;
        let task = tokio::spawn(async move {
            server
                .serve(listener, async {
                    let _ = shutdown_rx.await;
                })
                .await;
        });
        tracing::info!(%endpoint, "agent ipc server listening");
        Ok(RunningAgent {
            state: self.state,
            shutdown: shutdown_tx,
            task,
            watchdog,
        })
    }
}

/// Drives [`CollectorRegistry::supervise`]: restarts collectors whose start
/// failed, and logs each recovered restart streak once.
struct CollectorWatchdog {
    stop: CancellationToken,
    task: JoinHandle<()>,
}

impl CollectorWatchdog {
    /// How often restarted collectors are checked for having stayed up long
    /// enough to reset their backoff.
    const POLL: Duration = Duration::from_secs(15);

    fn spawn(registry: Arc<CollectorRegistry>) -> Self {
        let stop = CancellationToken::new();
        let task = tokio::spawn(Self::run(registry, stop.clone()));
        Self { stop, task }
    }

    async fn run(registry: Arc<CollectorRegistry>, stop: CancellationToken) {
        loop {
            // A restart cut short here is aborted and its collector is
            // stopped by the `stop_all` that follows.
            let pass = tokio::select! {
                () = stop.cancelled() => break,
                pass = registry.supervise() => pass,
            };
            for restart in pass.restarts {
                let CollectorRestart::Recovered { name, attempts } = restart;
                tracing::info!(collector = name, attempts, "collector restarted");
            }
            let poll = Instant::now() + Self::POLL;
            let wake = pass.next_retry.map_or(poll, |retry| retry.min(poll));
            tokio::select! {
                () = stop.cancelled() => break,
                () = tokio::time::sleep_until(wake) => {}
            }
        }
    }

    /// Cancels pending restarts and aborts one in progress rather than
    /// waiting for a slow start; a later `stop_all` stops its collector.
    async fn stop(self) {
        self.stop.cancel();
        if let Err(err) = self.task.await {
            tracing::error!(%err, "collector watchdog failed");
        }
    }
}

pub struct RunningAgent {
    state: Arc<AgentState>,
    shutdown: oneshot::Sender<()>,
    task: JoinHandle<()>,
    watchdog: CollectorWatchdog,
}

impl RunningAgent {
    pub fn state(&self) -> &Arc<AgentState> {
        &self.state
    }

    /// Service-manager pause: stops collectors, keeps IPC up.
    pub async fn pause(&self) {
        if let Err(err) = self.state.registry().stop_all().await {
            tracing::warn!(%err, "a collector failed to stop on pause");
        }
        self.state.set_paused(true);
    }

    pub async fn resume(&self) {
        for err in self.state.registry().start_all().await {
            tracing::warn!(%err, "collector failed to start on resume; retrying with backoff");
        }
        self.state.set_paused(false);
    }

    /// Stops collector restarts, stops accepting, closes connections and
    /// stops collectors.
    pub async fn shutdown(self) -> anyhow::Result<()> {
        self.watchdog.stop().await;
        let _ = self.shutdown.send(());
        let served = self.task.await.context("ipc server task panicked");
        if let Err(err) = self.state.registry().stop_all().await {
            tracing::warn!(%err, "a collector failed to stop");
        }
        tracing::info!("agent stopped");
        served
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use uplink_core::collector::{CollectorError, CollectorHealth};

    /// Fails its first start, then hangs on every later one.
    #[derive(Default)]
    struct HangsOnRestart {
        starts: AtomicU32,
        running: AtomicBool,
    }

    #[async_trait::async_trait]
    impl Collector for HangsOnRestart {
        fn name(&self) -> &str {
            "mock.hangs"
        }

        fn privilege_mode(&self) -> PrivilegeMode {
            PrivilegeMode::Degraded
        }

        async fn start(&self) -> Result<(), CollectorError> {
            self.running.store(true, Ordering::SeqCst);
            if self.starts.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err(CollectorError::StartFailed {
                    name: self.name().into(),
                    reason: "source not ready".into(),
                });
            }
            std::future::pending().await
        }

        async fn stop(&self) -> Result<(), CollectorError> {
            self.running.store(false, Ordering::SeqCst);
            Ok(())
        }

        fn health(&self) -> CollectorHealth {
            CollectorHealth::Healthy
        }
    }

    async fn hanging_retry() -> (
        Arc<CollectorRegistry>,
        Arc<HangsOnRestart>,
        CollectorWatchdog,
    ) {
        let collector = Arc::new(HangsOnRestart::default());
        let registry = Arc::new(CollectorRegistry::new());
        registry.register(collector.clone());
        assert_eq!(registry.start_all().await.len(), 1);
        let watchdog = CollectorWatchdog::spawn(Arc::clone(&registry));
        while collector.starts.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        (registry, collector, watchdog)
    }

    #[tokio::test(start_paused = true)]
    async fn watchdog_stops_without_waiting_for_a_hanging_restart() {
        let (registry, collector, watchdog) = hanging_retry().await;

        let began = Instant::now();
        watchdog.stop().await;
        registry.stop_all().await.expect("stop_all");
        assert!(
            began.elapsed() < Duration::from_secs(1),
            "waited for the retry"
        );
        assert!(!collector.running.load(Ordering::SeqCst));
    }

    #[tokio::test(start_paused = true)]
    async fn pausing_does_not_wait_for_a_hanging_restart() {
        let (registry, collector, watchdog) = hanging_retry().await;

        let began = Instant::now();
        registry.stop_all().await.expect("stop_all");
        assert!(
            began.elapsed() < Duration::from_secs(1),
            "waited for the retry"
        );
        assert!(!collector.running.load(Ordering::SeqCst));
        watchdog.stop().await;
    }
}
