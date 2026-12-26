//! [`PillarFactories`]: per-pillar `build` functions, and [`PillarRegistrar`],
//! which builds each against the shared context and registers its collectors
//! and backend with the host.

use std::sync::Arc;

use tokio::sync::watch;
use uplink_collectors::host_changes;
use uplink_collectors::host_changes::common::BaselineStore;
use uplink_collectors::installs::common::InstallsPersistence;
use uplink_collectors::network::common::FlowPersistence;
use uplink_collectors::reachability::common::ProbePersistence;
use uplink_collectors::resources::common::MetricSink;
use uplink_collectors::service::{BuildError, PillarBuildContext, PillarParts, SharedBackend};
use uplink_collectors::{installs, network, reachability, resources};
use uplink_proto::events::SystemFileWatch;
use uplink_proto::pillar::{PillarCommand, PillarTopic};

use super::backend_service::{BackendService, UnavailableBackend};
use super::network_caps::GeoIpCapabilityBackend;
use super::reports::IncidentReportBackend;
use crate::authz::CommandConsent;
use crate::host::AgentHostBuilder;
use uplink_proto::network::GeoIpStatus;

pub type PillarFactory<P, C, T> =
    Box<dyn FnOnce(&PillarBuildContext, Arc<P>) -> Result<PillarParts<C, T>, BuildError> + Send>;

pub struct PillarFactories {
    pub resources: PillarFactory<
        dyn MetricSink,
        uplink_proto::resources::Command,
        uplink_proto::resources::Topic,
    >,
    pub installs: PillarFactory<
        dyn InstallsPersistence,
        uplink_proto::installs::Command,
        uplink_proto::installs::Topic,
    >,
    pub network: PillarFactory<
        dyn FlowPersistence,
        uplink_proto::network::Command,
        uplink_proto::network::Topic,
    >,
    pub reachability: PillarFactory<
        dyn ProbePersistence,
        uplink_proto::reachability::Command,
        uplink_proto::reachability::Topic,
    >,
}

impl PillarFactories {
    /// The OS collectors; each `build` dispatches on `cfg(target_os)`.
    pub fn platform() -> Self {
        Self {
            resources: Box::new(resources::service::build),
            installs: Box::new(installs::service::build),
            network: Box::new(network::service::build),
            reachability: Box::new(reachability::service::build),
        }
    }
}

/// The registered pillars' backends, handed back by
/// [`PillarRegistrar::register`] so an in-process consumer can issue the same
/// commands the IPC dispatcher serves instead of growing a second read path.
///
/// Today's only consumer is the local REST API's
/// [`PillarReadSource`](super::read_source::PillarReadSource), which issues
/// Read-tier commands exclusively - the backends themselves are tier-agnostic,
/// so that restriction is enforced where the commands are built, not here.
pub struct PillarBackends {
    pub resources: SharedBackend<uplink_proto::resources::Command, uplink_proto::resources::Topic>,
    pub installs: SharedBackend<uplink_proto::installs::Command, uplink_proto::installs::Topic>,
    pub network: SharedBackend<uplink_proto::network::Command, uplink_proto::network::Topic>,
    pub reachability:
        SharedBackend<uplink_proto::reachability::Command, uplink_proto::reachability::Topic>,
}

/// Persistence handed to each pillar factory.
pub struct PillarStores {
    pub metrics: Arc<dyn MetricSink>,
    pub installs: Arc<dyn InstallsPersistence>,
    pub flows: Arc<dyn FlowPersistence>,
    pub probes: Arc<dyn ProbePersistence>,
}

pub struct PillarRegistrar {
    builder: AgentHostBuilder,
    ctx: PillarBuildContext,
    geoip: watch::Receiver<GeoIpStatus>,
}

impl PillarRegistrar {
    pub fn new(builder: AgentHostBuilder, ctx: PillarBuildContext) -> Self {
        Self {
            builder,
            ctx,
            geoip: watch::channel(GeoIpStatus::default()).1,
        }
    }

