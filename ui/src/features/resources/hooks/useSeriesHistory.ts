import { useMemo } from "react";

import {
  usePillarQuery,
  type UsePillarQueryResult,
  type generated,
} from "../../../app/ipc/pillars";
import { pickResponse, resourcesCommands } from "../api/resourcesClient";
import { timeRangeFor, type HistoryRangeId } from "../lib/timeRanges";

type SeriesHistory = generated.resources.SeriesHistory;
type ResourceMetric = generated.resources.ResourceMetric;

/**
 * One metric's history over the selected range (plan step 5), sized to the
 * chart's rendered pixel width via `useChartPointCount`. Per the plan's
 * Corrections (2026-09-15), the fallback marks this `degraded { reason }`
 * rather than serving it - callers must show the reason, not an empty
 * chart.
 */
export function useSeriesHistory(
  metric: ResourceMetric,
  instance: string | null,
  rangeId: HistoryRangeId,
  maxPoints: number,
): UsePillarQueryResult<SeriesHistory> {
  const command = useMemo(
    () => resourcesCommands.history({ metric, instance }, timeRangeFor(rangeId), maxPoints),
    [metric, instance, rangeId, maxPoints],
  );
  const result = usePillarQuery("resources", command);
  return { ...result, data: pickResponse<SeriesHistory>(result.data, "History") };
}
