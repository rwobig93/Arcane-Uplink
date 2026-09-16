import { usePillarQuery, type UsePillarQueryResult } from "../../../app/ipc/pillars";
import type { generated } from "../../../app/ipc/pillars";
import { installsCommands, pickResponse } from "../api/installsClient";

type ReliabilityEvent = generated.installs.ReliabilityEvent;
type TimeRange = generated.query.TimeRange;

/**
 * Windows reliability/crash overlay events (plan step 6) - only ever
 * requested when `enabled` is `true`, which callers must gate on both
 * `InstallsCapabilities.reliability_available` and the overlay toggle so
 * the base timeline stays usable without it (plan caveat).
 */
export function useReliabilityEvents(
  range: TimeRange,
  enabled: boolean,
  limit = 2000,
): UsePillarQueryResult<ReliabilityEvent[]> {
  const result = usePillarQuery("installs", installsCommands.reliability({ range, limit }), {
    enabled,
  });
  return {
    ...result,
    data: pickResponse<ReliabilityEvent[]>(result.data, "Reliability"),
  };
}
