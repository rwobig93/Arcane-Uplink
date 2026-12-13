//! History seed for widget tile sparklines.
//!
//! A widget window never opens a pillar subscription and never calls the
//! agent - everything it plots arrives on the widget feed ([`super::feed`]).
//! So the *host* fetches the last five minutes of the stored series the tiles
//! are built from, once, when the broadcast starts, and sends it as
//! [`super::WidgetFeed::Seed`]. A widget opened later replays the same seed
//! through [`super::WidgetManager::feed_replay`].
//!
//! Only the series tile values are derived from are fetched, and a family
//! whose tile aggregates or picks across instances (network throughput across
//! interfaces, the temperature sensor a tile shows) is seeded whole or not at
//! all: a partial family would understate a total or plot the wrong sensor,
//! and a wrong reading is worse than a gap.

use serde::Serialize;
use serde_json::Value;
use uplink_proto::query::{HistoryQuery, TimeRange, UnixMs};
use uplink_proto::resources::{
    Command, InterfaceStats, ReadCommand, ResourceMetric, ResourceSnapshot, Response, SeriesKey,
    PILLAR,
};

use super::source::PillarSource;
use crate::hostlog::host_log;
use crate::ipc::pillars::PillarReply;

/// Window the seed covers, matching the tile sparkline window.
pub const SEED_WINDOW_MS: i64 = 5 * 60 * 1_000;

/// Point ceiling per series. Five minutes of 1s samples is ~300 points; the
/// headroom keeps the store from downsampling, whose per-series LTTB would
/// pick *different* timestamps for each series and so break the per-timestamp
/// summing the network tiles do on the client.
const SEED_MAX_POINTS: u32 = 360;

/// Cap on series per seed - bounds both the history round trips at feed start
/// and the payload every widget window receives.
const MAX_SEED_SERIES: usize = 24;

/// One stored series in columnar form (`ts[i]` belongs to `values[i]`), which
/// is both the smallest wire shape and the shape the tile buffers merge.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SeedSeries {
    pub key: SeriesKey,
    pub ts: Vec<UnixMs>,
    pub values: Vec<f64>,
}

impl SeedSeries {
    /// `None` for a series the store has no points for - an absent series is a
    /// gap in the tile's chart, never a zero line.
    fn from_points(key: SeriesKey, points: Vec<uplink_proto::query::SeriesPoint>) -> Option<Self> {
        if points.is_empty() {
            return None;
        }
        let mut ts = Vec::with_capacity(points.len());
        let mut values = Vec::with_capacity(points.len());
        for point in points {
            ts.push(point.ts_unix_ms);
            values.push(point.value);
        }
        Some(Self { key, ts, values })
    }
}

/// Adds `family` only if all of it fits the remaining budget - see the module
/// docs on why a family is never seeded in part.
fn push_family(keys: &mut Vec<SeriesKey>, family: Vec<SeriesKey>) {
    if !family.is_empty() && keys.len() + family.len() <= MAX_SEED_SERIES {
        keys.extend(family);
    }
}

