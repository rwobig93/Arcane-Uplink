//! `link_speed_overrides` through the resources pillar backend:
//! a saved override round-trips through `SetSettings`/`Settings` (including
//! one for an interface that is not present), reaches the sampler on its next
//! tick, and an invalid override is refused with `BadRequest` without
//! touching what is stored.

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use async_trait::async_trait;
use uplink_collectors::error::{PersistError, SourceError};
use uplink_collectors::resources::common::{
    LinkRefresher, LinkTable, MetricSample, MetricSink, ResourceSampler,
};
use uplink_collectors::resources::service::build_parts;
use uplink_collectors::service::{BackendContext, PillarBuildContext, PillarParts};
use uplink_core::collector::PrivilegeMode;
use uplink_proto::error::ErrorCode;
use uplink_proto::query::{HistoryQuery, SeriesPoint};
use uplink_proto::resources::{
    Command, ConfigureCommand, CpuStats, EffectiveLinkSpeed, InterfaceStats, LinkSpeedSource,
    MemoryStats, ProcessSort, ProcessStats, ReadCommand, ResourceCapabilities, ResourceSettings,
    ResourceSnapshot, Response, SeriesDescriptor, SeriesKey, SystemStats, Topic,
};

/// Reports one interface, `eth0`, stamped from a fixed link table and
/// whatever settings the runtime hands this tick - so the snapshot shows
/// exactly which overrides reached the sampler.
struct LinkSampler;

impl ResourceSampler for LinkSampler {
    fn capabilities(&self) -> ResourceCapabilities {
        ResourceCapabilities::default()
    }

    fn sample(
        &mut self,
        settings: &ResourceSettings,
        _gather_processes: bool,
    ) -> Result<ResourceSnapshot, SourceError> {
        let mut interfaces = vec![InterfaceStats {
            name: "eth0".into(),
            rx_bps: Some(0.0),
            tx_bps: Some(0.0),
            rx_total_bytes: 0,
            tx_total_bytes: 0,
            link_speed_bps: None,
            is_primary: false,
            effective_link_speed: None,
        }];
        let table = LinkTable {
            speeds: HashMap::from([("eth0".to_string(), Some(1_000_000_000))]),
            primary: Some("eth0".into()),
        };
        LinkRefresher::stamp(&mut interfaces, &table, settings);
        Ok(ResourceSnapshot {
            ts_unix_ms: 1,
            cpu: CpuStats {
                total_pct: 1.0,
                per_core_pct: vec![],
                frequency_mhz: None,
                physical_cores: None,
            },
            memory: MemoryStats::default(),
            disks: vec![],
            interfaces,
            gpus: vec![],
            top_processes: vec![],
            system: SystemStats {
                uptime_secs: 1,
                load_average: None,
            },
            pressure: None,
            temperatures: vec![],
            capabilities: ResourceCapabilities::default(),
        })
    }

    fn processes(
        &mut self,
        _sort: ProcessSort,
        _limit: u32,
    ) -> Result<Vec<ProcessStats>, SourceError> {
        Ok(vec![])
    }
}

struct NullSink;

#[async_trait]
impl MetricSink for NullSink {
    async fn record(&self, _samples: Vec<MetricSample>) -> Result<(), PersistError> {
        Ok(())
    }

    async fn list_series(&self) -> Result<Vec<SeriesDescriptor>, PersistError> {
        Ok(Vec::new())
    }

    async fn history(
        &self,
        _key: &SeriesKey,
        _query: HistoryQuery,
    ) -> Result<Vec<SeriesPoint>, PersistError> {
        Ok(Vec::new())
    }
}

fn build() -> PillarParts<Command, Topic> {
    let ctx = PillarBuildContext::in_memory(PrivilegeMode::Degraded);
    build_parts(
        &ctx,
        std::sync::Arc::new(NullSink),
        Box::new(LinkSampler),
        "resources.test.link",
    )
    .expect("the shared sampler runtime builds")
}

async fn stored_settings(parts: &PillarParts<Command, Topic>) -> ResourceSettings {
    match parts
        .backend
        .handle(
            Command::Read(ReadCommand::Settings),
            &BackendContext::in_process(),
        )
        .await
        .expect("settings read")
    {
        Response::Settings(settings) => settings,
        other => panic!("unexpected response {other:?}"),
    }
}

async fn eth0_speed(parts: &PillarParts<Command, Topic>) -> Option<EffectiveLinkSpeed> {
    match parts
        .backend
        .handle(
            Command::Read(ReadCommand::Snapshot),
            &BackendContext::in_process(),
        )
        .await
        .expect("snapshot read")
    {
        Response::Snapshot(snapshot) => snapshot
            .interfaces
            .iter()
            .find(|iface| iface.name == "eth0")
            .and_then(|iface| iface.effective_link_speed),
        other => panic!("unexpected response {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn link_speed_overrides_round_trip_and_reach_the_sampler() {
    let parts = build();
    let settings = ResourceSettings {
        sample_interval_ms: 250,
        link_speed_overrides: BTreeMap::from([
            ("eth0".to_string(), 2_500_000_000),
            // Not a present interface: kept, not pruned.
            ("Wi-Fi 3".to_string(), 866_000_000),
        ]),
        ..ResourceSettings::default()
    };

    let response = parts
        .backend
        .handle(
            Command::Configure(ConfigureCommand::SetSettings(settings.clone())),
            &BackendContext::in_process(),
        )
        .await
        .expect("a valid override is accepted");
    assert_eq!(response, Response::Ack);
    assert_eq!(stored_settings(&parts).await, settings);

    // The next tick measures eth0 against the override, not the reported
    // 1 Gbps.
    let want = Some(EffectiveLinkSpeed {
        bps: 2_500_000_000,
        source: LinkSpeedSource::Override,
    });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let mut seen = eth0_speed(&parts).await;
    while seen != want && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
        seen = eth0_speed(&parts).await;
    }
    assert_eq!(seen, want);

    // Clearing the override reverts to the reported speed.
    parts
        .backend
        .handle(
            Command::Configure(ConfigureCommand::SetSettings(ResourceSettings {
                sample_interval_ms: 250,
                ..ResourceSettings::default()
            })),
            &BackendContext::in_process(),
        )
        .await
        .expect("clearing overrides is accepted");
    let want = Some(EffectiveLinkSpeed {
        bps: 1_000_000_000,
        source: LinkSpeedSource::Reported,
    });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let mut seen = eth0_speed(&parts).await;
    while seen != want && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
        seen = eth0_speed(&parts).await;
    }
    assert_eq!(seen, want);
}

#[tokio::test]
async fn an_invalid_override_is_refused_and_nothing_is_stored() {
    let parts = build();
    let valid = ResourceSettings {
        link_speed_overrides: BTreeMap::from([("eth0".to_string(), 100_000_000)]),
        ..ResourceSettings::default()
    };
    parts
        .backend
        .handle(
            Command::Configure(ConfigureCommand::SetSettings(valid.clone())),
            &BackendContext::in_process(),
        )
        .await
        .expect("a valid override is accepted");

    let zero = ResourceSettings {
        link_speed_overrides: BTreeMap::from([("eth0".to_string(), 0)]),
        ..ResourceSettings::default()
    };
    let err = parts
        .backend
        .handle(
            Command::Configure(ConfigureCommand::SetSettings(zero)),
            &BackendContext::in_process(),
        )
        .await
        .expect_err("a zero link speed is refused");
    assert_eq!(err.code, ErrorCode::BadRequest);
    assert_eq!(stored_settings(&parts).await, valid);
}
