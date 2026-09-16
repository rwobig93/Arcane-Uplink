import { usePillarSubscription, type PillarState, type generated } from "../../../app/ipc/pillars";
import { networkTopics, LIVE_INTERVAL_MS } from "../api/networkClient";

type LiveView = generated.network.LiveView;

/**
 * 1s live per-app bandwidth summary + in-flight flows (plan step 2/3).
 * `data` is `null` while loading/degraded/errored - callers must not
 * zero-fill in that case (see `lib/degradedLabels.ts`).
 */
export function useLiveNetworkView(intervalMs: number = LIVE_INTERVAL_MS): PillarState<LiveView> {
  const state = usePillarSubscription("network", networkTopics.live(intervalMs));
  return {
    ...state,
    data: state.data && "Live" in state.data ? state.data.Live : null,
  };
}