/// The stored series the widget tiles plot,
/// for the hardware this snapshot actually reports. GPU temperature is absent
/// on purpose: it is not persisted (see `metric_samples` in
/// `uplink-collectors`), so that tile starts from live data.
pub fn seed_keys(snapshot: &ResourceSnapshot) -> Vec<SeriesKey> {
    let mut keys = Vec::new();
    push_family(
        &mut keys,
        vec![SeriesKey::new(ResourceMetric::CpuTotalPct, None)],
    );
    push_family(
        &mut keys,
        vec![SeriesKey::new(ResourceMetric::MemoryUsedBytes, None)],
    );
    if let Some(gpu) = snapshot.gpus.first() {
        let index = gpu.index.to_string();
        let mut family = Vec::new();
        if gpu.util_pct.is_some() {
            family.push(SeriesKey::new(
                ResourceMetric::GpuUtilPct,
                Some(index.clone()),
            ));
        }
        if gpu.memory_used_bytes.is_some() {
            family.push(SeriesKey::new(
                ResourceMetric::GpuMemoryUsedBytes,
                Some(index),
            ));
        }
        push_family(&mut keys, family);
    }
    push_family(
        &mut keys,
        snapshot
            .temperatures
            .iter()
            .map(|reading| {
                SeriesKey::new(
                    ResourceMetric::TemperatureCelsius,
                    Some(reading.label.clone()),
                )
            })
            .collect(),
    );
    let interfaces = |metric, reported: fn(&&InterfaceStats) -> bool| -> Vec<SeriesKey> {
        snapshot
            .interfaces
            .iter()
            .filter(reported)
            .map(|iface| SeriesKey::new(metric, Some(iface.name.clone())))
            .collect()
    };
    push_family(
        &mut keys,
        interfaces(ResourceMetric::NetRxBps, |iface| iface.rx_bps.is_some()),
    );
    push_family(
        &mut keys,
        interfaces(ResourceMetric::NetTxBps, |iface| iface.tx_bps.is_some()),
    );
    push_family(
        &mut keys,
        snapshot
            .disks
            .iter()
            .filter(|disk| disk.total_bytes > 0)
            .map(|disk| SeriesKey::new(ResourceMetric::DiskUsedBytes, Some(disk.name.clone())))
            .collect(),
    );
    keys
}

/// Fetches every seed series for `snapshot`'s hardware. Empty when history is
/// unavailable (no agent: the in-process fallback answers `Degraded`, having
/// no store at all) - tiles then fill live, on the same fixed five-minute
/// axis, rather than showing invented values.
///
/// The range is anchored on the snapshot's own timestamp, not the wall clock,
/// so seed and live points share one clock - the same rule the tile buffers
/// follow.
pub async fn fetch_seed(
    pillars: &dyn PillarSource,
    snapshot: &ResourceSnapshot,
) -> Vec<SeedSeries> {
    let end = snapshot.ts_unix_ms.saturating_add(1);
    let range = TimeRange::new(end.saturating_sub(SEED_WINDOW_MS), end);
    let mut series = Vec::new();
    for key in seed_keys(snapshot) {
        match fetch_series(pillars, key, range).await {
            Ok(Some(found)) => series.push(found),
            Ok(None) => {}
            Err(reason) => {
                // Loud, and once: these failures are systemic (no agent, no
                // store), so the remaining round trips would all fail too.
                host_log!(
                    "widget: sparkline history unavailable ({reason}); \
                     tiles start from live data"
                );
                return Vec::new();
            }
        }
    }
    series
}

