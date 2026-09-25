import { act, renderHook, waitFor } from "@testing-library/react";
import type { Channel, InvokeArgs } from "@tauri-apps/api/core";
import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { PillarMessage, PillarTypes } from "./types";
import { usePillarSubscription } from "./usePillarSubscription";

type ResourcesEvent = PillarTypes["resources"]["event"];
type ResourcesMessage = PillarMessage<ResourcesEvent>;

const TOPIC: PillarTypes["resources"]["topic"] = {
  Snapshot: { interval_ms: 1000, include_processes: true },
};

// Hooks never inspect event payloads, so a partial snapshot is enough.
function snapshot(totalPct: number): ResourcesEvent {
  return { Snapshot: { cpu: { total_pct: totalPct } } } as unknown as ResourcesEvent;
}

function mockBridge() {
  const channels: Channel<ResourcesMessage>[] = [];
  const subscribeArgs: InvokeArgs[] = [];
  const unsubscribed: number[] = [];
  mockIPC((cmd, args) => {
    const payload = (args ?? {}) as Record<string, unknown>;
    if (cmd === "pillar_subscribe") {
      channels.push(payload.onEvent as Channel<ResourcesMessage>);
      subscribeArgs.push({ pillar: payload.pillar, topic: payload.topic });
      return channels.length;
    }
    if (cmd === "pillar_unsubscribe") {
      unsubscribed.push(payload.id as number);
      return true;
    }
    return undefined;
  });
  const push = (message: ResourcesMessage) =>
    act(() => channels[channels.length - 1].onmessage(message));
  return { channels, subscribeArgs, unsubscribed, push };
}

describe("usePillarSubscription", () => {
  // `Date.now` only (not `vi.useFakeTimers()`), so `waitFor`'s own internal
  // polling - which relies on real `setTimeout` - still runs normally.
  let now = 1_700_000_000_000;
  beforeEach(() => {
    now = 1_700_000_000_000;
    vi.spyOn(Date, "now").mockImplementation(() => now);
  });
  afterEach(() => vi.restoreAllMocks());

  it("streams events and follows the bridge through a disconnect mid-subscription", async () => {
    const bridge = mockBridge();
    const { result } = renderHook(() => usePillarSubscription("resources", TOPIC));
    expect(result.current).toMatchObject({ loading: true, data: null, source: null });
    await waitFor(() => expect(bridge.channels).toHaveLength(1));
    expect(bridge.subscribeArgs).toEqual([{ pillar: "resources", topic: TOPIC }]);

    bridge.push({ kind: "event", source: "agent", data: snapshot(12) });
    expect(result.current).toEqual({
      loading: false,
      error: null,
      degraded: null,
      data: snapshot(12),
      source: "agent",
      receivedAtMs: 1_700_000_000_000,
    });

    // Agent gone and the active route cannot serve the topic: no stale value.
    bridge.push({ kind: "degraded", reason: "this pillar needs the agent" });
    expect(result.current).toEqual({
      loading: false,
      error: null,
      degraded: { reason: "this pillar needs the agent" },
      data: null,
      source: null,
      receivedAtMs: null,
    });

    now = 1_700_000_005_000;
    bridge.push({ kind: "event", source: "fallback", data: snapshot(30) });
    expect(result.current).toMatchObject({
      degraded: null,
      data: snapshot(30),
      source: "fallback",
      receivedAtMs: 1_700_000_005_000,
    });

    bridge.push({ kind: "error", error: { kind: "failed", message: "boom" } });
    expect(result.current).toMatchObject({
      error: { kind: "failed", message: "boom" },
      data: null,
      receivedAtMs: null,
    });
    expect(bridge.channels).toHaveLength(1);
  });

  it("unsubscribes on unmount and ignores late messages", async () => {
    const bridge = mockBridge();
    const { result, unmount } = renderHook(() => usePillarSubscription("resources", TOPIC));
    await waitFor(() => expect(bridge.channels).toHaveLength(1));
    await act(async () => {});
    unmount();
    await waitFor(() => expect(bridge.unsubscribed).toEqual([1]));
    bridge.push({ kind: "event", source: "agent", data: snapshot(1) });
    expect(result.current.data).toBeNull();
  });

  it("resubscribes when the topic changes", async () => {
    const bridge = mockBridge();
    const { rerender } = renderHook(
      ({ interval }) =>
        usePillarSubscription("resources", {
          Snapshot: { interval_ms: interval, include_processes: true },
        }),
      { initialProps: { interval: 1000 } },
    );
    await waitFor(() => expect(bridge.channels).toHaveLength(1));
    rerender({ interval: 1000 });
    await act(async () => {});
    expect(bridge.channels).toHaveLength(1);
    rerender({ interval: 500 });
    await waitFor(() => expect(bridge.channels).toHaveLength(2));
    await waitFor(() => expect(bridge.unsubscribed).toEqual([1]));
  });

  it("surfaces subscribe rejections as typed errors", async () => {
    mockIPC(() => Promise.reject({ kind: "unknownPillar", pillar: "resources" }));
    const { result } = renderHook(() => usePillarSubscription("resources", TOPIC));
    await waitFor(() =>
      expect(result.current).toEqual({
        loading: false,
        error: { kind: "unknownPillar", pillar: "resources" },
        degraded: null,
        data: null,
        source: null,
        receivedAtMs: null,
      }),
    );
  });

  it("stays idle and does not subscribe when disabled", async () => {
    const bridge = mockBridge();
    const { result } = renderHook(() =>
      usePillarSubscription("resources", TOPIC, { enabled: false }),
    );
    await act(async () => {});
    expect(result.current.loading).toBe(false);
    expect(bridge.channels).toHaveLength(0);
  });
});
