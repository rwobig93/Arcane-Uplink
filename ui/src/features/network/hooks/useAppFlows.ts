import { useMemo } from "react";

import { usePillarQuery, type UsePillarQueryResult } from "../../../app/ipc/pillars";
import type { generated } from "../../../app/ipc/pillars";
import { networkCommands, pickResponse } from "../api/networkClient";
import { timeRangeFor } from "../lib/timeRanges";

type FlowRollup = generated.network.FlowRollup;

export interface UseAppFlowsOptions {
  enabled?: boolean;
  limit?: number;
}

/**
 * On-expand per-app connection/endpoint detail (plan step 3): queried
 * lazily (`enabled`) only once a row is expanded, over the last hour of
 * recorded flow rollups for that app. The command (and its embedded time
 * range) is memoised on `appIdentityId`/`limit` only - recomputing
 * `timeRangeFor` on every render would change the query key each time
 * (wall-clock drift) and defeat caching/re-fetch semantics.
 */
export function useAppFlows(
  appIdentityId: string,
  { enabled = true, limit = 200 }: UseAppFlowsOptions = {},
): UsePillarQueryResult<FlowRollup[]> {
  const command = useMemo(
    () => networkCommands.flows(appIdentityId, timeRangeFor("1h"), limit),
    [appIdentityId, limit],
  );
  const result = usePillarQuery("network", command, { enabled });
  return {
    ...result,
    data: pickResponse<FlowRollup[]>(result.data, "Flows"),
  };
}
