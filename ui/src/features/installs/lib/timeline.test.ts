import { describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { eventKindLabel, groupTimelineByDay, versionDiffFor } from "./timeline";

type InstallEvent = generated.installs.InstallEvent;
type PackageRecord = generated.installs.PackageRecord;
type ReliabilityEvent = generated.installs.ReliabilityEvent;

function pkg(overrides: Partial<PackageRecord> = {}): PackageRecord {
  return {
    key: "pkg",
    name: "Widget",
    version: "2.0.0",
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
    ...overrides,
  };
}

function event(overrides: Partial<InstallEvent> = {}): InstallEvent {
  return {
    package: pkg(),
    kind: "Installed",
    ts_unix_ms: Date.UTC(2026, 8, 15, 12, 0, 0),
    precision: "Exact",
    detected_by: "Dpkg",
    ...overrides,
  };
}

function reliabilityEvent(overrides: Partial<ReliabilityEvent> = {}): ReliabilityEvent {
  return {
    kind: "Crash",
    app_name: "Widget",
    app_identity_id: null,
    exe_path: null,
    app_version: null,
    ts_unix_ms: Date.UTC(2026, 8, 15, 13, 0, 0),
    source_record_id: 1,
    provider: "Application Error",
    message: null,
    ...overrides,
  };
}

describe("versionDiffFor", () => {
  it("returns null for a non-update event", () => {
    expect(versionDiffFor(event({ kind: "Installed" }))).toBeNull();
    expect(versionDiffFor(event({ kind: "Uninstalled" }))).toBeNull();
    expect(versionDiffFor(event({ kind: { Failed: { reason: "boom" } } }))).toBeNull();
  });

  it("returns from -> to for an update with a known previous version", () => {
    const diff = versionDiffFor(
      event({ kind: { Updated: { from_version: "1.0.0" } }, package: pkg({ version: "2.0.0" }) }),
    );
    expect(diff).toEqual({ from: "1.0.0", to: "2.0.0" });
  });

  it("renders unknown when the previous version is not known", () => {
    const diff = versionDiffFor(
      event({ kind: { Updated: { from_version: null } }, package: pkg({ version: "2.0.0" }) }),
    );
    expect(diff).toEqual({ from: "unknown", to: "2.0.0" });
  });
});

describe("eventKindLabel", () => {
  it("labels every InstallEventKind variant", () => {
    expect(eventKindLabel("Installed")).toBe("Installed");
    expect(eventKindLabel("Uninstalled")).toBe("Uninstalled");
    expect(eventKindLabel({ Updated: { from_version: null } })).toBe("Updated");
    expect(eventKindLabel({ Failed: { reason: "x" } })).toBe("Failed");
  });
});

describe("groupTimelineByDay", () => {
  it("groups events by calendar day, newest day first", () => {
    const day1 = event({ ts_unix_ms: Date.UTC(2026, 8, 14, 10, 0, 0) });
    const day2a = event({ ts_unix_ms: Date.UTC(2026, 8, 15, 9, 0, 0) });
    const day2b = event({ ts_unix_ms: Date.UTC(2026, 8, 15, 18, 0, 0) });

    const days = groupTimelineByDay([day1, day2a, day2b], []);

    expect(days).toHaveLength(2);
    expect(days[0].events).toHaveLength(2);
    expect(days[0].events[0]).toBe(day2b);
    expect(days[0].events[1]).toBe(day2a);
    expect(days[1].events).toEqual([day1]);
  });

  it("sorts newer days before older days", () => {
    const older = event({ ts_unix_ms: Date.UTC(2026, 8, 1) });
    const newer = event({ ts_unix_ms: Date.UTC(2026, 8, 20) });
    const days = groupTimelineByDay([older, newer], []);
    expect(days[0].events).toEqual([newer]);
    expect(days[1].events).toEqual([older]);
  });

  it("merges reliability events into the matching day without affecting install events", () => {
    const installEvent = event({ ts_unix_ms: Date.UTC(2026, 8, 15, 8, 0, 0) });
    const reliability = reliabilityEvent({ ts_unix_ms: Date.UTC(2026, 8, 15, 20, 0, 0) });

    const days = groupTimelineByDay([installEvent], [reliability]);

    expect(days).toHaveLength(1);
    expect(days[0].events).toEqual([installEvent]);
    expect(days[0].reliabilityEvents).toEqual([reliability]);
  });

  it("creates a day entry for a reliability event with no matching install event that day", () => {
    const reliability = reliabilityEvent({ ts_unix_ms: Date.UTC(2026, 8, 10, 5, 0, 0) });
    const days = groupTimelineByDay([], [reliability]);
    expect(days).toHaveLength(1);
    expect(days[0].events).toEqual([]);
    expect(days[0].reliabilityEvents).toEqual([reliability]);
  });

  it("returns no days for no events", () => {
    expect(groupTimelineByDay([], [])).toEqual([]);
  });
});