async fn fetch_series(
    pillars: &dyn PillarSource,
    key: SeriesKey,
    range: TimeRange,
) -> Result<Option<SeedSeries>, String> {
    let command = Command::Read(ReadCommand::History {
        series: key.clone(),
        query: HistoryQuery::new(range, SEED_MAX_POINTS),
    });
    let command: Value = serde_json::to_value(&command).map_err(|error| error.to_string())?;
    match pillars.request(PILLAR, command).await {
        Ok(PillarReply::Ok { data, .. }) => match serde_json::from_value::<Response>(data) {
            Ok(Response::History(history)) => Ok(SeedSeries::from_points(key, history.points)),
            Ok(other) => Err(format!("unexpected reply to a history request: {other:?}")),
            Err(error) => Err(error.to_string()),
        },
        Ok(PillarReply::Degraded { reason }) => Err(reason),
        Err(error) => Err(format!("{error:?}")),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use uplink_proto::query::SeriesPoint;

    use crate::ipc::pillars::PillarError;

    use super::*;

    fn snapshot(overrides: Value) -> ResourceSnapshot {
        let mut value = json!({
            "ts_unix_ms": 1_000,
            "cpu": { "total_pct": 1.0, "per_core_pct": [], "frequency_mhz": null },
            "memory": {
                "total_bytes": 8,
                "used_bytes": 4,
                "available_bytes": 4,
                "swap_total_bytes": 0,
                "swap_used_bytes": 0
            },
            "disks": [],
            "interfaces": [],
            "gpus": [],
            "top_processes": [],
            "system": { "uptime_secs": 0, "load_average": null },
            "pressure": null,
            "temperatures": [],
            "capabilities": {
                "cpu_frequency_available": false,
                "disk_io_available": false,
                "gpu_available": false,
                "per_process_gpu_available": false,
                "pressure_available": false,
                "load_average_available": false,
                "temperatures_available": false,
                "smart_available": false,
                "cpu_temps_requires": null,
                "cpu_temps_action_url": null
            }
        });
        let Value::Object(overrides) = overrides else {
            panic!("overrides must be an object");
        };
        let object = value.as_object_mut().expect("object");
        object.extend(overrides);
        serde_json::from_value(value).expect("snapshot fixture must parse")
    }

    fn key(metric: ResourceMetric, instance: Option<&str>) -> SeriesKey {
        SeriesKey::new(metric, instance.map(str::to_owned))
    }

    #[test]
    fn a_bare_snapshot_seeds_only_cpu_and_memory() {
        assert_eq!(
            seed_keys(&snapshot(json!({}))),
            vec![
                key(ResourceMetric::CpuTotalPct, None),
                key(ResourceMetric::MemoryUsedBytes, None),
            ]
        );
    }

    #[test]
    fn every_series_a_tile_plots_is_seeded_for_the_reported_hardware() {
        let keys = seed_keys(&snapshot(json!({
            "disks": [{
                "name": "C:", "mount_point": "C:\\", "total_bytes": 10, "used_bytes": 5,
                "read_bps": null, "write_bps": null, "smart": null
            }],
            "interfaces": [{
                "name": "eth0", "rx_bps": 1.0, "tx_bps": 2.0,
                "rx_total_bytes": 0, "tx_total_bytes": 0
            }],
            "gpus": [{
                "index": 0, "name": "gpu", "util_pct": 3.0, "memory_used_bytes": 4,
                "memory_total_bytes": 8, "temperature_c": 50.0
            }],
            "temperatures": [{ "label": "cpu", "celsius": 40.0 }],
        })));
        assert_eq!(
            keys,
            vec![
                key(ResourceMetric::CpuTotalPct, None),
                key(ResourceMetric::MemoryUsedBytes, None),
                key(ResourceMetric::GpuUtilPct, Some("0")),
                key(ResourceMetric::GpuMemoryUsedBytes, Some("0")),
                key(ResourceMetric::TemperatureCelsius, Some("cpu")),
                key(ResourceMetric::NetRxBps, Some("eth0")),
                key(ResourceMetric::NetTxBps, Some("eth0")),
                key(ResourceMetric::DiskUsedBytes, Some("C:")),
            ]
        );
    }

    #[test]
    fn instances_the_snapshot_reports_no_value_for_are_not_requested() {
        let keys = seed_keys(&snapshot(json!({
            "interfaces": [{
                "name": "lo", "rx_bps": null, "tx_bps": 2.0,
                "rx_total_bytes": 0, "tx_total_bytes": 0
            }],
            "gpus": [{
                "index": 1, "name": "gpu", "util_pct": null, "memory_used_bytes": 4,
                "memory_total_bytes": 8, "temperature_c": null
            }],
        })));
        assert_eq!(
            keys,
            vec![
                key(ResourceMetric::CpuTotalPct, None),
                key(ResourceMetric::MemoryUsedBytes, None),
                key(ResourceMetric::GpuMemoryUsedBytes, Some("1")),
                key(ResourceMetric::NetTxBps, Some("lo")),
            ]
        );
    }

    #[test]
    fn a_family_that_does_not_fit_the_budget_is_dropped_whole() {
        let interfaces: Vec<Value> = (0..MAX_SEED_SERIES)
            .map(|i| {
                json!({
                    "name": format!("eth{i}"), "rx_bps": 1.0, "tx_bps": 1.0,
                    "rx_total_bytes": 0, "tx_total_bytes": 0
                })
            })
            .collect();
        let keys = seed_keys(&snapshot(json!({
            "interfaces": interfaces,
            "disks": [{
                "name": "C:", "mount_point": null, "total_bytes": 10, "used_bytes": 5,
                "read_bps": null, "write_bps": null, "smart": null
            }],
        })));
        // Neither network family fits, so neither is seeded even in part - a
        // sum over some of the interfaces would understate the real total.
        assert!(!keys.iter().any(|k| matches!(
            k.metric,
            ResourceMetric::NetRxBps | ResourceMetric::NetTxBps
        )));
        assert!(keys.contains(&key(ResourceMetric::DiskUsedBytes, Some("C:"))));
        assert!(keys.len() <= MAX_SEED_SERIES);
    }

    #[test]
    fn a_series_with_no_stored_points_is_left_out_rather_than_seeded_empty() {
        let key = key(ResourceMetric::CpuTotalPct, None);
        assert_eq!(SeedSeries::from_points(key.clone(), Vec::new()), None);
        assert_eq!(
            SeedSeries::from_points(
                key.clone(),
                vec![
                    SeriesPoint {
                        ts_unix_ms: 1,
                        value: 2.0
                    },
                    SeriesPoint {
                        ts_unix_ms: 3,
                        value: 4.0
                    },
                ]
            ),
            Some(SeedSeries {
                key,
                ts: vec![1, 3],
                values: vec![2.0, 4.0],
            })
        );
    }

    #[test]
    fn the_seed_series_wire_shape_is_stable() {
        let series = SeedSeries {
            key: key(ResourceMetric::NetRxBps, Some("eth0")),
            ts: vec![1],
            values: vec![2.5],
        };
        assert_eq!(
            serde_json::to_value(&series).unwrap(),
            json!({
                "key": { "metric": "NetRxBps", "instance": "eth0" },
                "ts": [1],
                "values": [2.5]
            })
        );
    }

    struct ScriptedSource {
        reply: fn(&SeriesKey) -> Result<PillarReply, PillarError>,
    }

    #[async_trait::async_trait]
    impl PillarSource for ScriptedSource {
        async fn request(&self, _: &str, command: Value) -> Result<PillarReply, PillarError> {
            let command: Command = serde_json::from_value(command).expect("history command");
            let Command::Read(ReadCommand::History { series, .. }) = command else {
                panic!("expected a history read");
            };
            (self.reply)(&series)
        }

        fn subscribe(&self, _: &str, _: &str, _: Value) -> Result<u64, PillarError> {
            unreachable!("seed never subscribes")
        }

        fn unsubscribe(&self, _: u64) -> bool {
            false
        }
    }

    fn history_reply(key: &SeriesKey) -> Result<PillarReply, PillarError> {
        let history = Response::History(uplink_proto::resources::SeriesHistory {
            key: key.clone(),
            points: vec![SeriesPoint {
                ts_unix_ms: 1,
                value: 2.0,
            }],
        });
        Ok(PillarReply::Ok {
            source: crate::ipc::RouteMode::Agent,
            data: serde_json::to_value(history).unwrap(),
        })
    }

    #[tokio::test]
    async fn fetch_seed_collects_one_series_per_key() {
        let source = ScriptedSource {
            reply: history_reply,
        };
        let series = fetch_seed(&source, &snapshot(json!({}))).await;
        assert_eq!(series.len(), 2);
        assert_eq!(series[0].ts, vec![1]);
    }

    #[tokio::test]
    async fn fetch_seed_is_empty_when_history_is_unavailable() {
        let source = ScriptedSource {
            reply: |_| {
                Ok(PillarReply::Degraded {
                    reason: "no store".into(),
                })
            },
        };
        assert!(fetch_seed(&source, &snapshot(json!({}))).await.is_empty());
    }
}
