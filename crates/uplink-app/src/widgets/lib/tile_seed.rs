//! Maps the host's history seed onto the tiles a widget shows.
//!
//! Every tile's reading is a linear function of one stored series (or, for the network tiles,
//! of the per-timestamp sum across interfaces), so a metric, an instance and a factor describe
//! each one. Mirrors the live readings in [`super::tiles`] - same sensor, same totals - so a
//! seeded point and the live point after it share one scale.

use std::collections::{BTreeMap, HashMap};

use uplink_host::widgets::seed::SeedSeries;
use uplink_proto::resources::{ResourceMetric, ResourceSnapshot};

use super::sparkline::SparklineSeed;
use super::tiles::{
    cpu_temp_reading, disk_busy_name_from_tile_id, disk_name_from_tile_id, network_tile_parts,
    NetworkDirection, NetworkSelection,
};

/// Where a tile's plotted value comes from in the stored series.
#[derive(Debug, Clone, PartialEq)]
pub struct TileSource {
    pub metric: ResourceMetric,
    /// `None` is the metric's instance-less series. Ignored when `sum`.
    pub instance: Option<String>,
    /// Sum every instance per timestamp (network totals across interfaces).
    pub sum: bool,
    /// Factor from the stored unit onto the tile's display scale.
    pub scale: f64,
}

impl TileSource {
    fn single(metric: ResourceMetric, instance: Option<String>, scale: f64) -> Self {
        Self {
            metric,
            instance,
            sum: false,
            scale,
        }
    }
}

/// The stored series behind a tile, or `None` when there is none: the hardware is gone, a
/// needed total is unknown, or the metric is not persisted (GPU temperature). Such tiles fill
/// from live data only.
pub fn tile_source(id: &str, snapshot: &ResourceSnapshot) -> Option<TileSource> {
    if let Some(name) = disk_busy_name_from_tile_id(id) {
        snapshot.disks.iter().find(|d| d.name == name)?;
        return Some(TileSource::single(
            ResourceMetric::DiskBusyPct,
            Some(name.to_owned()),
            1.0,
        ));
    }
    if let Some(name) = disk_name_from_tile_id(id) {
        let disk = snapshot
            .disks
            .iter()
            .find(|d| d.name == name && d.total_bytes > 0)?;
        return Some(TileSource::single(
            ResourceMetric::DiskUsedBytes,
            Some(name.to_owned()),
            100.0 / disk.total_bytes as f64,
        ));
    }
    if let Some((direction, Some(adapter))) = network_tile_parts(id) {
        snapshot.interfaces.iter().find(|i| i.name == adapter)?;
        let metric = match direction {
            NetworkDirection::In => ResourceMetric::NetRxBps,
            NetworkDirection::Out => ResourceMetric::NetTxBps,
        };
        return Some(TileSource::single(metric, Some(adapter.to_owned()), 1.0));
    }
    let gpu = snapshot.gpus.first();
    match id {
        "cpu-load" => Some(TileSource::single(ResourceMetric::CpuTotalPct, None, 1.0)),
        "cpu-temp" => cpu_temp_reading(Some(snapshot)).map(|reading| {
            TileSource::single(
                ResourceMetric::TemperatureCelsius,
                Some(reading.label.clone()),
                1.0,
            )
        }),
        "memory" => (snapshot.memory.total_bytes > 0).then(|| {
            TileSource::single(
                ResourceMetric::MemoryUsedBytes,
                None,
                100.0 / snapshot.memory.total_bytes as f64,
            )
        }),
        "gpu-load" => gpu.map(|gpu| {
            TileSource::single(ResourceMetric::GpuUtilPct, Some(gpu.index.to_string()), 1.0)
        }),
        "gpu-vram" => {
            let gpu = gpu?;
            let total = gpu.memory_total_bytes.filter(|t| *t > 0)?;
            Some(TileSource::single(
                ResourceMetric::GpuMemoryUsedBytes,
                Some(gpu.index.to_string()),
                100.0 / total as f64,
            ))
        }
        "waiting-cpu" | "waiting-memory" | "waiting-disk" => {
            let metric = match id {
                "waiting-cpu" => ResourceMetric::PressureCpuSomeAvg10,
                "waiting-memory" => ResourceMetric::PressureMemorySomeAvg10,
                _ => ResourceMetric::PressureIoSomeAvg10,
            };
            snapshot
                .pressure
                .is_some()
                .then(|| TileSource::single(metric, None, 1.0))
        }
        "network-in" | "network-out" => Some(TileSource {
            metric: if id == "network-in" {
                ResourceMetric::NetRxBps
            } else {
                ResourceMetric::NetTxBps
            },
            instance: None,
            sum: true,
            scale: 1.0,
        }),
        _ => None,
    }
}

