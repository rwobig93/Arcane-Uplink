import type { generated } from "../../../app/ipc/pillars";

type AlertRecord = generated.alerts.AlertRecord;

export const RECENT_ALERTS_LIMIT = 5;

/**
 * Newest-first slice of alert history (the store already returns alerts
 * newest-first) - kept as a pure function so the "latest 5" behaviour is
 * unit-testable without mounting the panel or mocking the bridge.
 */
export function takeRecentAlerts(
  alerts: AlertRecord[],
  limit: number = RECENT_ALERTS_LIMIT,
): AlertRecord[] {
  return alerts.slice(0, limit);
}
