import { useMemo } from "react";

import { usePillarQuery, type UsePillarQueryResult } from "../../../app/ipc/pillars";
import type { generated } from "../../../app/ipc/pillars";
import { pickResponse, reachabilityCommands } from "../api/reachabilityClient";
import { pointCountFromPixelWidth } from "../../../design";
import { timeRangeFor, type HistoryRangeId } from "../lib/timeRanges";

type SeriesPoint = generated.query.SeriesPoint;

/** Per-target RTT history (plan step 9), sized to the chart's rendered pixel width. */
export function useLatencyHistory(
  targetId: string,
  rangeId: HistoryRangeId,
  pixelWidth: number,
): UsePillarQueryResult<SeriesPoint[]> {
  const maxPoints = pointCountFromPixelWidth(pixelWidth, { maxPoints: 2000 });
  const command = useMemo(
    () =>
      reachabilityCommands.latencyHistory(targetId, {
        range: timeRangeFor(rangeId),
        max_points: maxPoints,
      }),
    [targetId, rangeId, maxPoints],
  );
  const result = usePillarQuery("reachability", command);
  return {
    ...result,
    data: pickResponse<SeriesPoint[]>(result.data, "LatencyHistory"),
  };
}
