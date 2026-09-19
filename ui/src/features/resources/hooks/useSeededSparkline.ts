import { useMemo } from "react";

import { usePillarQuery, type generated } from "../../../app/ipc/pillars";
import { pickResponse, resourcesCommands } from "../api/resourcesClient";
import { maxPointsForRange, timeRangeFor, type HistoryRangeId } from "../lib/timeRanges";
import { useSparklineBuffer, type SparklinePoint } from "./useSparklineBuffer";

type SeriesHistory = generated.resources.SeriesHistory;
type SeriesKey = generated.resources.SeriesKey;
type SeriesPoint = generated.query.SeriesPoint;

/** Fixed per 6-9's decision (2026-09-18): a 5-minute window, not a user-facing setting. */
const SPARKLINE_RANGE_ID: HistoryRangeId = "5m";
const SPARKLINE_WINDOW_MS = 5 * 60_000;

/** Default `toValue`: the stored point's raw value, unchanged - a stable reference so callers
 * who don't pass their own converter never cause `seed` to be recomputed every render. */
function identityValue(point: SeriesPoint): number {
  return point.value;
}

/** A `SeriesKey` whose command result is discarded - only used as a placeholder while the
 * query is `enabled: false` (`seriesKey === null`), since `resourcesCommands.history` always
 * needs some key to build a well-formed command. */
const DISABLED_SERIES_KEY: SeriesKey = { metric: "CpuTotalPct", instance: null };

export interface UseSeededSparklineOptions {
  /**
   * The stored series to back-fill the sparkline's window from, or `null` to skip history and
   * run live-only - e.g. a ring whose value is a client-side aggregate across several stored
   * series (disk/network/GPU) rather than one series the store can serve directly. Per the
   * plan's step 4, history is also skipped this way when the query itself fails/degrades.
   */
  seriesKey: SeriesKey | null;
  /** Maps one stored point's raw value onto the ring's display scale (e.g. bytes -> pct). Must
   * be a stable reference (module-level function or a `useCallback`) - a new function identity
   * every render defeats the seed memoization and re-merges the buffer on every render. */
  toValue?: (point: SeriesPoint) => number | null;
}

/**
 * `useSparklineBuffer` seeded from stored history (plan item 6-9): on mount, runs one
 * `resourcesCommands.history` query for the fixed 5-minute window and merges its points into the
 * buffer once it resolves, so the sparkline shows the full window immediately instead of only
 * data collected since the page loaded. Falls back to live-only (per the plan's step 4) whenever
 * `seriesKey` is `null` or the query never resolves to an `ok` reply (degraded/error/loading).
 *
 * `point` carries its own timestamp (see `useSparklineBuffer`) rather than this hook reading the
 * wall clock - pass e.g. `{ ts: snapshot.ts_unix_ms, value: cpuPercent(snapshot) }`.
 */
export function useSeededSparkline(
  point: SparklinePoint | null,
  { seriesKey, toValue = identityValue }: UseSeededSparklineOptions,
): SparklinePoint[] {
  const command = useMemo(
    () =>
      resourcesCommands.history(
        seriesKey ?? DISABLED_SERIES_KEY,
        timeRangeFor(SPARKLINE_RANGE_ID),
        maxPointsForRange(SPARKLINE_RANGE_ID),
      ),
    [seriesKey],
  );
  const { data } = usePillarQuery("resources", command, { enabled: seriesKey !== null });
  const history = pickResponse<SeriesHistory>(data, "History");

  const seed = useMemo<SparklinePoint[] | null>(() => {
    if (seriesKey === null || !history) return null;
    return history.points
      .map((historyPoint) => ({ ts: historyPoint.ts_unix_ms, value: toValue(historyPoint) }))
      .filter((historyPoint): historyPoint is SparklinePoint => historyPoint.value !== null);
  }, [seriesKey, history, toValue]);

  return useSparklineBuffer(point, SPARKLINE_WINDOW_MS, seed);
}
