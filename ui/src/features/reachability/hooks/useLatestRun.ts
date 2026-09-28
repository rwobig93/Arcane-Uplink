import { usePillarSubscription, type PillarState, type generated } from "../../../app/ipc/pillars";
import { reachabilityTopics } from "../api/reachabilityClient";

type ProbeRun = generated.reachability.ProbeRun;

/**
 * Live mtr-style updates for one target (plan step 5/6): subscribes the
 * `Runs` topic filtered to `targetId` and surfaces the latest completed
 * `ProbeRun` (hop table + path graph both read from it). Agent-only per the
 * plan's Corrections; `degraded`/`error` are passed through rather than
 * leaving the previous run's data showing.
 *
 * `seed` (item 20-10): the caller's already-known last run (e.g.
 * `TargetStatus.last_run`, fetched with the target list), shown until the
 * first live `Run` event arrives instead of an empty "no trace data yet"
 * state. Only fills the gap - any real event, even one with no hops,
 * permanently overrides it for the life of this hook instance.
 */
export function useLatestRun(
  targetId: string,
  seed: ProbeRun | null = null,
): PillarState<ProbeRun> {
  const state = usePillarSubscription("reachability", reachabilityTopics.runs(targetId));
  const liveRun = state.data && "Run" in state.data ? state.data.Run : null;
  return {
    ...state,
    data: liveRun ?? seed,
  };
}
