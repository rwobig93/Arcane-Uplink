import { useMemo } from "react";

import { usePillarQuery, type UsePillarQueryResult } from "../../../app/ipc/pillars";
import type { generated } from "../../../app/ipc/pillars";
import { pickResponse, reachabilityCommands } from "../api/reachabilityClient";
import { timeRangeFor, type HistoryRangeId } from "../lib/timeRanges";

type ProbeRun = generated.reachability.ProbeRun;

const RUNS_LIMIT = 500;

/**
 * Raw run history for a target and range (plan step 9's loss/per-hop
 * charts, see `lib/runsHistory.ts` - there is no dedicated loss/per-hop
 * history read command, only `LatencyHistory`).
 */
export function useRunsHistory(
  targetId: string,
  rangeId: HistoryRangeId,
): UsePillarQueryResult<ProbeRun[]> {
  const command = useMemo(
    () => reachabilityCommands.runs(targetId, { range: timeRangeFor(rangeId), limit: RUNS_LIMIT }),
    [targetId, rangeId],
  );
  const result = usePillarQuery("reachability", command);
  return {
    ...result,
    data: pickResponse<ProbeRun[]>(result.data, "Runs"),
  };
}
