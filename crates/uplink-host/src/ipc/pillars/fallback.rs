//! In-process degraded fallback: drives the unprivileged `uplink-collectors`
//! backends (`PrivilegeMode::Degraded`, in-memory settings, no persistence)
//! while the agent is unreachable. Pillars are built lazily on a blocking
//! thread and released when the agent reconnects.
//!
//! Served: resources (snapshot, processes, settings, snapshot topic), network
//! (live, capabilities, settings, live topic), reachability (capabilities).
//! Everything else answers `Degraded { reason }` - for `updates` that means
//! "unknown while the agent is unreachable", never "up to date".
//!
//! Inside a Flatpak nothing is served: the collectors would read the sandbox's
//! processes and its missing network, not the computer's.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::{mpsc, Mutex};
use uplink_collectors::error::PersistError;
use uplink_collectors::network::common::FlowPersistence;
use uplink_collectors::reachability::common::ProbePersistence;
use uplink_collectors::resources::common::{MetricSample, MetricSink};
use uplink_collectors::service::{BackendContext, PillarBuildContext, PillarParts, SharedBackend};
use uplink_core::collector::{Collector, PrivilegeMode};
use uplink_core::identity::AppIdentity;
use uplink_proto::pillar::{PillarCommand, PillarTopic};
use uplink_proto::query::{EventQuery, HistoryQuery, SeriesPoint};
use uplink_proto::resources::{SeriesDescriptor, SeriesKey};
use uplink_proto::{network, reachability, resources, updates};

use super::catalog::{decode, encode};
use super::router::{PillarRoute, RouteOutcome, RouteSubscription};
use super::PillarError;

const EVENT_BUFFER: usize = 16;
const AGENT_ONLY: &str = "this pillar needs the agent";
const NO_HISTORY: &str = "history is recorded by the agent";
const NO_ACTIVITY: &str = "activity detection needs the agent's first-seen history";
const NO_TARGETS: &str = "reachability targets are managed by the agent";
const NO_UPDATES: &str = "update status is unknown while the agent is unreachable";
const SANDBOXED: &str = "The Flatpak app needs the Arcane Uplink service to show this";

/// Fallback persistence: writes are dropped, history reads are unavailable.
struct NoPersistence;

fn no_history<T>() -> Result<T, PersistError> {
    Err(PersistError(NO_HISTORY.into()))
}

#[async_trait]
impl MetricSink for NoPersistence {
    async fn record(&self, _samples: Vec<MetricSample>) -> Result<(), PersistError> {
        Ok(())
    }

    async fn list_series(&self) -> Result<Vec<SeriesDescriptor>, PersistError> {
        no_history()
    }

    async fn history(
        &self,
        _key: &SeriesKey,
        _query: HistoryQuery,
    ) -> Result<Vec<SeriesPoint>, PersistError> {
        no_history()
    }
}

#[async_trait]
impl FlowPersistence for NoPersistence {
    async fn upsert_identity(&self, _identity: AppIdentity) -> Result<(), PersistError> {
        Ok(())
    }

    async fn record_rollups(&self, _rows: Vec<network::FlowRollup>) -> Result<(), PersistError> {
        Ok(())
    }

    async fn query_flows(
        &self,
        _query: EventQuery,
        _app_identity_id: Option<String>,
    ) -> Result<Vec<network::FlowRollup>, PersistError> {
        no_history()
    }

    async fn traffic_history(
        &self,
        _app_identity_id: Option<String>,
        _query: HistoryQuery,
    ) -> Result<network::TrafficHistory, PersistError> {
        no_history()
    }

    async fn list_apps(&self, _query: EventQuery) -> Result<Vec<network::AppRef>, PersistError> {
        no_history()
    }

    async fn map_snapshot(
        &self,
        _query: network::MapSnapshotQuery,
    ) -> Result<network::MapSnapshot, PersistError> {
        no_history()
    }

    async fn map_activity(
        &self,
        _query: network::MapActivityQuery,
    ) -> Result<network::MapActivity, PersistError> {
        no_history()
    }

    async fn flow_table(
        &self,
        _query: network::FlowTableQuery,
    ) -> Result<network::FlowTable, PersistError> {
        no_history()
    }

    async fn known_app_ids(&self) -> Result<Vec<String>, PersistError> {
        Ok(Vec::new())
    }
}

#[async_trait]
impl ProbePersistence for NoPersistence {
    async fn record_run(&self, _run: &reachability::ProbeRun) -> Result<(), PersistError> {
        Ok(())
    }

    async fn query_runs(
        &self,
        _target_id: &str,
        _query: EventQuery,
    ) -> Result<Vec<reachability::ProbeRun>, PersistError> {
        no_history()
    }

    async fn latency_history(
        &self,
        _target_id: &str,
        _query: HistoryQuery,
    ) -> Result<Vec<SeriesPoint>, PersistError> {
        no_history()
    }
}

/// `Err(reason)` when the fallback cannot serve the call.
type Support<V> = fn(&V) -> Result<(), &'static str>;

