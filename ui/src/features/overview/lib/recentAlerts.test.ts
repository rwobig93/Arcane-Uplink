import { describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { takeRecentAlerts } from "./recentAlerts";

type AlertRecord = generated.alerts.AlertRecord;

function alert(id: number, firedUnixMs: number): AlertRecord {
  return {
    id,
    rule_id: "rule-1",
    severity: "Warning",
    state: "Firing",
    fired_unix_ms: firedUnixMs,
    resolved_unix_ms: null,
    context: { summary: `alert ${id}`, dedup_key: "dedup", details: {} },
    notifications_suppressed: false,
    acknowledged_at_unix_ms: null,
    acknowledged_by: null,
    snoozed_until_unix_ms: null,
  };
}

describe("takeRecentAlerts", () => {
  it("keeps only the configured limit, in the order given (the store already returns newest-first)", () => {
    const alerts = [
      alert(1, 300),
      alert(2, 200),
      alert(3, 100),
      alert(4, 50),
      alert(5, 10),
      alert(6, 1),
    ];
    expect(takeRecentAlerts(alerts, 5).map((a) => a.id)).toEqual([1, 2, 3, 4, 5]);
  });

  it("returns everything when there are fewer alerts than the limit", () => {
    const alerts = [alert(1, 300), alert(2, 200)];
    expect(takeRecentAlerts(alerts, 5)).toEqual(alerts);
  });

  it("defaults to the standard recent-alerts limit", () => {
    const alerts = Array.from({ length: 10 }, (_, i) => alert(i, 1000 - i));
    expect(takeRecentAlerts(alerts)).toHaveLength(5);
  });
});
