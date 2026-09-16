import { useCallback } from "react";
import { useQueryClient } from "@tanstack/react-query";

import { useConfigureCommand } from "../../../app/ipc/useConfigureCommand";
import type { generated } from "../../../app/ipc/pillars";
import { alertsCommands } from "../api/alertsClient";
import { runAlertsConfigure } from "../lib/configureAction";

type Rule = generated.alerts.Rule;

function useInvalidateRules() {
  const queryClient = useQueryClient();
  return useCallback(() => {
    void queryClient.invalidateQueries({ queryKey: ["pillar", "alerts", { Read: "Rules" }] });
  }, [queryClient]);
}

export function useUpsertRule() {
  const invalidate = useInvalidateRules();
  return useConfigureCommand(async (rule: Rule) => {
    await runAlertsConfigure(alertsCommands.upsertRule(rule));
    invalidate();
  });
}

export function useDeleteRule() {
  const invalidate = useInvalidateRules();
  return useConfigureCommand(async (ruleId: string) => {
    await runAlertsConfigure(alertsCommands.deleteRule(ruleId));
    invalidate();
  });
}
