import { usePillarQuery, type UsePillarQueryResult } from "../../../app/ipc/pillars";
import type { generated } from "../../../app/ipc/pillars";
import { installsCommands, pickResponse } from "../api/installsClient";

type PackageRecord = generated.installs.PackageRecord;

/**
 * Full package inventory (plan Corrections: "no pagination - fetch the
 * list, virtualise client-side"), so this always requests every source.
 */
export function useInventory(): UsePillarQueryResult<PackageRecord[]> {
  const result = usePillarQuery("installs", installsCommands.inventory());
  return {
    ...result,
    data: pickResponse<PackageRecord[]>(result.data, "Inventory"),
  };
}
