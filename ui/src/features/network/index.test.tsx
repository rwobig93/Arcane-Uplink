import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, render, screen } from "@testing-library/react";
import type { Channel } from "@tauri-apps/api/core";
import { mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import type { generated, PillarMessage, PillarTypes } from "../../app/ipc/pillars";
import { ThemeProvider } from "../../design";
import { mockOffsetDimensions, restoreOffsetDimensions } from "../../test/mockOffsetDimensions";
import { BYTE_COUNTS_UNAVAILABLE_LABEL } from "./lib/degradedLabels";
import NetworkPage from "./index";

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
