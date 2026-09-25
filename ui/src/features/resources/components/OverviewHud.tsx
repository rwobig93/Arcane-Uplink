import { memo, useCallback, useMemo } from "react";
import type uPlot from "uplot";

import { Gauge, Panel, TimeSeries } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { useSeededSparkline } from "../hooks/useSeededSparkline";
import type { SparklinePoint } from "../hooks/useSparklineBuffer";
import {
  cpuPercent,
  diskPercent,
  gpuPercent,
  memoryPercent,
  networkPercent,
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
   * The single stored series that matches this ring's value, or `null` when the ring is a
   * client-side aggregate across several series (disk/network/GPU - see `overviewMetrics`) that
   * the store has no single series for. `null` rings run live-only (`useSeededSparkline`'s
   * fallback) rather than approximating a multi-series backfill here.
   */
  seriesKey: SeriesKey | null;
  toValue?: (point: SeriesPoint) => number | null;
}

// Module-level so identity is stable across renders (`useSeededSparkline`'s `command`/`seed`
// memoization keys off `seriesKey`; a fresh object literal per render would defeat it).
const CPU_SERIES_KEY: SeriesKey = { metric: "CpuTotalPct", instance: null };
const MEMORY_SERIES_KEY: SeriesKey = { metric: "MemoryUsedBytes", instance: null };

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
          empty={buffer.length < 2}
          emptyMessage=""
        />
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
    a.toValue === b.toValue
  );
}

export const ResourceRing = memo(ResourceRingImpl, ringPropsEqual);

/**
 * Overview HUD (plan step 4): `Gauge` rings for CPU/mem/disk/net/GPU with
 * small sparklines underneath, fed by the 1s live subscription. GPU is
 * omitted (not zero-filled) on machines with no reported GPU.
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
      value: diskPercent(snapshot),
      ts,
      status: statusFor(diskPercent(snapshot)),
      // Aggregated across every reported disk (see `overviewMetrics.diskPercent`) - no single
      // stored series matches it, so this ring runs live-only.
      seriesKey: null,
    },
    {
      key: "network",
      label: "Network",
      value: networkPercent(snapshot),
      ts,
      status: statusFor(networkPercent(snapshot)),
      // Aggregated across every interface (see `overviewMetrics.networkPercent`) - live-only.
      seriesKey: null,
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
      // Averaged across every reported GPU (see `overviewMetrics.gpuPercent`) - live-only.
      seriesKey: null,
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
