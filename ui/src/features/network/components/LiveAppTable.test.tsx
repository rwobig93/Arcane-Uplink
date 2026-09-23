import { fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { ThemeProvider } from "../../../design";
import { mockOffsetDimensions, restoreOffsetDimensions } from "../../../test/mockOffsetDimensions";
import type { NetworkDataAvailability } from "../lib/degradedLabels";
import { LiveAppTable } from "./LiveAppTable";

type AppTraffic = generated.network.AppTraffic;
type AppRef = generated.network.AppRef;
type FlowStat = generated.network.FlowStat;

const AVAILABLE: NetworkDataAvailability = {
  byteCountsAvailable: true,
  allProcessesVisible: true,
  byteCountsLabel: null,
  visibilityLabel: null,
};

const BYTE_COUNTS_UNAVAILABLE: NetworkDataAvailability = {
  byteCountsAvailable: false,
  allProcessesVisible: true,
  byteCountsLabel: "connections only - no byte counts",
  visibilityLabel: null,
};

function appRef(id: string, name: string): AppRef {
  return {
    app_identity_id: id,
    display_name: name,
    exe_path: null,
    pid: null,
    services: [],
    systemd_unit: null,
  };
}

function appTraffic(overrides: Partial<AppTraffic> & { app: AppRef }): AppTraffic {
  return {
    tx_bps: null,
    rx_bps: null,
    bytes_sent: null,
    bytes_recv: null,
    active_flows: 0,
    ...overrides,
  };
}

function idleFlow(app: AppRef, idleSecs: number): FlowStat {
  return {
    app,
    transport: "Tcp",
    direction: "Outbound",
    remote: { ip: "1.2.3.4", port: 443, host: null, host_source: "None", geo: null, asn: null },
    bytes_sent: 0,
    bytes_recv: 0,
    tx_bps: 0,
    rx_bps: 0,
    connection_count: 1,
    first_seen_unix_ms: 0,
    last_seen_unix_ms: 0,
    idle_secs: idleSecs,
  };
}

function renderTable(apps: AppTraffic[], flows: FlowStat[] = [], availability = AVAILABLE) {
  render(
    <ThemeProvider>
      <LiveAppTable apps={apps} flows={flows} availability={availability} />
    </ThemeProvider>,
  );
}

/** Row order via the expand-toggle buttons, which render one per app row in DOM order. */
function rowOrder(): string[] {
  return screen.getAllByRole("button").map((button) => button.textContent ?? "");
}

function clickHeader(name: RegExp) {
  fireEvent.click(screen.getByText(name));
}

describe("LiveAppTable up/down/total sort", () => {
  beforeEach(() => {
    mockOffsetDimensions(360, 1000);
  });

  afterEach(() => {
    restoreOffsetDimensions();
  });

  it("sorts by up rate on click, largest first - never a silent no-op", () => {
    const mid = appTraffic({ app: appRef("mid", "Mid up"), tx_bps: 5_000 });
    const low = appTraffic({ app: appRef("low", "Low up"), tx_bps: 100 });
    const high = appTraffic({ app: appRef("high", "High up"), tx_bps: 100_000 });

    // Insertion order deliberately differs from every candidate sorted
    // order, so a no-op sort (the whole-row-object accessor bug) fails this
    // assertion instead of passing by coincidence.
    renderTable([mid, low, high]);
    clickHeader(/^Up/);

    expect(rowOrder()).toEqual([
      expect.stringContaining("High up"),
      expect.stringContaining("Mid up"),
      expect.stringContaining("Low up"),
    ]);
  });

  it("sorts by down rate on click, largest first - never a silent no-op", () => {
    const mid = appTraffic({ app: appRef("mid", "Mid down"), rx_bps: 5_000 });
    const low = appTraffic({ app: appRef("low", "Low down"), rx_bps: 100 });
    const high = appTraffic({ app: appRef("high", "High down"), rx_bps: 100_000 });

    renderTable([mid, low, high]);
    clickHeader(/^Down/);

    expect(rowOrder()).toEqual([
      expect.stringContaining("High down"),
      expect.stringContaining("Mid down"),
      expect.stringContaining("Low down"),
    ]);
  });

  it("sorts by total bytes on click, largest first - never a silent no-op", () => {
    const mid = appTraffic({
      app: appRef("mid", "Mid total"),
      bytes_sent: 2_000,
      bytes_recv: 2_000,
    });
    const low = appTraffic({
      app: appRef("low", "Low total"),
      bytes_sent: 100,
      bytes_recv: 100,
    });
    const high = appTraffic({
      app: appRef("high", "High total"),
      bytes_sent: 50_000,
      bytes_recv: 50_000,
    });

    renderTable([mid, low, high]);
    clickHeader(/^Total/);

    expect(rowOrder()).toEqual([
      expect.stringContaining("High total"),
      expect.stringContaining("Mid total"),
      expect.stringContaining("Low total"),
    ]);
  });

  it('keeps an unknown up rate last regardless of sort direction, rendered as "unknown" - never as 0', () => {
    const unknown = appTraffic({ app: appRef("unknown", "Unknown up"), tx_bps: null });
    const known1 = appTraffic({ app: appRef("known1", "Known up one"), tx_bps: 500 });
    const known2 = appTraffic({ app: appRef("known2", "Known up two"), tx_bps: 200 });

    renderTable([unknown, known1, known2]);

    // First click: descending (numeric columns' default first direction).
    clickHeader(/^Up/);
    expect(rowOrder()).toEqual([
      expect.stringContaining("Known up one"),
      expect.stringContaining("Known up two"),
      expect.stringContaining("Unknown up"),
    ]);
    expect(screen.getAllByText("unknown").length).toBeGreaterThan(0);

    // Second click: ascending - a real value of 0 would now sort first;
    // "unknown" must still be last, proving it isn't treated as 0.
    clickHeader(/^Up/);
    expect(rowOrder()).toEqual([
      expect.stringContaining("Known up two"),
      expect.stringContaining("Known up one"),
      expect.stringContaining("Unknown up"),
    ]);
  });

  it('keeps a null total last and still renders "unknown" - never as 0', () => {
    const unknown = appTraffic({
      app: appRef("unknown", "Unknown total"),
      bytes_sent: null,
      bytes_recv: 100,
    });
    const known1 = appTraffic({
      app: appRef("known1", "Known total one"),
      bytes_sent: 500,
      bytes_recv: 500,
    });
    const known2 = appTraffic({
      app: appRef("known2", "Known total two"),
      bytes_sent: 200,
      bytes_recv: 200,
    });

    renderTable([unknown, known1, known2]);
    clickHeader(/^Total/);

    expect(rowOrder()).toEqual([
      expect.stringContaining("Known total one"),
      expect.stringContaining("Known total two"),
      expect.stringContaining("Unknown total"),
    ]);
    expect(screen.getAllByText("unknown").length).toBeGreaterThan(0);
  });

  it("treats every rate as unknown when byte counts are unavailable, without crashing the sort", () => {
    const one = appTraffic({ app: appRef("one", "App one"), tx_bps: 500 });
    const two = appTraffic({ app: appRef("two", "App two"), tx_bps: 100 });

    renderTable([one, two], [], BYTE_COUNTS_UNAVAILABLE);
    clickHeader(/^Up/);

    // Every row is unknown, so nothing to compare on - order stays stable
    // (insertion order) instead of an arbitrary reshuffle.
    expect(rowOrder()).toEqual([
      expect.stringContaining("App one"),
      expect.stringContaining("App two"),
    ]);
    expect(screen.getAllByText("unknown").length).toBeGreaterThan(0);
  });

  it("keeps an idle app last on the up column - not positioned by its own bps value, rendered as idle text", () => {
    const active2 = appTraffic({ app: appRef("active2", "Active two"), tx_bps: 100 });
    const idleApp = appRef("idle", "Idle app");
    // A large tx_bps that would sort first if idle state were ignored -
    // proves idle placement wins over the raw numeric value, not just over
    // a coincidental 0.
    const idle = appTraffic({ app: idleApp, tx_bps: 100_000 });
    const active1 = appTraffic({ app: appRef("active1", "Active one"), tx_bps: 500 });

    renderTable([active2, idle, active1], [idleFlow(idleApp, 30)]);
    clickHeader(/^Up/);

    expect(rowOrder()).toEqual([
      expect.stringContaining("Active one"),
      expect.stringContaining("Active two"),
      expect.stringContaining("Idle app"),
    ]);
    expect(screen.getAllByText("idle 30s").length).toBeGreaterThan(0);
  });
});
