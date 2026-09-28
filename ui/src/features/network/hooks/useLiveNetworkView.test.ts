import { act, renderHook } from "@testing-library/react";
import type { Channel } from "@tauri-apps/api/core";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, describe, expect, it } from "vitest";

import type { generated, PillarMessage, PillarTypes, RouteMode } from "../../../app/ipc/pillars";
import { SOURCE_FLIP_GRACE_TICKS, useLiveNetworkView } from "./useLiveNetworkView";

type NetworkMessage = PillarMessage<PillarTypes["network"]["event"]>;
type LiveView = generated.network.LiveView;

function liveView(appCount: number, ts: number): LiveView {
  return {
    ts_unix_ms: ts,
    window_ms: 1000,
    // Only the lengths matter to the hold; nothing here renders the rows.
    apps: Array.from({ length: appCount }, () => ({}) as LiveView["apps"][number]),
    flows: [],
    capabilities: {
      mode: "Full",
      byte_counts_available: true,
      all_processes_visible: true,
      dns_names_available: true,
      service_attribution_available: true,
      events_lost: 0,
      degraded_reason: null,
    },
  };
}

function mountLiveView() {
  const channels: Channel<NetworkMessage>[] = [];
  mockIPC((cmd, args) => {
    if (cmd === "pillar_subscribe") {
      channels.push((args as Record<string, unknown>).onEvent as Channel<NetworkMessage>);
      return channels.length;
    }
    if (cmd === "pillar_unsubscribe") return true;
    return undefined;
  });
  const hook = renderHook(() => useLiveNetworkView());
  const push = (message: NetworkMessage) =>
    act(() => channels[channels.length - 1]?.onmessage(message));
  const frame = (source: RouteMode, appCount: number, ts: number) =>
    push({ kind: "event", source, data: { Live: liveView(appCount, ts) } });
  return { hook, push, frame };
}

describe("useLiveNetworkView source-flip hold", () => {
  afterEach(() => clearMocks());

  it("holds the last agent view through the fallback's empty first frames", async () => {
    const { hook, frame } = mountLiveView();
    await act(async () => undefined);
    frame("agent", 3, 1);
    expect(hook.result.current).toMatchObject({ source: "agent", stale: false });
    const agentView = hook.result.current.data;

    for (let tick = 1; tick <= SOURCE_FLIP_GRACE_TICKS; tick++) {
      frame("fallback", 0, 1 + tick);
      expect(hook.result.current).toMatchObject({ data: agentView, source: "agent", stale: true });
    }
  });

  it("switches to the new source as soon as it publishes a non-empty view", async () => {
    const { hook, frame } = mountLiveView();
    await act(async () => undefined);
    frame("agent", 3, 1);
    frame("fallback", 0, 2);
    frame("fallback", 2, 3);
    expect(hook.result.current).toMatchObject({ source: "fallback", stale: false });
    expect(hook.result.current.data?.apps).toHaveLength(2);
  });

  it("shows a genuinely empty view once the grace period has passed", async () => {
    const { hook, frame } = mountLiveView();
    await act(async () => undefined);
    frame("agent", 3, 1);
    for (let tick = 1; tick <= SOURCE_FLIP_GRACE_TICKS + 1; tick++) frame("fallback", 0, 1 + tick);
    expect(hook.result.current).toMatchObject({ source: "fallback", stale: false });
    expect(hook.result.current.data?.apps).toHaveLength(0);
  });

  it("shows an empty view from the same source immediately", async () => {
    const { hook, frame } = mountLiveView();
    await act(async () => undefined);
    frame("agent", 3, 1);
    frame("agent", 0, 2);
    expect(hook.result.current).toMatchObject({ source: "agent", stale: false });
    expect(hook.result.current.data?.apps).toHaveLength(0);
  });

  it("keeps the held view through a degraded message during the hold", async () => {
    const { hook, push, frame } = mountLiveView();
    await act(async () => undefined);
    frame("agent", 3, 1);
    const agentView = hook.result.current.data;
    frame("fallback", 0, 2);
    push({ kind: "degraded", reason: "collector starting" });
    expect(hook.result.current).toMatchObject({
      data: agentView,
      source: "agent",
      stale: true,
      degraded: { reason: "collector starting" },
    });
  });
});
