import { useQueryClient } from "@tanstack/react-query";

import { useConfigureCommand } from "../../../app/ipc/useConfigureCommand";
import type { generated } from "../../../app/ipc/pillars";
import { updatesClient, updatesCommands } from "../api/updatesClient";

type UpdateSettings = generated.updates.UpdateSettings;

/** Runs an immediate update check - mirrors `useSetQuietHours` (alerts). */
export function useCheckNow() {
  return useConfigureCommand(async () => {
    await updatesClient.checkNow();
  });
}

/** Persists update settings, then refetches the `Settings` read query. */
export function useSetUpdateSettings() {
  const queryClient = useQueryClient();
  return useConfigureCommand(async (settings: UpdateSettings) => {
    await updatesClient.setSettings(settings);
    void queryClient.invalidateQueries({
      queryKey: ["pillar", "updates", updatesCommands.settings()],
    });
  });
}

/**
 * `Configure`-tier install of the latest newer signed release (item 12-7) -
 * `useConfigureCommand` turns a `PermissionDenied` rejection into the same
 * elevation guidance every other privileged control in the app shows.
 */
export function useInstallUpdate() {
  return useConfigureCommand(async (version: string) => {
    await updatesClient.install(version);
  });
}
