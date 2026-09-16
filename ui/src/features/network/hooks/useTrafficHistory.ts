import { useMemo } from "react";

import { usePillarQuery, type UsePillarQueryResult } from "../../../app/ipc/pillars";
import type { generated } from "../../../app/ipc/pillars";
import { networkCommands, pickResponse } from "../api/networkClient";
import { pointCountFromPixelWidth } from "../../../design";
import { timeRangeFor, type HistoryRangeId } from "../lib/timeRanges";

type TrafficHistory = generated.network.TrafficHistory;

/**
 * Per-app up/down rate history (plan step 5), sized to the chart's rendered
 * pixel width per the point-count pattern in
 * `ui/src/design/components/TimeSeries/pointCountFromPixelWidth.ts` (item
 * 3-1's dedicated range-to-point-count module isn't merged yet, per the
 * plan step's fallback instruction).
 */
export function useTrafficHistory(
  appIdentityId: string,
  rangeId: HistoryRangeId,
  pixelWidth: number,
): UsePillarQueryResult<TrafficHistory> {
  const maxPoints = pointCountFromPixelWidth(pixelWidth, { maxPoints: 2000 });
  const command = useMemo(
    () => networkCommands.trafficHistory(appIdentityId, timeRangeFor(rangeId), maxPoints),
    [appIdentityId, rangeId, maxPoints],
  );
  const result = usePillarQuery("network", command);
  return {
    ...result,
    data: pickResponse<TrafficHistory>(result.data, "TrafficHistory"),
  };
}
