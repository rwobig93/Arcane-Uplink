import { usePillarQuery, type UsePillarQueryResult } from "../../../app/ipc/pillars";
import type { generated } from "../../../app/ipc/pillars";
import { networkCommands, pickResponse } from "../api/networkClient";

type NetworkCapabilities = generated.network.NetworkCapabilities;

export function useNetworkCapabilities(): UsePillarQueryResult<NetworkCapabilities> {
  const result = usePillarQuery("network", networkCommands.capabilities());
  return {
    ...result,
    data: pickResponse<NetworkCapabilities>(result.data, "Capabilities"),
  };
}
