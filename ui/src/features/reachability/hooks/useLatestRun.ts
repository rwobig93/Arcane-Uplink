import { usePillarSubscription, type PillarState, type generated } from "../../../app/ipc/pillars";
import { reachabilityTopics } from "../api/reachabilityClient";

type ProbeRun = generated.reachability.ProbeRun;

/**
 * Live mtr-style updates for one target (plan step 5/6): subscribes the
 * `Runs` topic filtered to `targetId` and surfaces the latest completed
 * `ProbeRun` (hop table + path graph both read from it). Agent-only per the
 * plan's Corrections; `degraded`/`error` are passed through rather than
 * leaving the previous run's data showing.
 */
export function useLatestRun(targetId: string): PillarState<ProbeRun> {
  const state = usePillarSubscription("reachability", reachabilityTopics.runs(targetId));
  return {
    ...state,
    data: state.data && "Run" in state.data ? state.data.Run : null,
  };
}
