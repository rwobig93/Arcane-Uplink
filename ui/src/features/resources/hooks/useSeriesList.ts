import {
  usePillarQuery,
  type UsePillarQueryResult,
  type generated,
} from "../../../app/ipc/pillars";
import { pickResponse, resourcesCommands } from "../api/resourcesClient";

type SeriesDescriptor = generated.resources.SeriesDescriptor;

/**
 * Every series the store has metadata for (plan step 5's detail view uses
 * this to know which per-metric charts to render, driven by one shared
 * range picker). Per the plan's Corrections (2026-09-15), the fallback
 * marks this `degraded { reason }` rather than serving it - callers must
 * show the reason, not an empty chart grid.
 */
export function useSeriesList(): UsePillarQueryResult<SeriesDescriptor[]> {
  const result = usePillarQuery("resources", resourcesCommands.listSeries());
  return { ...result, data: pickResponse<SeriesDescriptor[]>(result.data, "Series") };
}
