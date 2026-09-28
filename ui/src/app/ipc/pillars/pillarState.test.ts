import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import {
  IDLE_STATE,
  LOADING_STATE,
  retainLastGood,
  stateFromMessage,
  useRetainedPillarState,
} from "./pillarState";
import type { PillarState } from "./types";

const fresh = (value: number): PillarState<number> =>
  stateFromMessage({ kind: "event", source: "agent", data: value });
const degraded: PillarState<number> = stateFromMessage({ kind: "degraded", reason: "agent gone" });
const failed: PillarState<number> = stateFromMessage({
  kind: "error",
  error: { kind: "failed", message: "boom" },
});

describe("stateFromMessage", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it("stamps receivedAtMs with the client receive time on an event", () => {
    vi.setSystemTime(1_000_000);
    expect(stateFromMessage({ kind: "event", source: "agent", data: 1 })).toMatchObject({
      receivedAtMs: 1_000_000,
    });
  });

  it("never stamps receivedAtMs on degraded or error messages", () => {
    expect(degraded.receivedAtMs).toBeNull();
    expect(failed.receivedAtMs).toBeNull();
  });
});

describe("retainLastGood", () => {
  it("keeps the previous data, marked stale, on a degraded message", () => {
    expect(retainLastGood({ data: 7, source: "agent", receivedAtMs: 500 }, degraded)).toEqual({
      loading: false,
      error: null,
      degraded: { reason: "agent gone" },
      data: 7,
      source: "agent",
      receivedAtMs: 500,
      stale: true,
    });
  });

  it("keeps the previous data, marked stale, on an error message", () => {
    expect(
      retainLastGood({ data: 7, source: "fallback", receivedAtMs: 500 }, failed),
    ).toMatchObject({
      error: { kind: "failed", message: "boom" },
      data: 7,
      receivedAtMs: 500,
      stale: true,
    });
  });

  it("keeps the previous data, marked stale, through a loading (resubscribe) state", () => {
    expect(retainLastGood({ data: 7, source: "agent", receivedAtMs: 500 }, LOADING_STATE)).toEqual({
      loading: true,
      error: null,
      degraded: null,
      data: 7,
      source: "agent",
      receivedAtMs: 500,
      stale: true,
    });
  });

  it("lets fresh data win and clears the stale mark", () => {
    const freshState = fresh(9);
    expect(retainLastGood({ data: 7, source: "agent", receivedAtMs: 500 }, freshState)).toEqual({
      ...freshState,
      stale: false,
    });
  });

  it("never invents data: nothing kept means nothing shown", () => {
    expect(retainLastGood(null, degraded)).toMatchObject({ data: null, stale: false });
    expect(retainLastGood(null, LOADING_STATE)).toMatchObject({ data: null, stale: false });
    expect(
      retainLastGood({ data: 7, source: "agent", receivedAtMs: 500 }, IDLE_STATE),
    ).toMatchObject({
      data: null,
      stale: false,
    });
  });

  it("leaves stateFromMessage itself stale-free for other pillars", () => {
    expect(degraded.data).toBeNull();
  });
});

describe("useRetainedPillarState", () => {
  it("rides out a degraded message and clears on a reset key change", () => {
    const { result, rerender } = renderHook(
      ({ state, key }: { state: PillarState<number>; key: string }) =>
        useRetainedPillarState(state, key),
      { initialProps: { state: fresh(1), key: "live:1000" } },
    );
    expect(result.current).toMatchObject({ data: 1, stale: false });

    act(() => rerender({ state: fresh(2), key: "live:1000" }));
    const receivedAtBeforeDegraded = result.current.receivedAtMs;
    act(() => rerender({ state: degraded, key: "live:1000" }));
    expect(result.current).toMatchObject({
      data: 2,
      stale: true,
      degraded: { reason: "agent gone" },
      // The retained value keeps its original receive time, not the time
      // the degraded message that triggered retention arrived.
      receivedAtMs: receivedAtBeforeDegraded,
    });

    act(() => rerender({ state: fresh(3), key: "live:1000" }));
    expect(result.current).toMatchObject({ data: 3, stale: false });

    // A resubscribe on the same topic must not blank the view (item 20-4).
    act(() => rerender({ state: LOADING_STATE, key: "live:1000" }));
    expect(result.current).toMatchObject({ data: 3, stale: true, loading: true });

    // A topic change means the kept value describes something else.
    act(() => rerender({ state: degraded, key: "live:500" }));
    expect(result.current).toMatchObject({ data: null, stale: false, receivedAtMs: null });
  });
});
