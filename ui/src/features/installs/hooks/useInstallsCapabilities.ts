import { usePillarQuery, type UsePillarQueryResult } from "../../../app/ipc/pillars";
import type { generated } from "../../../app/ipc/pillars";
import { installsCommands, pickResponse } from "../api/installsClient";

type InstallsCapabilities = generated.installs.InstallsCapabilities;

/**
 * Drives this feature's whole-page degraded state: installs is agent-only
 * (Corrections 2026-09-15), so `degraded` here means every other installs
 * query would also be degraded - callers gate the whole page on this one
 * result rather than repeating the check per-panel.
 */
export function useInstallsCapabilities(): UsePillarQueryResult<InstallsCapabilities> {
  const result = usePillarQuery("installs", installsCommands.capabilities());
  return {
    ...result,
    data: pickResponse<InstallsCapabilities>(result.data, "Capabilities"),
  };
}
