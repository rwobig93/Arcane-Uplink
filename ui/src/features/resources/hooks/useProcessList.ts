import { useEffect, useMemo } from "react";

import {
  usePillarQuery,
  type UsePillarQueryResult,
  type generated,
} from "../../../app/ipc/pillars";
import { pickResponse, resourcesCommands } from "../api/resourcesClient";

type ProcessStats = generated.resources.ProcessStats;
type ProcessSort = generated.resources.ProcessSort;

/** On-demand process table refresh cadence - deliberately far slower than the
 * 1s live snapshot; see this item's plan caveat: "Full process-table refresh
 * at 1s cadence is expensive; rely on the agent's top-N/on-demand refresh
 * contract... rather than requesting a full table every tick." */
export const PROCESS_LIST_REFRESH_MS = 5000;

/**
 * The process table's data (plan step 7): an on-demand `Processes` read,
 * not the 1s live snapshot subscription's `top_processes`. `refreshMs: 0`
 * (or omitted) disables the automatic refresh entirely, leaving only the
 * caller's manual `refetch()`.
 */
export function useProcessList(
  sort: ProcessSort,
  limit: number,
  refreshMs: number = PROCESS_LIST_REFRESH_MS,
): UsePillarQueryResult<ProcessStats[]> {
  const command = useMemo(() => resourcesCommands.processes(sort, limit), [sort, limit]);
  const result = usePillarQuery("resources", command);
  const { refetch } = result;

  useEffect(() => {
    if (!refreshMs) return;
    const id = setInterval(() => refetch(), refreshMs);
    return () => clearInterval(id);
  }, [refreshMs, refetch]);

  return { ...result, data: pickResponse<ProcessStats[]>(result.data, "Processes") };
}
