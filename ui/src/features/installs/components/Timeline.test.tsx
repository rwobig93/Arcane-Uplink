import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { ThemeProvider } from "../../../design";
import { groupTimelineByDay } from "../lib/timeline";
import { Timeline } from "./Timeline";

type InstallEvent = generated.installs.InstallEvent;
type PackageRecord = generated.installs.PackageRecord;
type ReliabilityEvent = generated.installs.ReliabilityEvent;

function pkg(overrides: Partial<PackageRecord> = {}): PackageRecord {
  return {
    key: "pkg",
    name: "Widget",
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
    source_record_id: 42,
    provider: "Application Error",
    message: "Widget crashed unexpectedly",
    ...overrides,
  };
}

function renderTimeline(showReliability: boolean) {
  const days = groupTimelineByDay([event()], [reliabilityEvent()]);
  return render(
    <ThemeProvider>
      <Timeline days={days} showReliability={showReliability} />
    </ThemeProvider>,
  );
}

describe("Timeline reliability overlay", () => {
  it("hides reliability markers when the overlay is off", () => {
    renderTimeline(false);
    expect(screen.getByText("Widget")).toBeInTheDocument();
    expect(screen.queryByText("Widget crashed unexpectedly")).not.toBeInTheDocument();
    expect(screen.queryByText("Crash")).not.toBeInTheDocument();
  });

  it("shows reliability markers when the overlay is on", () => {
    renderTimeline(true);
    expect(screen.getByText("Widget crashed unexpectedly")).toBeInTheDocument();
    expect(screen.getByText("Crash")).toBeInTheDocument();
  });

  it("renders an empty state with no days", () => {
    render(
      <ThemeProvider>
        <Timeline days={[]} showReliability={false} />
      </ThemeProvider>,
    );
    expect(screen.getByText("No install activity in this range")).toBeInTheDocument();
  });
});
