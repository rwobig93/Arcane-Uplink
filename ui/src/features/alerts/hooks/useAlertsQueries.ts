import { useMemo } from "react";

import { usePillarQuery, type UsePillarQueryResult } from "../../../app/ipc/pillars";
import type { generated } from "../../../app/ipc/pillars";
import { alertsCommands, pickAlertsResponse } from "../api/alertsClient";

type AlertRecord = generated.alerts.AlertRecord;
type Rule = generated.alerts.Rule;
type ChannelView = generated.alerts.ChannelView;
type QuietHours = generated.alerts.QuietHours;
type ActionLogEntry = generated.alerts.ActionLogEntry;

/**
 * Read-only pillar queries for the alerts feature, one hook per
 * `ReadCommand` variant, each narrowed via `pickAlertsResponse` so callers
 * get `Data | null` (never a stale/mismatched response variant) plus the
 * shared `loading`/`error`/`degraded`/`source`/`refetch` state from
 * `usePillarQuery`. `alerts` is agent-only end to end (plan Corrections), so
 * `degraded` is the expected state whenever no agent is connected.
 */
export function useActiveAlerts(): UsePillarQueryResult<AlertRecord[]> {
  // `alertsCommands.activeAlerts()` defaults its lookback window to the
  // current time itself (mirrors `resources`/`network`/`reachability`'s
  // `timeRangeFor(id)` pattern) - kept out of this render body directly so
  // fixing the window at mount doesn't read the clock inline here.
  const command = useMemo(() => alertsCommands.activeAlerts(), []);
  const result = usePillarQuery("alerts", command);
  return { ...result, data: pickAlertsResponse<AlertRecord[]>(result.data, "Alerts") };
}

export function useAlertHistory(): UsePillarQueryResult<AlertRecord[]> {
  const command = useMemo(() => alertsCommands.alertHistory(), []);
  const result = usePillarQuery("alerts", command);
  return { ...result, data: pickAlertsResponse<AlertRecord[]>(result.data, "Alerts") };
}

export function useActionsLog(): UsePillarQueryResult<ActionLogEntry[]> {
  const command = useMemo(() => alertsCommands.actionsLog(), []);
  const result = usePillarQuery("alerts", command);
  return { ...result, data: pickAlertsResponse<ActionLogEntry[]>(result.data, "ActionsLog") };
}

export function useRules(): UsePillarQueryResult<Rule[]> {
  const result = usePillarQuery("alerts", alertsCommands.rules());
  return { ...result, data: pickAlertsResponse<Rule[]>(result.data, "Rules") };
}

export function useChannels(): UsePillarQueryResult<ChannelView[]> {
  const result = usePillarQuery("alerts", alertsCommands.channels());
  return { ...result, data: pickAlertsResponse<ChannelView[]>(result.data, "Channels") };
}

export function useQuietHoursQuery(): UsePillarQueryResult<QuietHours> {
  const result = usePillarQuery("alerts", alertsCommands.quietHours());
  return { ...result, data: pickAlertsResponse<QuietHours>(result.data, "QuietHours") };
}
