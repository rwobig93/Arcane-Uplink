//! Shared agent runtime for console mode and both service hosts: store,
//! settings, enrichment, local clock, the alerts hub and every pillar, with
//! background store maintenance bound to one shutdown token.

pub mod backend_service;
pub mod compaction;
pub mod config;
#[cfg(feature = "demo-data")]
pub mod demo;
pub mod enrich;
pub mod geoip_provisioner;
mod history_clock;
pub mod local_api;
pub mod maintenance;
pub mod network_caps;
pub mod persistence;
pub mod pillars;
pub mod proxy;
pub mod read_source;
pub mod reports;
pub mod settings;
mod store_recovery;
mod supervision;
#[cfg(test)]
pub(crate) mod test_support;

pub use config::{
    MaintenanceSettings, RuntimeConfig, RuntimeConfigError, StorageSettingsCell, DATA_DIR_ENV,
};
pub use local_api::LocalApiService;
pub use pillars::{PillarBackends, PillarFactories, PillarFactory};
pub use proxy::ProxyService;
pub use read_source::PillarReadSource;
pub use reports::IncidentReportBackend;

use std::path::Path;
use std::sync::Arc;

use anyhow::Context;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use uplink_collectors::service::{settings_key, Enricher, PillarBuildContext, SettingsStore};
use uplink_core::collector::RestartBackoff;
use uplink_proto::transport::{Endpoint, Transport};
use uplink_store::compact::Compactor;
use uplink_store::rollup::RollupHold;
use uplink_store::Store;

use crate::actions::audit::StoreActionAudit;
use crate::actions::{ActionPolicy, ActionsHandle, ActionsService};
use crate::agent_pillar::{
    AgentState, CompactionControl, GeoIpControl, ProxyControl, StorageControl,
};
use crate::alerts::fan_in::AlertFanIn;
use crate::alerts::local_clock::LocalClock;
use crate::alerts::persistence::StoreAlertsPersistence;
use crate::alerts::secrets::SecretStore;
use crate::alerts::service::{AlertsHub, AlertsHubDeps, AlertsService};
use crate::events::adapters_service::AgentServiceEvents;
use crate::events::adapters_updates::AgentVersionEvents;
use crate::events::health_sources::EventsHealth;
use crate::events::service_health::{HealthSource, ServiceHealthMonitor};
use crate::events::sink::DEFAULT_EVENT_QUEUE;
use crate::events::{EventSink, EventsHub, EventsHubDeps, EventsService};
use crate::host::{AgentHostBuilder, RunningAgent};
use crate::http_clients::HttpClients;
use crate::instance_lock::{InstanceLock, LockError};
use crate::local_api::control::LocalApiControl;
use crate::shutdown::StopReason;
use crate::updates::checker::UpdateSource;
use crate::updates::{UpdatesDeps, UpdatesHub, UpdatesService};
use compaction::StoreCompaction;
use enrich::EnrichmentAdapter;
use geoip_provisioner::{GeoIpControlService, GeoIpProvisioner};
use maintenance::StoreMaintenance;
use persistence::{
    InstallsRepair, StoreBaselineStore, StoreFlowPersistence, StoreInstallsPersistence,
    StoreMetricSink, StoreProbePersistence,
};
use pillars::{PillarRegistrar, PillarStores};
use settings::StoreSettingsStore;
use store_recovery::StoreRecovery;
use supervision::TaskSupervisor;

pub struct Runtime {
    config: RuntimeConfig,
    store: Arc<Store>,
    /// The automatic compaction when the store opened, for the compaction
    /// view.
    startup_compaction: Option<uplink_proto::agent::CompactionRun>,
    settings: Arc<dyn SettingsStore>,
    enrichment: Arc<EnrichmentAdapter>,
    secrets: Arc<dyn SecretStore>,
    clock: Arc<LocalClock>,
    shutdown: CancellationToken,
    /// Last, so the store closes before another agent may open it.
    data_lock: Option<InstanceLock>,
}

/// Locked for as long as an agent uses the folder that holds the database.
const DATA_LOCK_FILE: &str = "agent.lock";

