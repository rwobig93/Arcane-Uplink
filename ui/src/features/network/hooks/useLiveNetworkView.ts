import { usePillarSubscription, type generated } from "../../../app/ipc/pillars";
import {
  useRetainedPillarState,
  type RetainedPillarState,
} from "../../../app/ipc/pillars/pillarState";
import { networkTopics, LIVE_INTERVAL_MS } from "../api/networkClient";

type LiveView = generated.network.LiveView;

/**
 * 1s live per-app bandwidth summary + in-flight flows (plan step 2/3).
 * A degraded or error message keeps the last live view, marked `stale`,
 * instead of blanking the page (item 6-1); it is cleared when the topic
 * (interval) changes. `data` is `null` only while nothing has arrived yet -
 * callers must not zero-fill in that case (see `lib/degradedLabels.ts`).
 */
export function useLiveNetworkView(
  intervalMs: number = LIVE_INTERVAL_MS,
): RetainedPillarState<LiveView> {
  const state = usePillarSubscription("network", networkTopics.live(intervalMs));
  const live = {
    ...state,
    data: state.data && "Live" in state.data ? state.data.Live : null,
  };
  return useRetainedPillarState(live, `live:${intervalMs}`);
}
