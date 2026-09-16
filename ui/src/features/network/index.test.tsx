import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, render, screen } from "@testing-library/react";
import type { Channel } from "@tauri-apps/api/core";
import { mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { describe, expect, it } from "vitest";

import type { PillarMessage, PillarTypes } from "../../app/ipc/pillars";
import { ThemeProvider } from "../../design";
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
