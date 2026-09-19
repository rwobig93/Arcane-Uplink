import { describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { bucketInstallEvents, bucketSizeFor } from "./buckets";

type InstallEvent = generated.installs.InstallEvent;
type PackageRecord = generated.installs.PackageRecord;

function pkg(name: string): PackageRecord {
  return {
    key: name,
    name,
    version: "1.0.0",
    publisher: "Acme",
    source: "Dpkg",
    attributions: [],
    scope: "System",
    install_location: null,
    installed_at_unix_ms: null,
    managed: true,
    hidden: false,
    app_identity_id: null,
    extra: {},
    size_bytes: null,
    last_updated_unix_ms: null,
  };
}

function event(overrides: Partial<InstallEvent> = {}): InstallEvent {
  return {
    package: pkg("Widget"),
    kind: "Installed",
    ts_unix_ms: local(2026, 8, 15, 12, 0, 0),
    precision: "Exact",
    detected_by: "Dpkg",
    ...overrides,
  };
}

// Local-time constructor (not `Date.UTC`) so these tests hold under any
// machine/CI timezone - `bucketInstallEvents` aligns bucket edges to local
// hour/day boundaries, not UTC ones.
function local(y: number, m: number, d: number, h = 0, mi = 0, s = 0): number {
  return new Date(y, m, d, h, mi, s).getTime();
}

const HOUR_MS = 60 * 60_000;
const DAY_MS = 24 * HOUR_MS;

describe("bucketSizeFor", () => {
  it("buckets ranges of exactly 48h by the hour", () => {
    expect(bucketSizeFor(0, 48 * HOUR_MS)).toBe("hour");
  });

  it("buckets ranges just over 48h by the day", () => {
    expect(bucketSizeFor(0, 48 * HOUR_MS + 1)).toBe("day");
  });

  it("buckets short ranges by the hour", () => {
    expect(bucketSizeFor(0, HOUR_MS)).toBe("hour");
  });

  it("buckets long ranges by the day", () => {
    expect(bucketSizeFor(0, 30 * DAY_MS)).toBe("day");
  });
});

describe("bucketInstallEvents", () => {
  it("counts each event kind into its own bucket field", () => {
    const start = local(2026, 8, 15, 0, 0, 0);
    const end = local(2026, 8, 15, 3, 0, 0);
    const events: InstallEvent[] = [
      event({ kind: "Installed", ts_unix_ms: local(2026, 8, 15, 1, 15, 0) }),
      event({ kind: "Installed", ts_unix_ms: local(2026, 8, 15, 1, 45, 0) }),
      event({
        kind: { Updated: { from_version: "0.9.0" } },
        ts_unix_ms: local(2026, 8, 15, 1, 30, 0),
      }),
      event({ kind: "Uninstalled", ts_unix_ms: local(2026, 8, 15, 2, 0, 0) }),
      event({ kind: { Failed: { reason: "disk full" } }, ts_unix_ms: local(2026, 8, 15, 2, 5, 0) }),
    ];

    const buckets = bucketInstallEvents(events, start, end);

    const hour1 = buckets.find((b) => b.start_unix_ms === local(2026, 8, 15, 1, 0, 0));
    const hour2 = buckets.find((b) => b.start_unix_ms === local(2026, 8, 15, 2, 0, 0));

    expect(hour1).toEqual({
      start_unix_ms: local(2026, 8, 15, 1, 0, 0),
      installed: 2,
      updated: 1,
      uninstalled: 0,
      failed: 0,
    });
    expect(hour2).toEqual({
      start_unix_ms: local(2026, 8, 15, 2, 0, 0),
      installed: 0,
      updated: 0,
      uninstalled: 1,
      failed: 1,
    });
  });

  it("returns one bucket per hour across the full range even when empty", () => {
    const start = local(2026, 8, 15, 0, 0, 0);
    const end = local(2026, 8, 15, 3, 0, 0);

    const buckets = bucketInstallEvents([], start, end);

    expect(buckets.map((b) => b.start_unix_ms)).toEqual([
      local(2026, 8, 15, 0, 0, 0),
      local(2026, 8, 15, 1, 0, 0),
      local(2026, 8, 15, 2, 0, 0),
      local(2026, 8, 15, 3, 0, 0),
    ]);
  });

  it("falls back to daily buckets beyond the 48h threshold, aligned to local midnight", () => {
    const start = local(2026, 8, 1, 12, 0, 0);
    const end = local(2026, 8, 4, 6, 0, 0);

    const buckets = bucketInstallEvents([], start, end);

    // Each bucket start is local midnight, not the range's own start-of-day.
    for (const bucket of buckets) {
      const date = new Date(bucket.start_unix_ms);
      expect(date.getHours()).toBe(0);
      expect(date.getMinutes()).toBe(0);
    }
    expect(buckets.length).toBeGreaterThanOrEqual(4);
  });

  it("drops events outside [start, end]", () => {
    const start = local(2026, 8, 15, 0, 0, 0);
    const end = local(2026, 8, 15, 1, 0, 0);
    const events: InstallEvent[] = [
      event({ ts_unix_ms: local(2026, 8, 14, 23, 0, 0) }),
      event({ ts_unix_ms: local(2026, 8, 15, 0, 30, 0) }),
    ];

    const buckets = bucketInstallEvents(events, start, end);
    const totalInstalled = buckets.reduce((sum, b) => sum + b.installed, 0);

    expect(totalInstalled).toBe(1);
  });
});