impl Runtime {
    /// Keeps a second agent out of the data folder. A folder that cannot be
    /// locked, such as one on a file system without locks, is used without.
    async fn lock_data_folder(config: &RuntimeConfig) -> anyhow::Result<Option<InstanceLock>> {
        let db_path = &config.store.db_path;
        let folder = db_path.parent().unwrap_or(Path::new(""));
        std::fs::create_dir_all(folder)
            .with_context(|| format!("creating the data folder {}", folder.display()))?;
        let path = db_path.with_file_name(DATA_LOCK_FILE);
        match InstanceLock::acquire_within(&path, config.data_lock_wait).await {
            Ok(lock) => Ok(Some(lock)),
            Err(err @ LockError::Held(_)) => Err(err).with_context(|| {
                format!(
                    "the data folder {} is in use by another agent; stop that agent, or start \
                     this one with another --data-dir",
                    folder.display()
                )
            }),
            Err(err) => {
                tracing::warn!("{err}; a second agent on this data folder will not be noticed");
                Ok(None)
            }
        }
    }

    /// Locks the data folder, then opens the store, settings (importing legacy
    /// settings files once) and enrichment. Call inside the tokio runtime.
    pub async fn open(
        config: RuntimeConfig,
        secrets: Arc<dyn SecretStore>,
    ) -> anyhow::Result<Self> {
        // First, because opening the store renames a damaged database.
        let data_lock = Self::lock_data_folder(&config).await?;
        let (store, startup_compaction) = Store::open_or_recover(
            config.store.clone(),
            &Compactor::startup(compaction::system_free_space()),
        )
        .await
        .with_context(|| format!("opening store at {}", config.store.db_path.display()))?;
        let startup_compaction = StoreCompaction::startup_run(startup_compaction);
        let settings = StoreSettingsStore::new(store.settings());
        match settings.import_files(&config.settings_dir).await {
            Ok(0) => {}
            Ok(imported) => tracing::info!(imported, "imported legacy settings files"),
            Err(err) => tracing::warn!(%err, "legacy settings files not imported"),
        }
        let enrichment = Arc::new(EnrichmentAdapter::open(&config.geoip_dir));
        Ok(Self {
            store: Arc::new(store),
            startup_compaction,
            settings: Arc::new(settings),
            enrichment,
            secrets,
            clock: Arc::new(LocalClock::system()),
            shutdown: CancellationToken::new(),
            config,
            data_lock,
        })
    }

