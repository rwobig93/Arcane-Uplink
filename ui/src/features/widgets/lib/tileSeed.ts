import type { generated } from "../../../app/ipc/pillars";
import type { SparklineSeed } from "../hooks/useTileSparkline";
import { cpuTempReading, diskBusyNameFromTileId, diskNameFromTileId } from "./tiles";
import type { WidgetSeedSeries } from "./types";

type ResourceSnapshot = generated.resources.ResourceSnapshot;
type ResourceMetric = generated.resources.ResourceMetric;

/**
 * Where one tile's plotted value comes from in the stored series the host seeds
 * (`ui/src-tauri/src/widgets/seed.rs`). Every tile's reading is a linear function of one stored
 * series - or, for the network tiles, of the per-timestamp sum across interfaces - so a metric,
 * an instance and a factor describe all of them.
 */
export interface TileSource {
  metric: ResourceMetric;
  /** The instance to read; `null` is the metric's instance-less series. Ignored when `sum`. */
  instance: string | null;
  /** Sum every instance of `metric` per timestamp - the network tiles' total across interfaces. */
  sum: boolean;
  /** Factor from the stored unit onto the tile's display scale (bytes -> percent, etc). */
  scale: number;
}

/**
 * The stored series a tile's reading is built from, or `null` when there is none: the drive or
 * GPU is no longer reported, the total needed to turn bytes into a percentage is unknown, or -
 * for GPU temperature - the metric is not persisted at all (see `metric_samples` in
 * `uplink-collectors`). `null` leaves that tile live-only; its chart still spans the full
 * window, with a gap where there is no history.
 *
 * Mirrors `computeTile`'s `raw` in `tiles.ts` - the same sensor, the same totals, the same sum
 * across interfaces - so a seeded point and the live point that follows it are on one scale.
 */
export function tileSource(id: string, snapshot: ResourceSnapshot): TileSource | null {
  const busyName = diskBusyNameFromTileId(id);
  if (busyName !== null) {
    const disk = snapshot.disks.find((d) => d.name === busyName);
    // Already a 0-100 reading (unlike used-space below), so `scale: 1` - no total to divide by.
    return disk ? { metric: "DiskBusyPct", instance: busyName, sum: false, scale: 1 } : null;
  }

  const diskName = diskNameFromTileId(id);
  if (diskName !== null) {
    const disk = snapshot.disks.find((d) => d.name === diskName);
    return disk && disk.total_bytes > 0
      ? { metric: "DiskUsedBytes", instance: diskName, sum: false, scale: 100 / disk.total_bytes }
      : null;
  }

  const gpu = snapshot.gpus[0];
  switch (id) {
    case "cpu-load":
      return { metric: "CpuTotalPct", instance: null, sum: false, scale: 1 };
    case "cpu-temp": {
      const reading = cpuTempReading(snapshot);
      return reading === null
        ? null
        : { metric: "TemperatureCelsius", instance: reading.label, sum: false, scale: 1 };
    }
    case "memory":
      return snapshot.memory.total_bytes > 0
        ? {
            metric: "MemoryUsedBytes",
            instance: null,
            sum: false,
            scale: 100 / snapshot.memory.total_bytes,
          }
        : null;
    case "gpu-load":
      return gpu
        ? { metric: "GpuUtilPct", instance: String(gpu.index), sum: false, scale: 1 }
        : null;
    case "gpu-vram":
      return gpu && gpu.memory_total_bytes && gpu.memory_total_bytes > 0
        ? {
            metric: "GpuMemoryUsedBytes",
            instance: String(gpu.index),
            sum: false,
            scale: 100 / gpu.memory_total_bytes,
          }
        : null;
    case "network-in":
      return { metric: "NetRxBps", instance: null, sum: true, scale: 1 };
    case "network-out":
      return { metric: "NetTxBps", instance: null, sum: true, scale: 1 };
    // "gpu-temp" is deliberately absent: GPU temperature is not stored.
    default:
      return null;
  }
}

/**
 * The host's `widgets://feed` seed mapped onto the tiles a widget shows, built once per seed
 * (see `useTileSeeds`) and handed to each tile's `useTileSparkline`. Tiles with no stored
 * series simply get nothing back and fill live.
 */
export class TileSeeds {
  public static readonly EMPTY = new TileSeeds(new Map());

  readonly #byTile: Map<string, SparklineSeed>;

  private constructor(byTile: Map<string, SparklineSeed>) {
    this.#byTile = byTile;
  }

  public static build(
    series: readonly WidgetSeedSeries[],
    snapshot: ResourceSnapshot,
    tileIds: readonly string[],
  ): TileSeeds {
    const byTile = new Map<string, SparklineSeed>();
    for (const id of tileIds) {
      const source = tileSource(id, snapshot);
      if (source === null) continue;
      const seed = source.sum
        ? TileSeeds._summed(series, source)
        : TileSeeds._single(series, source);
      if (seed !== null) byTile.set(id, seed);
    }
    return byTile.size === 0 ? TileSeeds.EMPTY : new TileSeeds(byTile);
  }

  /** This tile's history, or `null` when none was seeded. Stable per instance. */
  public pointsFor(tileId: string): SparklineSeed | null {
    return this.#byTile.get(tileId) ?? null;
  }

  private static _single(
    series: readonly WidgetSeedSeries[],
    source: TileSource,
  ): SparklineSeed | null {
    const found = series.find(
      (entry) => entry.key.metric === source.metric && entry.key.instance === source.instance,
    );
    if (!found) return null;
    return {
      ts: found.ts,
      values: source.scale === 1 ? found.values : found.values.map((v) => v * source.scale),
    };
  }

  /**
   * Every instance of the metric summed per timestamp. Only the instances reporting at a given
   * timestamp contribute, which is exactly what the live tile does (`networkTile` adds up the
   * interfaces whose rate is known and ignores the rest).
   */
  private static _summed(
    series: readonly WidgetSeedSeries[],
    source: TileSource,
  ): SparklineSeed | null {
    const matches = series.filter((entry) => entry.key.metric === source.metric);
    if (matches.length === 0) return null;

    const totals = new Map<number, number>();
    for (const entry of matches) {
      for (let i = 0; i < entry.ts.length; i++) {
        totals.set(entry.ts[i], (totals.get(entry.ts[i]) ?? 0) + entry.values[i] * source.scale);
      }
    }
    const ordered = [...totals.entries()].sort((a, b) => a[0] - b[0]);
    return { ts: ordered.map(([ts]) => ts), values: ordered.map(([, value]) => value) };
  }
}