fn resources_command(command: &resources::Command) -> Result<(), &'static str> {
    match command {
        resources::Command::Read(
            resources::ReadCommand::Snapshot
            | resources::ReadCommand::Processes { .. }
            | resources::ReadCommand::Settings
            | resources::ReadCommand::ProbeCpuSensor
            | resources::ReadCommand::MemoryBreakdown,
        ) => Ok(()),
        _ => Err(NO_HISTORY),
    }
}

fn network_command(command: &network::Command) -> Result<(), &'static str> {
    match command {
        network::Command::Read(
            network::ReadCommand::Live
            | network::ReadCommand::Capabilities
            | network::ReadCommand::Settings,
        ) => Ok(()),
        _ => Err(NO_HISTORY),
    }
}

fn network_topic(topic: &network::Topic) -> Result<(), &'static str> {
    match topic {
        network::Topic::Live { .. } => Ok(()),
        network::Topic::Activity => Err(NO_ACTIVITY),
    }
}

fn reachability_command(command: &reachability::Command) -> Result<(), &'static str> {
    match command {
        reachability::Command::Read(reachability::ReadCommand::Capabilities) => Ok(()),
        reachability::Command::Read(reachability::ReadCommand::Events { .. }) => Err(NO_HISTORY),
        _ => Err(NO_TARGETS),
    }
}

fn reachability_topic(_topic: &reachability::Topic) -> Result<(), &'static str> {
    Err(NO_TARGETS)
}

fn any_topic<V>(_topic: &V) -> Result<(), &'static str> {
    Ok(())
}

#[async_trait]
trait FallbackPillar: Send + Sync {
    async fn start(&self);
    async fn stop(&self);
    async fn request(&self, command: Value) -> Result<RouteOutcome, PillarError>;
    async fn subscribe(&self, topic: Value) -> Result<RouteSubscription, PillarError>;
}

struct Served<C: PillarCommand, T: PillarTopic> {
    backend: SharedBackend<C, T>,
    collectors: Vec<Arc<dyn Collector>>,
    start_collectors: bool,
    command: Support<C>,
    topic: Support<T>,
}

fn served<C: PillarCommand, T: PillarTopic>(
    parts: PillarParts<C, T>,
    start_collectors: bool,
    command: Support<C>,
    topic: Support<T>,
) -> Arc<dyn FallbackPillar> {
    Arc::new(Served {
        backend: parts.backend,
        collectors: parts.collectors,
        start_collectors,
        command,
        topic,
    })
}

#[async_trait]
impl<C: PillarCommand, T: PillarTopic> FallbackPillar for Served<C, T> {
    async fn start(&self) {
        if self.start_collectors {
            for collector in &self.collectors {
                let _ = collector.start().await;
            }
        }
    }

    async fn stop(&self) {
        for collector in &self.collectors {
            let _ = collector.stop().await;
        }
    }

    async fn request(&self, command: Value) -> Result<RouteOutcome, PillarError> {
        let command = decode::<C>(&command)?;
        if let Err(reason) = (self.command)(&command) {
            return Ok(RouteOutcome::Degraded {
                reason: reason.into(),
            });
        }
        let ctx = BackendContext::in_process();
        let response = self.backend.handle(command, &ctx).await?;
        Ok(RouteOutcome::Data(encode(&response)?))
    }

    async fn subscribe(&self, topic: Value) -> Result<RouteSubscription, PillarError> {
        let topic = decode::<T>(&topic)?;
        if let Err(reason) = (self.topic)(&topic) {
            return Ok(RouteSubscription::Degraded {
                reason: reason.into(),
            });
        }
        let ctx = BackendContext::in_process();
        let mut events = self.backend.subscribe(topic, &ctx).await?;
        let (tx, rx) = mpsc::channel(EVENT_BUFFER);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = tx.closed() => break,
                    event = events.recv() => {
                        let Some(event) = event else { break };
                        let Ok(value) = encode(&event) else { continue };
                        if tx.send(value).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });
        Ok(RouteSubscription::Stream(rx))
    }
}

