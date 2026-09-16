import { usePillarSubscription, type PillarState, type generated } from "../../../app/ipc/pillars";
import { useIsDocumentVisible } from "../../../design";
import { LIVE_INTERVAL_MS, resourcesTopics } from "../api/resourcesClient";

type ResourceSnapshot = generated.resources.ResourceSnapshot;

/**
 * 1s live resource snapshot (plan steps 4/6: overview HUD + per-core
 * heatmap), degraded-aware via the shared `PillarState` shape - `data` is
 * `null` while loading/degraded/errored, never a stale or zero-filled
 * value. Per the plan's caveats, the subscription is dropped (not just
 * hidden) while the window/tab is hidden, to protect the hidden-UI CPU
 * budget from item 4-4; it resumes automatically once visible again.
 */
export function useResourceSnapshot(
  intervalMs: number = LIVE_INTERVAL_MS,
): PillarState<ResourceSnapshot> {
  const isVisible = useIsDocumentVisible();
  const state = usePillarSubscription("resources", resourcesTopics.snapshot(intervalMs), {
    enabled: isVisible,
  });
  return {
    ...state,
    data: state.data && "Snapshot" in state.data ? state.data.Snapshot : null,
  };
}
