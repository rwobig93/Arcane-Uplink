import { usePillarQuery, type UsePillarQueryResult } from "../../../app/ipc/pillars";
import type { generated } from "../../../app/ipc/pillars";
import { pickResponse, reachabilityCommands } from "../api/reachabilityClient";

type TargetStatus = generated.reachability.TargetStatus;

/** Target list + status (plan step 4/5). Agent-only - `data` is `null` (with `degraded` set) without the agent. */
export function useTargets(): UsePillarQueryResult<TargetStatus[]> {
  const result = usePillarQuery("reachability", reachabilityCommands.targets());
  return {
    ...result,
    data: pickResponse<TargetStatus[]>(result.data, "Targets"),
  };
}
