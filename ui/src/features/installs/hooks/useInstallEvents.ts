import { usePillarQuery, type UsePillarQueryResult } from "../../../app/ipc/pillars";
import type { generated } from "../../../app/ipc/pillars";
import { installsCommands, pickResponse } from "../api/installsClient";

type InstallEvent = generated.installs.InstallEvent;
type TimeRange = generated.query.TimeRange;

/** Install/update/uninstall events for the timeline's visible range. */
export function useInstallEvents(
  range: TimeRange,
  limit = 2000,
): UsePillarQueryResult<InstallEvent[]> {
  const result = usePillarQuery("installs", installsCommands.events({ range, limit }));
  return {
    ...result,
    data: pickResponse<InstallEvent[]>(result.data, "Events"),
  };
}