    /// Live GeoIP database state reported in the network pillar's
    /// capabilities.
    pub fn with_geoip(mut self, geoip: watch::Receiver<GeoIpStatus>) -> Self {
        self.geoip = geoip;
        self
    }

    /// Registers every pillar and hands back both the builder and the
    /// backends, so the local REST API can read through the same backend the
    /// IPC dispatcher uses rather than a parallel one.
    pub fn register(
        self,
        factories: PillarFactories,
        stores: PillarStores,
    ) -> (AgentHostBuilder, PillarBackends) {
        let (this, resources) = self.add(factories.resources, stores.metrics);
        let (this, installs) = this.add(factories.installs, stores.installs);
        let geoip = this.geoip.clone();
        let (this, network) = this.add_wrapped(factories.network, stores.flows, move |backend| {
            GeoIpCapabilityBackend::wrap(backend, geoip)
        });
        // Reachability is wrapped so `ReadCommand::IncidentReport` is served
        // from the pillar's own Read-tier data. Everything
        // else passes through, and the dispatcher and the local REST API both
        // see the wrapped backend, so there is still exactly one read path.
        let (this, reachability) = this.add_wrapped(
            factories.reachability,
            stores.probes,
            IncidentReportBackend::wrap,
        );
        (
            this.builder,
            PillarBackends {
                resources,
                installs,
                network,
                reachability,
            },
        )
    }

    /// Registers the host-changes pillar. It sits outside
    /// [`PillarFactories`] because its inputs (the system-file watch
    /// receiver) come from the events hub, which only exists at start.
    pub fn with_host_changes(
        self,
        store: Arc<dyn BaselineStore>,
        system_files: watch::Receiver<SystemFileWatch>,
    ) -> Self {
        let factory: PillarFactory<dyn BaselineStore, _, _> =
            Box::new(move |ctx, store| host_changes::service::build(ctx, store, system_files));
        self.add(factory, store).0
    }

    /// [`Self::with_host_changes`] with a caller-built pillar.
    #[cfg(feature = "demo-data")]
    pub fn with_host_changes_factory(
        self,
        factory: PillarFactory<
            dyn BaselineStore,
            uplink_proto::host_changes::Command,
            uplink_proto::host_changes::Topic,
        >,
        store: Arc<dyn BaselineStore>,
    ) -> Self {
        self.add(factory, store).0
    }

    /// A failed build keeps the pillar registered, answering with the error.
    fn add<P: ?Sized, C: PillarCommand + CommandConsent, T: PillarTopic>(
        self,
        factory: PillarFactory<P, C, T>,
        store: Arc<P>,
    ) -> (Self, SharedBackend<C, T>) {
        self.add_wrapped(factory, store, |backend| backend)
    }

    /// [`Self::add`], with `wrap` applied to the built backend first.
    ///
    /// The wrapped backend is both what the dispatcher registers and what is
    /// handed back, so neither consumer can end up holding the undecorated
    /// one and bypassing the decorator.
    fn add_wrapped<P: ?Sized, C: PillarCommand + CommandConsent, T: PillarTopic>(
        mut self,
        factory: PillarFactory<P, C, T>,
        store: Arc<P>,
        wrap: impl FnOnce(SharedBackend<C, T>) -> SharedBackend<C, T>,
    ) -> (Self, SharedBackend<C, T>) {
        let parts = factory(&self.ctx, store).unwrap_or_else(|err| {
            tracing::warn!(pillar = C::PILLAR, %err, "pillar failed to build");
            PillarParts::new(UnavailableBackend::<C, T>::new(&err))
        });
        for collector in parts.collectors {
            self.builder = self.builder.collector(collector);
        }
        let backend = wrap(parts.backend);
        // Cloned before the adapter takes it: the dispatcher and the local
        // REST API share one backend instance per pillar.
        self.builder = self
            .builder
            .pillar(BackendService::new(Arc::clone(&backend)));
        (self, backend)
    }
}