    /// Registers the alerts pillar and every pillar from `factories`, binds
    /// `endpoint` and starts background jobs.
    pub async fn start<T: Transport>(
        self,
        builder: AgentHostBuilder,
        factories: PillarFactories,
        transport: &T,
        endpoint: &Endpoint,
    ) -> anyhow::Result<RunningRuntime> {
        let mode = self.config.privilege_mode;
        #[cfg(feature = "demo-data")]
        if self.config.demo {
            demo::DemoSeed::apply(
                &self.store,
                &*self.settings,
                uplink_core::time::now_unix_ms(),
            )
            .await
            .context("seeding demo data")?;
        }
        let https = HttpClients::system();
        let proxy = ProxyService::load(
            self.settings.clone(),
            self.secrets.clone(),
            https.clone(),
            UpdateSource::github().endpoints,
        )
        .await;
        let hub = AlertsHub::load(AlertsHubDeps {
            persistence: StoreAlertsPersistence::new(self.store.alerts()),
            settings: self.settings.clone(),
            secrets: self.secrets.clone(),
            clock: self.clock.clone(),
            clients: https.clone(),
        })
        .await
        .context("loading alert configuration")?;
        let (events, event_drafts) = EventSink::channel(DEFAULT_EVENT_QUEUE);
        let events_hub = EventsHub::load(EventsHubDeps::new(
            self.store.events(),
            self.settings.clone(),
            hub.clone(),
        ))
        .await
        .context("loading event settings")?;
        // Before any pillar starts, so no new install event can interleave.
        InstallsRepair::new(self.store.clone(), self.settings.clone())
            .run(&events_hub.settings())
            .await;
        let (fan_in, alerts) = AlertFanIn::new(hub.clone(), mode, self.config.alert_queue_capacity);
        let fan_in = fan_in.with_events(events.clone());
        let watched_settings = hub.watch_targets(self.settings.clone());
        let geoip = GeoIpProvisioner::production(
            self.config.geoip_dir.clone(),
            Arc::clone(&self.enrichment),
            &https,
            GeoIpControlService::startup_download(&self.settings, self.config.geoip_download).await,
        );
        let updates = UpdatesHub::load(
            UpdatesDeps::production(self.settings.clone(), self.clock.clone(), &https)
                .context("wiring the updater")?,
        )
        .await;
        let mut builder = builder;
        if let Some(recovery) = StoreRecovery::find(&self.store) {
            let now = uplink_core::time::now();
            recovery
                .report(&self.settings, &events, uplink_core::time::now_unix_ms())
                .await;
            if let Some(health) = recovery.health_collector(mode, now) {
                builder = builder.collector(health);
            }
        }
        let builder = builder
            .privilege_mode(mode)
            .collector(https.health_collector(mode))
            .collector(Arc::new(fan_in))
            .pillar(AlertsService::new(hub))
            .pillar(EventsService::new(events_hub.clone()))
            .pillar(UpdatesService::new(updates.clone()));
        let actions_service = ActionsService::new(
            crate::actions::executor::platform_executor(),
            ActionPolicy::new(
                uplink_osops::env::HostPathEnv::system(),
                uplink_core::entity_policy::OsFlavor::current(),
            ),
            Arc::new(StoreActionAudit::new(self.store.alerts())),
        )
        .with_events(events.clone());
        let actions = actions_service.shutdown_handle();
        let builder = builder.pillar(actions_service);
        let ctx = PillarBuildContext {
            privilege_mode: mode,
            alerts,
            settings: watched_settings,
            enricher: Arc::clone(&self.enrichment) as Arc<dyn Enricher>,
            throughput_watch: events_hub.throughput_watch().handle(),
            proxy: https.proxy().clone(),
        };
        let rollup_hold = RollupHold::new();
        let metric_sink = StoreMetricSink::new(self.store.metrics())
            .with_process_usage(self.store.process_usage())
            .with_network(self.store.network())
            .with_checkpoints(self.store.writer().clone())
            .with_rollup_hold(rollup_hold.clone());
        let metric_flusher = metric_sink.flusher();
        let stores = PillarStores {
            metrics: Arc::new(metric_sink),
            installs: Arc::new(StoreInstallsPersistence::new(self.store.installs())),
            flows: Arc::new(StoreFlowPersistence::new(
                self.store.app_identities(),
                self.store.network(),
            )),
            probes: Arc::new(StoreProbePersistence::new(self.store.probes())),
        };
        let registrar = self.with_host_pillars(
            PillarRegistrar::new(builder, ctx),
            geoip.status(),
            events_hub.system_files(),
        );
        let (builder, backends) = registrar.register(factories, stores);
        // The local REST API reads through the very backends the dispatcher
        // serves - one read path, not two. It stays disabled unless the
        // persisted settings enable it *and* a strong token exists; a refusal
        // is reported through its view rather than starting the agent without
        // a listener silently (see `runtime::local_api`).
        let local_api = Arc::new(LocalApiService::new(
            self.settings.clone(),
            self.secrets.clone(),
            Arc::new(PillarReadSource::new(
                backends.resources,
                backends.installs,
                backends.network,
                backends.reachability,
            )),
        ));
        local_api.start_from_settings().await;
        let storage = StorageSettingsCell::load(self.settings.clone()).await;
        let store_maintenance = StoreMaintenance::new(
            self.store.clone(),
            self.maintenance_settings().await,
            Arc::clone(&storage),
        )
        .with_rollup_hold(rollup_hold);
        let compaction = StoreCompaction::new(
            self.store.clone(),
            Compactor::on_demand(compaction::system_free_space()),
            store_maintenance.health(),
            self.startup_compaction.clone(),
        );
        #[cfg(target_os = "linux")]
        let builder =
            builder.disk_health_setup(crate::disk_setup::control::DiskHealthSetup::production());
        let host = builder
            .local_api(Arc::clone(&local_api) as Arc<dyn LocalApiControl>)
            .storage(Arc::clone(&storage) as Arc<dyn StorageControl>)
            .compaction(compaction as Arc<dyn CompactionControl>)
            .proxy(proxy as Arc<dyn ProxyControl>)
            .geoip(
                GeoIpControlService::new(Arc::clone(&geoip), self.settings.clone())
                    as Arc<dyn GeoIpControl>,
            )
            .build()?;
        // Wired before the server listens so an early `ReportConnectionLoss`
        // finds it.
        let service_events = AgentServiceEvents::new(self.settings.clone(), events.clone());
        host.state().set_lifecycle(Arc::new(service_events.clone()));
        let pillars = host.pillar_names();
        let agent = host.start(transport, endpoint).await?;
        tracing::info!(?pillars, "agent pillars registered");

        let mut tasks = TaskSupervisor::new(self.shutdown.clone());
        let mut maintenance = JoinSet::new();
        let store_health = store_maintenance.health();
        store_maintenance.spawn(&mut maintenance, self.shutdown.clone());
        tasks.adopt("store-maintenance", maintenance);
        // Shutdown cancels this after the collectors stop, and the drain
        // joins it before the final checkpoint, so its last write is kept.
        tasks.spawn(
            "resource-samples",
            metric_flusher.run(self.shutdown.clone()),
        );
        tasks.spawn(
            "events-drain",
            events_hub.clone().run_logging_drops(
                event_drafts,
                self.shutdown.clone(),
                Some(events.drop_counter()),
            ),
        );
        service_events
            .record_start(mode, uplink_core::time::now_unix_ms())
            .await;
        // Its own token: shutdown stops it before the collectors stop.
        let health_monitor = self.shutdown.child_token();
        let state = agent.state().clone();
        let health_sources: [Arc<dyn HealthSource>; 3] = [
            Arc::clone(&geoip) as Arc<dyn HealthSource>,
            store_health as Arc<dyn HealthSource>,
            Arc::new(EventsHealth::new(events_hub.clone(), events.drop_counter())),
        ];
        let health_events = service_events.clone();
        tasks.spawn_critical(
            "service-health",
            health_monitor.clone(),
            RestartBackoff::default(),
            move |stop| {
                health_sources
                    .iter()
                    .fold(
                        ServiceHealthMonitor::new(state.clone(), health_events.clone()),
                        |monitor, source| monitor.with_source(Arc::clone(source)),
                    )
                    .run(stop)
            },
        );
        tasks.spawn(
            "agent-version-events",
            AgentVersionEvents::new(self.settings.clone(), events.clone())
                .run(updates.clone(), self.shutdown.clone()),
        );
        let clock = self.clock.clone();
        let clock_refresh = self.config.clock_refresh_interval;
        tasks.spawn_critical(
            "local-clock",
            self.shutdown.clone(),
            RestartBackoff::default(),
            move |stop| clock.clone().refresh_every(clock_refresh, stop),
        );
        let geoip_task = Arc::clone(&geoip);
        tasks.spawn_critical(
            "geoip",
            self.shutdown.clone(),
            RestartBackoff::default(),
            move |stop| Arc::clone(&geoip_task).run(stop),
        );
        if self.config.update_checks {
            let updates = updates.clone();
            let hooks = crate::updates::tick_hooks();
            tasks.spawn_critical(
                "updates",
                self.shutdown.clone(),
                RestartBackoff::default(),
                move |stop| {
                    Arc::clone(&updates).run(hooks.clone(), crate::updates::TICK_INTERVAL, stop)
                },
            );
        }
        Ok(RunningRuntime {
            agent,
            tasks,
            shutdown: self.shutdown,
            health_monitor,
            store: self.store,
            local_api,
            events,
            service_events,
            events_hub,
            geoip,
            actions,
            _data_lock: self.data_lock,
        })
    }

