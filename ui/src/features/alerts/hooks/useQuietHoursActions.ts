import { useQueryClient } from "@tanstack/react-query";

import { useConfigureCommand } from "../../../app/ipc/useConfigureCommand";
import type { generated } from "../../../app/ipc/pillars";
import { alertsCommands } from "../api/alertsClient";
import { runAlertsConfigure } from "../lib/configureAction";

type QuietHours = generated.alerts.QuietHours;

export function useSetQuietHours() {
  const queryClient = useQueryClient();
  return useConfigureCommand(async (quietHours: QuietHours) => {
    await runAlertsConfigure(alertsCommands.setQuietHours(quietHours));
    void queryClient.invalidateQueries({ queryKey: ["pillar", "alerts", { Read: "QuietHours" }] });
  });
}
