import { usePillarQuery, type UsePillarQueryResult } from "../../../app/ipc/pillars";
import type { generated } from "../../../app/ipc/pillars";
import { pickResponse, reachabilityCommands } from "../api/reachabilityClient";

type ReachabilityCapabilities = generated.reachability.ReachabilityCapabilities;

/**
 * The one reachability read the fallback can serve without the agent (plan
 * Corrections: "fallback serves only `Capabilities`") - every other hook in
 * this feature is agent-only and surfaces its own `degraded` state.
 */
export function useReachabilityCapabilities(): UsePillarQueryResult<ReachabilityCapabilities> {
  const result = usePillarQuery("reachability", reachabilityCommands.capabilities());
  return {
    ...result,
    data: pickResponse<ReachabilityCapabilities>(result.data, "Capabilities"),
  };
}