/// Builds and starts `pillar` off the async workers; `Err(reason)` when it
/// cannot be served in-process.
async fn build_pillar(pillar: &str) -> Result<Arc<dyn FallbackPillar>, String> {
    let name = pillar.to_string();
    let built = tokio::task::spawn_blocking(move || {
        let ctx = PillarBuildContext::in_memory(PrivilegeMode::Degraded);
        let store = Arc::new(NoPersistence);
        match name.as_str() {
            resources::PILLAR => uplink_collectors::resources::service::build(&ctx, store)
                .map(|parts| served(parts, true, resources_command, any_topic)),
            network::PILLAR => uplink_collectors::network::service::build(&ctx, store)
                .map(|parts| served(parts, true, network_command, network_topic)),
            reachability::PILLAR => uplink_collectors::reachability::service::build(&ctx, store)
                .map(|parts| served(parts, false, reachability_command, reachability_topic)),
            updates::PILLAR => return Err(NO_UPDATES.to_string()),
            _ => return Err(AGENT_ONLY.to_string()),
        }
        .map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| err.to_string())??;
    built.start().await;
    Ok(built)
}

/// [`PillarRoute`] over the in-process collectors.
#[derive(Default)]
pub struct FallbackRoute {
    /// Inside a Flatpak.
    sandboxed: bool,
    pillars: Mutex<HashMap<String, Arc<dyn FallbackPillar>>>,
}

impl FallbackRoute {
    pub fn new(sandboxed: bool) -> Self {
        Self {
            sandboxed,
            ..Self::default()
        }
    }

    async fn pillar(&self, name: &str) -> Result<Arc<dyn FallbackPillar>, String> {
        if self.sandboxed {
            return Err(SANDBOXED.into());
        }
        let mut pillars = self.pillars.lock().await;
        if let Some(pillar) = pillars.get(name) {
            return Ok(Arc::clone(pillar));
        }
        let pillar = build_pillar(name).await?;
        pillars.insert(name.to_string(), Arc::clone(&pillar));
        Ok(pillar)
    }
}

#[async_trait]
impl PillarRoute for FallbackRoute {
    async fn request(&self, pillar: &str, command: Value) -> Result<RouteOutcome, PillarError> {
        match self.pillar(pillar).await {
            Ok(pillar) => pillar.request(command).await,
            Err(reason) => Ok(RouteOutcome::Degraded { reason }),
        }
    }

    async fn subscribe(
        &self,
        pillar: &str,
        topic: Value,
    ) -> Result<RouteSubscription, PillarError> {
        match self.pillar(pillar).await {
            Ok(pillar) => pillar.subscribe(topic).await,
            Err(reason) => Ok(RouteSubscription::Degraded { reason }),
        }
    }

    async fn release(&self) {
        let released: Vec<_> = self
            .pillars
            .lock()
            .await
            .drain()
            .map(|(_, pillar)| pillar)
            .collect();
        for pillar in released {
            pillar.stop().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use uplink_proto::events;

    /// Events live only in the agent's store, so the UI gets a degraded
    /// answer it can render as an empty state.
    #[tokio::test]
    async fn events_are_degraded_without_the_agent() {
        let route = FallbackRoute::default();
        match route
            .request(events::PILLAR, json!({ "Read": "UnreadCount" }))
            .await
        {
            Ok(RouteOutcome::Degraded { reason }) => assert_eq!(reason, AGENT_ONLY),
            _ => panic!("events must be degraded in the fallback"),
        }
        match route.subscribe(events::PILLAR, json!("Stream")).await {
            Ok(RouteSubscription::Degraded { reason }) => assert_eq!(reason, AGENT_ONLY),
            _ => panic!("event streams must be degraded in the fallback"),
        }
    }

    /// Entity actions only exist in the agent, so the app hides them rather
    /// than ever running them in-process.
    #[tokio::test]
    async fn entity_actions_need_the_agent() {
        let route = FallbackRoute::default();
        for command in [
            json!({ "Read": "Capabilities" }),
            json!({ "Act": { "command": "ListDeletedOpenFiles" } }),
        ] {
            match route.request(uplink_proto::actions::PILLAR, command).await {
                Ok(RouteOutcome::Degraded { reason }) => assert_eq!(reason, AGENT_ONLY),
                _ => panic!("entity actions must be degraded in the fallback"),
            }
        }
    }

    #[tokio::test]
    async fn a_flatpak_collects_nothing_itself() {
        let route = FallbackRoute::new(true);
        for (pillar, command) in [
            (resources::PILLAR, json!({ "Read": "Snapshot" })),
            (network::PILLAR, json!({ "Read": "Live" })),
            (reachability::PILLAR, json!({ "Read": "Capabilities" })),
        ] {
            match route.request(pillar, command).await {
                Ok(RouteOutcome::Degraded { reason }) => assert_eq!(reason, SANDBOXED),
                _ => panic!("{pillar} must not be collected in a Flatpak"),
            }
        }
        for (pillar, topic) in [
            (
                resources::PILLAR,
                json!({ "Snapshot": { "interval_ms": 1000 } }),
            ),
            (network::PILLAR, json!({ "Live": { "interval_ms": 1000 } })),
        ] {
            match route.subscribe(pillar, topic).await {
                Ok(RouteSubscription::Degraded { reason }) => assert_eq!(reason, SANDBOXED),
                _ => panic!("{pillar} must not be streamed in a Flatpak"),
            }
        }
        assert!(
            route.pillars.lock().await.is_empty(),
            "no collector started"
        );
    }

    /// Without the agent nothing checked for releases, so the fallback must
    /// say "unknown" rather than answer with any status at all.
    #[tokio::test]
    async fn updates_are_unknown_without_the_agent() {
        let route = FallbackRoute::default();
        for command in [json!({ "Read": "Status" }), json!({ "Read": "Settings" })] {
            match route.request(updates::PILLAR, command).await {
                Ok(RouteOutcome::Degraded { reason }) => assert_eq!(reason, NO_UPDATES),
                _ => panic!("updates must be degraded in the fallback"),
            }
        }
        match route.subscribe(updates::PILLAR, json!("Status")).await {
            Ok(RouteSubscription::Degraded { reason }) => assert_eq!(reason, NO_UPDATES),
            _ => panic!("update events must be degraded in the fallback"),
        }
    }
}
