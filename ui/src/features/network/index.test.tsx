import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, render, screen } from "@testing-library/react";
import type { Channel } from "@tauri-apps/api/core";
import { mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { generated, PillarMessage, PillarTypes } from "../../app/ipc/pillars";
import { ThemeProvider } from "../../design";
import { mockOffsetDimensions, restoreOffsetDimensions } from "../../test/mockOffsetDimensions";
import { BYTE_COUNTS_UNAVAILABLE_LABEL } from "./lib/degradedLabels";
import * as liveAppTableModule from "./components/LiveAppTable";
import * as hostAggregateViewModule from "./components/HostAggregateView";
import NetworkPage from "./index";

// Wrapping (not replacing) each real implementation with `vi.fn` turns a
// mount of either component into a countable call - the render-containment
// evidence item 14-13's plan Step 4 asks for (mirrors `DataTable.test.tsx`'s
// `computeAutoColumnSizes` spy and 13-6's "spy on something called
// unconditionally on every real execution" technique, applied directly to
// the component itself since neither is wrapped in `React.memo` - a parent
// re-render would re-invoke it regardless, so a call-count on the function
// itself is an exact, content-independent "did this subtree re-render"
// signal).
vi.mock("./components/LiveAppTable", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./components/LiveAppTable")>();
  return { ...actual, LiveAppTable: vi.fn(actual.LiveAppTable) };
});
vi.mock("./components/HostAggregateView", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./components/HostAggregateView")>();
  return { ...actual, HostAggregateView: vi.fn(actual.HostAggregateView) };
});

type NetworkEvent = PillarTypes["network"]["event"];
type NetworkMessage = PillarMessage<NetworkEvent>;

function liveEvent(byteCountsAvailable: boolean): NetworkEvent {
  return {
    Live: {
      ts_unix_ms: 0,
      window_ms: 1000,
      apps: [],
      flows: [],
      capabilities: {
        mode: byteCountsAvailable ? "Full" : "ConnectionsOnly",
        byte_counts_available: byteCountsAvailable,
        all_processes_visible: true,
        dns_names_available: true,
        service_attribution_available: true,
        events_lost: 0,
        degraded_reason: byteCountsAvailable ? null : "no privileged agent connected",
      },
    },
  };
}

function mockNetworkBridge() {
  const channels: Channel<NetworkMessage>[] = [];
  mockIPC((cmd, args) => {
    const payload = (args ?? {}) as Record<string, unknown>;
    if (cmd === "pillar_subscribe") {
      channels.push(payload.onEvent as Channel<NetworkMessage>);
      return channels.length;
    }
    if (cmd === "pillar_unsubscribe") return true;
    if (cmd === "pillar_request")
      return { status: "degraded", reason: "not requested in this test" };
    return undefined;
  });
  const pushLive = (message: NetworkMessage) =>
    act(() => channels[channels.length - 1]?.onmessage(message));
  return { pushLive };
}

function renderNetworkPage() {
  const client = new QueryClient();
  const Wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>
      <ThemeProvider>{children}</ThemeProvider>
    </QueryClientProvider>
  );
  return render(<NetworkPage />, { wrapper: Wrapper });
}

describe("NetworkPage degraded-mode rendering", () => {
  it("renders the 'connections only - no byte counts' label when byte_counts_available is false", () => {
    const bridge = mockNetworkBridge();
    renderNetworkPage();
    bridge.pushLive({ kind: "event", source: "fallback", data: liveEvent(false) });
    expect(screen.getByText(BYTE_COUNTS_UNAVAILABLE_LABEL)).toBeInTheDocument();
  });

  it("does not render the degraded label once byte counts are available", () => {
    const bridge = mockNetworkBridge();
    renderNetworkPage();
    bridge.pushLive({ kind: "event", source: "agent", data: liveEvent(true) });
    expect(screen.queryByText(BYTE_COUNTS_UNAVAILABLE_LABEL)).not.toBeInTheDocument();
  });
});

type FlowStat = generated.network.FlowStat;

function idleFlow(idleSecs: number | null): FlowStat {
  return {
    app: {
      app_identity_id: "app-curl",
      display_name: "curl",
      exe_path: null,
      pid: 10,
      services: [],
      systemd_unit: null,
    },
    transport: "Tcp",
    direction: "Outbound",
    remote: {
      ip: "93.184.216.34",
      port: 443,
      host: null,
      host_source: "None",
      geo: null,
      asn: null,
    },
    bytes_sent: 0,
    bytes_recv: 0,
    tx_bps: 0,
    rx_bps: 0,
    connection_count: 0,
    first_seen_unix_ms: 0,
    last_seen_unix_ms: 0,
    idle_secs: idleSecs,
  };
}

function liveWithCurl(idleSecs: number | null): NetworkEvent {
  const base = liveEvent(true);
  if (!("Live" in base)) throw new Error("expected a live event");
  return {
    Live: {
      ...base.Live,
      apps: [
        {
          app: idleFlow(idleSecs).app,
          tx_bps: 0,
          rx_bps: 0,
          bytes_sent: 0,
          bytes_recv: 0,
          active_flows: 1,
        },
      ],
      flows: [idleFlow(idleSecs)],
    },
  };
}

