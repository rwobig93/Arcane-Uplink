import type { generated } from "../../../app/ipc/pillars";

type Severity = generated.alerts.Severity;
type AlertRecord = generated.alerts.AlertRecord;

/** `-`, never a blank cell or a fabricated `0`, for any unknown/absent value. */
export const UNKNOWN_VALUE = "-";

export function formatDateTime(unixMs: number | null): string {
  if (unixMs === null) return UNKNOWN_VALUE;
  return new Date(unixMs).toLocaleString();
}

/** Whether a snooze is still in effect, given the current time (default
 * kept as a function default rather than read inline at a call site, per
 * `resources`/`network`/`reachability`'s `timeRangeFor(id, now = Date.now())`
 * convention). */
export function isAlertSnoozed(record: AlertRecord, nowMs: number = Date.now()): boolean {
  return record.snoozed_until_unix_ms !== null && record.snoozed_until_unix_ms > nowMs;
}

export function severityTone(severity: Severity): "info" | "warning" | "danger" {
  switch (severity) {
    case "Info":
      return "info";
    case "Warning":
      return "warning";
    case "Critical":
      return "danger";
  }
}