/// The seed mapped onto a widget's tiles; built once per seed and tile list.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TileSeeds {
    by_tile: HashMap<String, SparklineSeed>,
}

impl TileSeeds {
    pub fn build(series: &[SeedSeries], snapshot: &ResourceSnapshot, ids: &[String]) -> Self {
        Self::build_with(series, snapshot, ids, &NetworkSelection::all())
    }

    /// [`TileSeeds::build`] with the interfaces the aggregate network tiles sum.
    pub fn build_with(
        series: &[SeedSeries],
        snapshot: &ResourceSnapshot,
        ids: &[String],
        selection: &NetworkSelection,
    ) -> Self {
        let by_tile = ids
            .iter()
            .filter_map(|id| {
                let source = tile_source(id, snapshot)?;
                let seed = if source.sum {
                    summed(series, &source, selection)
                } else {
                    single(series, &source)
                }?;
                Some((id.clone(), seed))
            })
            .collect();
        Self { by_tile }
    }

    pub fn is_empty(&self) -> bool {
        self.by_tile.is_empty()
    }

    /// This tile's history, or `None` when none was seeded.
    pub fn points_for(&self, id: &str) -> Option<&SparklineSeed> {
        self.by_tile.get(id)
    }
}

fn single(series: &[SeedSeries], source: &TileSource) -> Option<SparklineSeed> {
    let found = series
        .iter()
        .find(|s| s.key.metric == source.metric && s.key.instance == source.instance)?;
    Some(SparklineSeed {
        ts: found.ts.clone(),
        values: found.values.iter().map(|v| v * source.scale).collect(),
    })
}

/// Every instance summed per timestamp; only instances reporting at a timestamp contribute,
/// exactly like the live network tile.
fn summed(
    series: &[SeedSeries],
    source: &TileSource,
    selection: &NetworkSelection,
) -> Option<SparklineSeed> {
    let mut totals: BTreeMap<i64, f64> = BTreeMap::new();
    let mut any = false;
    let selected = |entry: &&SeedSeries| {
        entry
            .key
            .instance
            .as_deref()
            .is_none_or(|name| selection.includes(name))
    };
    for entry in series
        .iter()
        .filter(|s| s.key.metric == source.metric)
        .filter(selected)
    {
        any = true;
        for (ts, value) in entry.ts.iter().zip(&entry.values) {
            *totals.entry(*ts).or_default() += value * source.scale;
        }
    }
    any.then(|| SparklineSeed {
        ts: totals.keys().copied().collect(),
        values: totals.values().copied().collect(),
    })
}

#[cfg(test)]
mod tests {
    use uplink_proto::resources::SeriesKey;

    use uplink_proto::resources::TemperatureKind;

    use super::super::fixtures::{disk, gpu, pressure, snapshot, temperature, temperature_of_kind};
    use super::super::tiles::{build_tiles, disk_busy_tile_id, disk_tile_id};
    use super::*;
    use crate::config::NetworkRateUnit;

