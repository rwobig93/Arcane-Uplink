import { memo, useCallback, useMemo } from "react";
import type uPlot from "uplot";

import { Gauge, Panel, TimeSeries } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { useUiStore } from "../../../app/store/uiStore";
import { useSeededSparkline } from "../hooks/useSeededSparkline";
import type { SparklinePoint } from "../hooks/useSparklineBuffer";
import {
  cpuPercent,
  diskBusyPercent,
  diskBusySeriesKey,
  gpuPercent,
  memoryPercent,
  networkRingDetail,
  networkUtilPercent,
} from "../lib/overviewMetrics";

type ResourceSnapshot = generated.resources.ResourceSnapshot;
type SeriesKey = generated.resources.SeriesKey;
type SeriesPoint = generated.query.SeriesPoint;

export interface OverviewHudProps {
  snapshot: ResourceSnapshot | null;
}

export interface RingSpec {
  key: string;
  label: string;
  value: number | null;
  /** The snapshot's own timestamp - shared by every ring in one tick. `useSparklineBuffer`
   * timestamps points from this (source data) rather than the wall clock, so it stays a pure
   * function of its arguments; see that hook's docs. */
  ts: number | null;
  status: "success" | "warning" | "danger" | "info";
  /**
   * The single stored series this ring's value/sparkline is seeded from, or `null` when no
   * series can be safely matched this tick (e.g. the disk ring when the selected disk's name is
   * empty or shared with another disk - see `overviewMetrics.diskBusySeriesKey`). `null` rings
   * run live-only (`useSeededSparkline`'s fallback, unknown seed) rather than approximating a
   * backfill from the wrong series.
   */
  seriesKey: SeriesKey | null;
  toValue?: (point: SeriesPoint) => number | null;
  /** Optional detail line under the sparkline (item 20-2: the Network ring's primary interface
   * name + effective link speed and its source). */
  detail?: string | null;
}

// Module-level so identity is stable across renders (`useSeededSparkline`'s `command`/`seed`
// memoization keys off `seriesKey`; a fresh object literal per render would defeat it).
const CPU_SERIES_KEY: SeriesKey = { metric: "CpuTotalPct", instance: null };
const MEMORY_SERIES_KEY: SeriesKey = { metric: "MemoryUsedBytes", instance: null };
// Both are agent-recorded aggregate series (item 20-1: no instance) - unlike disk, their series
// key never depends on the current snapshot, so a fixed module-level key is always correct.
const NETWORK_UTIL_SERIES_KEY: SeriesKey = { metric: "NetworkUtilPct", instance: null };
const GPU_UTIL_SERIES_KEY: SeriesKey = { metric: "GpuUtilPct", instance: null };
/** Every ring's sparkline is pinned to a fixed 0-100% scale (item 20-2 step 1) rather than
 * autoscaling to the visible window's min/max - see the uPlot gotcha in
 * `.claude/memories/repo/library-gotchas.md`. */
const RING_Y_RANGE: [number, number] = [0, 100];

function statusFor(value: number | null): "success" | "warning" | "danger" | "info" {
  if (value === null) return "info";
  if (value >= 90) return "danger";
  if (value >= 70) return "warning";
  return "success";
}

function sparklineData(buffer: SparklinePoint[]): uPlot.AlignedData {
  return [buffer.map((point) => point.ts / 1000), buffer.map((point) => point.value)];
}

/** One gauge ring + sparkline (plan step 4), time-windowed and back-filled from stored history
 * (plan item 6-9) via `useSeededSparkline`. */
function ResourceRingImpl({ spec }: { spec: RingSpec }) {
  const point = useMemo<SparklinePoint | null>(
    () => (spec.value === null || spec.ts === null ? null : { ts: spec.ts, value: spec.value }),
    [spec.value, spec.ts],
  );
  const buffer = useSeededSparkline(point, {
    seriesKey: spec.seriesKey,
    toValue: spec.toValue,
  });
  return (
    <Panel className="au-resources__ring-panel">
      <div className="au-resources__ring">
        <Gauge
          value={spec.value ?? 0}
          label={spec.label}
          status={spec.status}
          loading={spec.value === null}
        />
        <TimeSeries
          data={sparklineData(buffer)}
          series={[{ label: spec.label }]}
          height={40}
          yRange={RING_Y_RANGE}
          empty={buffer.length < 2}
          emptyMessage=""
        />
        {spec.detail && <p className="au-resources__ring-detail">{spec.detail}</p>}
      </div>
    </Panel>
  );
}

/**
 * `React.memo` comparator for `ResourceRing`: `OverviewHud` rebuilds a fresh `RingSpec` object
 * literal every render (`rings`, below) since the snapshot itself is a new object every 1 Hz tick
 * - a plain `React.memo(ResourceRingImpl)` would therefore be a no-op. Compares the primitive
 * fields the render actually depends on instead. `seriesKey`/`toValue` are compared by reference
 * rather than value - both are already held stable by the module-level `*_SERIES_KEY` constants
 * and `memoryToValue`'s `useCallback` below, so a reference comparison is correct and cheap.
 *
 * `ts` is included deliberately, even though it means a ring can't skip a render on a genuine
 * tick: `useSeededSparkline`/`useSparklineBuffer` merge a new point into the sparkline's history
 * during their own render pass (an "adjust state during render" pattern - see that hook's docs),
 * not in an effect. If this comparator ignored `ts`, a real tick would bail out the render and the
 * hook would never run, silently dropping that tick's point from the sparkline. Excluding a
 * changed `value` (or a number <-> unknown transition) would be a correctness bug for the same
 * reason `CpuHeatmap`'s comparator treats a known/unknown transition as unequal.
 */