    /// Registers GeoIP state and the host-changes pillar, which read the host;
    /// the demo data set replaces both.
    fn with_host_pillars(
        &self,
        registrar: PillarRegistrar,
        geoip: tokio::sync::watch::Receiver<uplink_proto::network::GeoIpStatus>,
        system_files: tokio::sync::watch::Receiver<uplink_proto::events::SystemFileWatch>,
    ) -> PillarRegistrar {
        let baseline = Arc::new(StoreBaselineStore::new(self.store.device_baseline()));
        #[cfg(feature = "demo-data")]
        if self.config.demo {
            return registrar
                .with_geoip(demo::DemoMode::geoip_status())
                .with_host_changes_factory(demo::DemoMode::host_changes_factory(), baseline);
        }
        registrar
            .with_geoip(geoip)
            .with_host_changes(baseline, system_files)
    }

    async fn maintenance_settings(&self) -> MaintenanceSettings {
        let key = settings_key(MaintenanceSettings::PILLAR, MaintenanceSettings::NAME);
        self.settings
            .load_or_default(&key)
            .await
            .unwrap_or_else(|err| {
                tracing::warn!(%err, "maintenance settings unreadable; using defaults");
                MaintenanceSettings::default()
            })
    }
}

/// How long shutdown waits for running entity actions to stop.
const ENTITY_ACTION_STOP_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

