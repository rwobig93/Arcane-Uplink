import { usePillarSubscription, type PillarState } from "../../../app/ipc/pillars";
import type { generated } from "../../../app/ipc/pillars";
import { updatesTopics } from "../api/updatesClient";

type UpdateStatus = generated.updates.UpdateStatus;

/**
 * Live `UpdateStatus` (item 12-1's `Topic::Status`): current value first,
 * then every change - shared by the sidebar's update entry and the settings
 * "Updates" section so both read the same subscription shape. `data` is
 * `null` while loading/degraded/unknown, per `PillarState`'s contract -
 * never a stale or fabricated status.
 */
export function useUpdateStatus(): PillarState<UpdateStatus> {
  const state = usePillarSubscription("updates", updatesTopics.status());
  return {
    ...state,
    data: state.data && "Status" in state.data ? state.data.Status : null,
  };
}