function ringPropsEqual(prev: { spec: RingSpec }, next: { spec: RingSpec }): boolean {
  const a = prev.spec;
  const b = next.spec;
  return (
    a.value === b.value &&
    a.ts === b.ts &&
    a.status === b.status &&
    a.label === b.label &&
    a.seriesKey === b.seriesKey &&
    a.toValue === b.toValue &&
    a.detail === b.detail
  );
}

export const ResourceRing = memo(ResourceRingImpl, ringPropsEqual);

/**
 * Overview HUD (plan step 4): `Gauge` rings for CPU/mem/disk/net/GPU with
 * small sparklines underneath, fed by the 1s live subscription. GPU is
 * omitted (not zero-filled) on machines with no reported GPU.
 *
 * Disk shows I/O busy % of the selected disk (`uiStore.overviewDisk`, else the system disk) and
 * Network shows primary-interface link utilisation - both agent-recorded series (item 20-1), not
 * the disk-capacity/assumed-bandwidth approximations this HUD used before item 20-2.
 */
export function OverviewHud({ snapshot }: OverviewHudProps) {
  // `MemoryUsedBytes` is stored as bytes, not the pct this ring displays - convert using the
  // *current* snapshot's total as the denominator for historical points too, since total memory
  // is effectively constant over a 5-minute window. `useCallback` keeps the reference stable
  // across renders (see `UseSeededSparklineOptions.toValue`), only changing if that total does.
  const memoryTotalBytes = snapshot?.memory.total_bytes ?? 0;
  const memoryToValue = useCallback(
    (point: SeriesPoint): number | null =>
      memoryTotalBytes > 0 ? (point.value / memoryTotalBytes) * 100 : null,
    [memoryTotalBytes],
  );

  // The Disk ring's preferred disk (item 20-18); `null` means "the system disk".
  const overviewDisk = useUiStore((s) => s.overviewDisk);
  // Only the matched disk's *name* drives the series key's identity (see
  // `overviewMetrics.diskBusySeriesKey`) - rebuilding the key object only when that name changes
  // (not on every snapshot tick) keeps it stable the same way `CPU_SERIES_KEY` is, per
  // `useSeededSparkline`'s memoization note above.
  const diskInstance = diskBusySeriesKey(snapshot, overviewDisk)?.instance ?? null;
  const diskSeriesKey = useMemo<SeriesKey | null>(
    () => (diskInstance === null ? null : { metric: "DiskBusyPct", instance: diskInstance }),
    [diskInstance],
  );

  const ts = snapshot?.ts_unix_ms ?? null;

  const rings: RingSpec[] = [
    {
      key: "cpu",
      label: "CPU",
      value: cpuPercent(snapshot),
      ts,
      status: statusFor(cpuPercent(snapshot)),
      seriesKey: CPU_SERIES_KEY,
    },
    {
      key: "memory",
      label: "Memory",
      value: memoryPercent(snapshot),
      ts,
      status: statusFor(memoryPercent(snapshot)),
      seriesKey: MEMORY_SERIES_KEY,
      toValue: memoryToValue,
    },
    {
      key: "disk",
      label: "Disk",
      value: diskBusyPercent(snapshot, overviewDisk),
      ts,
      status: statusFor(diskBusyPercent(snapshot, overviewDisk)),
      // I/O busy %, not capacity used (see `overviewMetrics.diskBusyPercent`) - `null` (live-only)
      // when the selected disk's name can't be safely matched to a stored series.
      seriesKey: diskSeriesKey,
    },
    {
      key: "network",
      label: "Network",
      value: networkUtilPercent(snapshot),
      ts,
      status: statusFor(networkUtilPercent(snapshot)),
      // Agent-recorded primary-interface link utilisation (see
      // `overviewMetrics.networkUtilPercent`/`NetworkUtilPct`).
      seriesKey: NETWORK_UTIL_SERIES_KEY,
      detail: networkRingDetail(snapshot),
    },
  ];
  const gpu = gpuPercent(snapshot);
  if (snapshot && snapshot.gpus.length > 0) {
    rings.push({
      key: "gpu",
      label: "GPU",
      value: gpu,
      ts,
      status: statusFor(gpu),
      // Busiest adapter, matching the agent's aggregate series (see
      // `overviewMetrics.gpuPercent`/`GpuUtilPct`).
      seriesKey: GPU_UTIL_SERIES_KEY,
    });
  }

  return (
    <div className="au-resources__hud">
      {rings.map((spec) => (
        <ResourceRing key={spec.key} spec={spec} />
      ))}
    </div>
  );
}
