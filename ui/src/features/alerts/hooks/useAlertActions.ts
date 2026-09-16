import { useCallback } from "react";
import { useQueryClient } from "@tanstack/react-query";

import { useConfigureCommand } from "../../../app/ipc/useConfigureCommand";
import { alertsCommands } from "../api/alertsClient";
import { runAlertsConfigure } from "../lib/configureAction";

/** Every alerts Configure-tier query result shares the `["pillar", "alerts", ...]`
 * key prefix, so one invalidation call refreshes active/history/actions-log
 * together after any mutation. */
function useInvalidateAlerts() {
  const queryClient = useQueryClient();
  return useCallback(() => {
    void queryClient.invalidateQueries({ queryKey: ["pillar", "alerts"] });
  }, [queryClient]);
}

export function useAcknowledgeAlert() {
  const invalidate = useInvalidateAlerts();
  return useConfigureCommand(async (alertId: number) => {
    await runAlertsConfigure(alertsCommands.acknowledgeAlert(alertId));
    invalidate();
  });
}

export function useSnoozeAlert() {
  const invalidate = useInvalidateAlerts();
  return useConfigureCommand(async (alertId: number, untilUnixMs: number) => {
    await runAlertsConfigure(alertsCommands.snoozeAlert(alertId, untilUnixMs));
    invalidate();
  });
}

export function useUnsnoozeAlert() {
  const invalidate = useInvalidateAlerts();
  return useConfigureCommand(async (alertId: number) => {
    await runAlertsConfigure(alertsCommands.unsnoozeAlert(alertId));
    invalidate();
  });
}