describe("NetworkPage live stability (item 6-1)", () => {
  beforeEach(() => mockOffsetDimensions(420, 1200));
  afterEach(() => restoreOffsetDimensions());

  it("keeps the last live view, marked stale, through a degraded message", () => {
    const bridge = mockNetworkBridge();
    renderNetworkPage();
    bridge.pushLive({ kind: "event", source: "agent", data: liveWithCurl(null) });
    expect(screen.getByText(/curl/)).toBeInTheDocument();

    bridge.pushLive({ kind: "degraded", reason: "agent restarting" });
    expect(screen.getByText(/curl/)).toBeInTheDocument();
    expect(screen.getByText("Stale - live updates paused (agent restarting)")).toBeInTheDocument();
    expect(screen.queryByText("Live traffic unavailable")).not.toBeInTheDocument();

    bridge.pushLive({ kind: "event", source: "agent", data: liveWithCurl(null) });
    expect(screen.queryByText(/Stale - live updates paused/)).not.toBeInTheDocument();
  });

  it("shows an idle app as 'idle Ns' rather than a zero rate", () => {
    const bridge = mockNetworkBridge();
    renderNetworkPage();
    bridge.pushLive({ kind: "event", source: "agent", data: liveWithCurl(7) });
    expect(screen.getAllByText("idle 7s")).toHaveLength(2);
    expect(screen.queryByText("0 B/s")).not.toBeInTheDocument();
  });
});

/**
 * Defect 1 (plan Context/Decision 1-3): the header had no "time since last
 * refresh" indicator. `LastUpdated` is fed `live.receivedAtMs` (a plain
 * number already on `useLiveNetworkView`'s `RetainedPillarState`, not a
 * second bespoke timer) and must read as a live delta, not a
 * whole-page-reloaded spinner.
 */
describe("NetworkPage last-updated indicator (item 14-13)", () => {
  beforeEach(() => {
    mockOffsetDimensions(420, 1200);
    // Fake timers from the start, so the shared `LastUpdated` interval
    // (`useSharedTickNow`, created on mount) is itself registered against the
    // fake clock - installing them only after mount would leave that interval
    // running on the real clock, making `vi.advanceTimersByTime` a no-op for
    // it. `bridge.pushLive` below only ever goes through this test file's own
    // synchronous mock (no real timers/promises involved), so it's unaffected.
    vi.useFakeTimers();
  });
  afterEach(() => {
    restoreOffsetDimensions();
    vi.useRealTimers();
    vi.mocked(liveAppTableModule.LiveAppTable).mockClear();
    vi.mocked(hostAggregateViewModule.HostAggregateView).mockClear();
  });

  it("renders the relative age of the live view and ticks it forward off the shared clock", () => {
    const bridge = mockNetworkBridge();
    renderNetworkPage();
    bridge.pushLive({ kind: "event", source: "agent", data: liveEvent(true) });
    expect(screen.getByText("Updated just now")).toBeInTheDocument();

    // The shared `LastUpdated` interval, not a new pillar message - proves the
    // indicator reads as a live delta ("Ns ago") rather than staying pinned
    // at "just now" (which would look like nothing is ticking at all).
    act(() => vi.advanceTimersByTime(5_000));
    expect(screen.getByText("Updated 5s ago")).toBeInTheDocument();
  });

  it("does not re-render LiveAppTable on a tick that only advances the relative-age display, not new live data", () => {
    const bridge = mockNetworkBridge();
    renderNetworkPage();
    bridge.pushLive({ kind: "event", source: "agent", data: liveWithCurl(null) });
    expect(screen.getByText(/curl/)).toBeInTheDocument();

    const callsBefore = vi.mocked(liveAppTableModule.LiveAppTable).mock.calls.length;
    expect(callsBefore).toBeGreaterThan(0);

    // Advances only `LastUpdated`'s own `useSharedTickNow` interval - no new
    // pillar message arrives at this point, so this is exactly the
    // "timestamp-only tick" Decision 2 says must not reach `LiveAppTable`.
    act(() => vi.advanceTimersByTime(1_000));
    // Proves the tick really fired (otherwise "unchanged calls" would be
    // vacuously true because nothing happened at all).
    expect(screen.getByText("Updated 1s ago")).toBeInTheDocument();

    expect(vi.mocked(liveAppTableModule.LiveAppTable).mock.calls.length).toBe(callsBefore);
  });

  it("does not re-render HostAggregateView on a tick that only advances the relative-age display, not new live data", () => {
    const bridge = mockNetworkBridge();
    renderNetworkPage();
    bridge.pushLive({ kind: "event", source: "agent", data: liveWithCurl(null) });
    act(() => screen.getByRole("tab", { name: "By host" }).click());

    const callsBefore = vi.mocked(hostAggregateViewModule.HostAggregateView).mock.calls.length;
    expect(callsBefore).toBeGreaterThan(0);

    act(() => vi.advanceTimersByTime(1_000));
    expect(screen.getByText("Updated 1s ago")).toBeInTheDocument();

    expect(vi.mocked(hostAggregateViewModule.HostAggregateView).mock.calls.length).toBe(
      callsBefore,
    );
  });

  it("does re-render LiveAppTable when a genuine new live tick brings changed data", () => {
    const bridge = mockNetworkBridge();
    renderNetworkPage();
    bridge.pushLive({ kind: "event", source: "agent", data: liveWithCurl(null) });

    const callsBefore = vi.mocked(liveAppTableModule.LiveAppTable).mock.calls.length;

    bridge.pushLive({ kind: "event", source: "agent", data: liveWithCurl(7) });

    expect(vi.mocked(liveAppTableModule.LiveAppTable).mock.calls.length).toBeGreaterThan(
      callsBefore,
    );
  });
});