pub struct RunningRuntime {
    agent: RunningAgent,
    tasks: TaskSupervisor,
    shutdown: CancellationToken,
    health_monitor: CancellationToken,
    store: Arc<Store>,
    local_api: Arc<LocalApiService>,
    events: EventSink,
    service_events: AgentServiceEvents,
    events_hub: Arc<EventsHub>,
    geoip: Arc<GeoIpProvisioner>,
    actions: ActionsHandle,
    /// Last, so the store closes before another agent may open it.
    _data_lock: Option<InstanceLock>,
}

impl RunningRuntime {
    pub fn state(&self) -> &Arc<AgentState> {
        self.agent.state()
    }

    pub fn store(&self) -> &Arc<Store> {
        &self.store
    }

    /// The local REST API service, for hosts and tests that need to observe
    /// its state. Exposes no way to read the token back.
    pub fn local_api(&self) -> &Arc<LocalApiService> {
        &self.local_api
    }

    /// A producer handle for the events pillar; clones share one queue.
    pub fn event_sink(&self) -> EventSink {
        self.events.clone()
    }

    /// The events hub, for sources that follow its settings (the system-file
    /// watch list is `EventsHub::system_files`).
    pub fn events_hub(&self) -> &Arc<EventsHub> {
        &self.events_hub
    }

    /// The GeoIP database provisioner, for manual refreshes and the
    /// unattended download setting.
    pub fn geoip(&self) -> &Arc<GeoIpProvisioner> {
        &self.geoip
    }

    pub async fn pause(&self) {
        self.agent.pause().await;
    }

    pub async fn resume(&self) {
        self.agent.resume().await;
    }

    /// [`Self::shutdown_for`] a plain stop.
    pub async fn shutdown(self) -> anyhow::Result<()> {
        self.shutdown_for(StopReason::Terminated).await
    }

    /// Stops the health monitor, reports the stop or restart and clears the
    /// running marker, then closes the local API port, stops IPC and
    /// collectors, and last the
    /// background jobs. The event is queued first and the events hub writes
    /// its queue before it exits, so it is stored before the process ends.
    pub async fn shutdown_for(mut self, reason: StopReason) -> anyhow::Result<()> {
        self.health_monitor.cancel();
        self.service_events
            .record_stop(reason, uplink_core::time::now_unix_ms())
            .await;
        // Deterministic ordering: the port is closed before IPC and the
        // collectors go away. `Listener`'s `Drop` would also abort the accept
        // task once the service is dropped, so this is defence in depth
        // rather than the only thing closing the socket.
        self.local_api.shutdown().await;
        // Running entity actions stop between items and are audited as
        // cancelled while the store is still open.
        self.actions.shutdown(ENTITY_ACTION_STOP_LIMIT).await;
        let stopped = self.agent.shutdown().await;
        self.shutdown.cancel();
        let failed = self.tasks.drain(self.store.writer()).await;
        stopped?;
        anyhow::ensure!(failed == 0, "{failed} runtime background task(s) failed");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::secrets::FileSecretStore;
    use uplink_core::collector::PrivilegeMode;
    use uplink_store::StoreConfig;

    #[tokio::test]
    async fn a_refused_agent_leaves_the_database_alone() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("store.db");
        std::fs::write(&db_path, "damaged, so opening it would set it aside").unwrap();
        let _running = InstanceLock::acquire(&dir.path().join(DATA_LOCK_FILE)).unwrap();

        let mut config =
            RuntimeConfig::at_store(PrivilegeMode::Degraded, StoreConfig::at_path(&db_path));
        config.data_lock_wait = std::time::Duration::ZERO;
        let secrets = Arc::new(FileSecretStore::new(dir.path().join("secrets.json")));
        let err = Runtime::open(config, secrets).await.err().expect("refused");

        assert!(format!("{err:#}").contains("in use by another agent"));
        let mut files: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        files.sort();
        assert_eq!(files, [DATA_LOCK_FILE, "store.db"]);
    }
}