    fn snap() -> ResourceSnapshot {
        let mut s = snapshot();
        s.ts_unix_ms = 4_000;
        s.memory.total_bytes = 200;
        s.memory.used_bytes = 100;
        s
    }

    fn series(
        metric: ResourceMetric,
        instance: Option<&str>,
        ts: &[i64],
        values: &[f64],
    ) -> SeedSeries {
        SeedSeries {
            key: SeriesKey::new(metric, instance.map(str::to_owned)),
            ts: ts.to_vec(),
            values: values.to_vec(),
        }
    }

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|id| (*id).to_owned()).collect()
    }

    #[test]
    fn gpu_temperature_has_no_stored_series() {
        let mut s = snap();
        s.gpus = vec![gpu(5.0, 1, 4, 50.0)];
        assert_eq!(tile_source("gpu-temp", &s), None);
        assert_eq!(
            tile_source("gpu-load", &s).map(|t| t.metric),
            Some(ResourceMetric::GpuUtilPct)
        );
    }

    #[test]
    fn waiting_tiles_read_the_pressure_series_at_scale_one() {
        let mut s = snap();
        assert_eq!(tile_source("waiting-cpu", &s), None);
        s.pressure = Some(pressure(1.0, 2.0, 3.0, None));
        for (id, metric) in [
            ("waiting-cpu", ResourceMetric::PressureCpuSomeAvg10),
            ("waiting-memory", ResourceMetric::PressureMemorySomeAvg10),
            ("waiting-disk", ResourceMetric::PressureIoSomeAvg10),
        ] {
            assert_eq!(
                tile_source(id, &s),
                Some(TileSource::single(metric, None, 1.0)),
                "{id}"
            );
        }
    }

    #[test]
    fn an_unknown_total_means_no_stored_series() {
        let mut s = snap();
        s.memory.total_bytes = 0;
        assert_eq!(tile_source("memory", &s), None);
        assert_eq!(tile_source(&disk_tile_id("C:"), &snap()), None);
    }

    #[test]
    fn io_tiles_read_disk_busy_pct_at_scale_one() {
        let mut s = snap();
        let mut c = disk("C:", Some("C:\\"), 100, 10);
        c.busy_pct = Some(42.0);
        s.disks = vec![c];
        assert_eq!(
            tile_source(&disk_busy_tile_id("C:"), &s),
            Some(TileSource::single(
                ResourceMetric::DiskBusyPct,
                Some("C:".into()),
                1.0
            ))
        );
        assert_eq!(tile_source(&disk_busy_tile_id("D:"), &s), None);
    }

    #[test]
    fn history_reads_the_same_cpu_sensor_the_tile_shows() {
        let mut s = snap();
        s.temperatures = vec![
            temperature("acpitz", 30.0),
            temperature("Package CPU", 40.0),
        ];
        let tile = &build_tiles(Some(&s), &ids(&["cpu-temp"]), NetworkRateUnit::Bits)[0];
        assert_eq!(tile.value, "40°C");
        assert_eq!(
            tile_source("cpu-temp", &s),
            Some(TileSource::single(
                ResourceMetric::TemperatureCelsius,
                Some("Package CPU".into()),
                1.0
            ))
        );
    }

    #[test]
    fn cpu_temp_history_has_no_source_when_only_a_drive_reports() {
        let mut s = snap();
        s.temperatures = vec![temperature_of_kind(
            "nvme/Composite",
            33.0,
            TemperatureKind::Storage,
        )];
        assert_eq!(tile_source("cpu-temp", &s), None);
    }

    #[test]
    fn stored_values_are_scaled_onto_the_tile_scale() {
        let seeds = TileSeeds::build(
            &[
                series(
                    ResourceMetric::CpuTotalPct,
                    None,
                    &[1_000, 2_000],
                    &[10.0, 20.0],
                ),
                series(
                    ResourceMetric::MemoryUsedBytes,
                    None,
                    &[1_000, 2_000],
                    &[50.0, 100.0],
                ),
            ],
            &snap(),
            &ids(&["cpu-load", "memory"]),
        );
        assert_eq!(
            seeds.points_for("cpu-load"),
            Some(&SparklineSeed {
                ts: vec![1_000, 2_000],
                values: vec![10.0, 20.0]
            })
        );
        assert_eq!(
            seeds.points_for("memory"),
            Some(&SparklineSeed {
                ts: vec![1_000, 2_000],
                values: vec![25.0, 50.0]
            })
        );
    }

    #[test]
    fn interfaces_are_summed_per_timestamp() {
        let seeds = TileSeeds::build(
            &[
                series(
                    ResourceMetric::NetRxBps,
                    Some("eth0"),
                    &[1_000, 2_000],
                    &[10.0, 20.0],
                ),
                series(ResourceMetric::NetRxBps, Some("wlan0"), &[2_000], &[5.0]),
                series(ResourceMetric::NetTxBps, Some("eth0"), &[1_000], &[7.0]),
            ],
            &snap(),
            &ids(&["network-in", "network-out"]),
        );
        assert_eq!(
            seeds.points_for("network-in"),
            Some(&SparklineSeed {
                ts: vec![1_000, 2_000],
                values: vec![10.0, 25.0]
            })
        );
        assert_eq!(
            seeds.points_for("network-out"),
            Some(&SparklineSeed {
                ts: vec![1_000],
                values: vec![7.0]
            })
        );
    }

    #[test]
    fn network_seeds_follow_the_interface_selection_and_per_interface_ids() {
        let mut s = snap();
        s.interfaces = vec![
            crate::widgets::lib::fixtures::interface("eth0", None, None),
            crate::widgets::lib::fixtures::interface("wlan0", None, None),
        ];
        let data = [
            series(ResourceMetric::NetRxBps, Some("eth0"), &[1_000], &[10.0]),
            series(ResourceMetric::NetRxBps, Some("wlan0"), &[1_000], &[5.0]),
        ];
        let wanted = ids(&["network-in", "network-in@wlan0", "network-in@gone"]);
        let seeds =
            TileSeeds::build_with(&data, &s, &wanted, &NetworkSelection::only(ids(&["wlan0"])));
        let values = |id| seeds.points_for(id).map(|p| p.values.clone());
        assert_eq!(values("network-in"), Some(vec![5.0]));
        assert_eq!(values("network-in@wlan0"), Some(vec![5.0]));
        assert_eq!(values("network-in@gone"), None);
        let all = TileSeeds::build(&data, &s, &ids(&["network-in"]));
        assert_eq!(
            all.points_for("network-in").map(|p| p.values.clone()),
            Some(vec![15.0])
        );
    }

    #[test]
    fn tiles_without_a_series_stay_unseeded() {
        let seeds = TileSeeds::build(
            &[series(ResourceMetric::CpuTotalPct, None, &[1_000], &[10.0])],
            &snap(),
            &ids(&["cpu-load", "network-in", "cpu-temp", "unknown-tile"]),
        );
        assert!(seeds.points_for("cpu-load").is_some());
        for id in ["network-in", "cpu-temp", "unknown-tile"] {
            assert!(seeds.points_for(id).is_none(), "{id}");
        }
        assert!(TileSeeds::build(&[], &snap(), &ids(&["cpu-load"])).is_empty());
    }

    #[test]
    fn series_match_by_instance_never_by_metric_alone() {
        let mut s = snap();
        s.disks = vec![disk("C:", Some("C:\\"), 100, 10)];
        let seeds = TileSeeds::build(
            &[series(
                ResourceMetric::DiskUsedBytes,
                Some("D:"),
                &[1_000],
                &[25.0],
            )],
            &s,
            &ids(&["disk:C:"]),
        );
        assert!(seeds.points_for("disk:C:").is_none());
    }
}
