import { act, renderHook } from "@testing-library/react";
import { describe, expect, it } from "vitest";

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

describe("retainLastGood", () => {
  it("keeps the previous data, marked stale, on a degraded message", () => {
    expect(retainLastGood({ data: 7, source: "agent" }, degraded)).toEqual({
      loading: false,
      error: null,
      degraded: { reason: "agent gone" },
      data: 7,
      source: "agent",
      stale: true,
    });
  });

  it("keeps the previous data, marked stale, on an error message", () => {
    expect(retainLastGood({ data: 7, source: "fallback" }, failed)).toMatchObject({
      error: { kind: "failed", message: "boom" },
      data: 7,
      stale: true,
    });
  });

  it("lets fresh data win and clears the stale mark", () => {
    expect(retainLastGood({ data: 7, source: "agent" }, fresh(9))).toMatchObject({
      data: 9,
      stale: false,
    });
  });

  it("never invents data: nothing kept means nothing shown", () => {
    expect(retainLastGood(null, degraded)).toMatchObject({ data: null, stale: false });
    expect(retainLastGood({ data: 7, source: "agent" }, LOADING_STATE)).toMatchObject({
      data: null,
      stale: false,
    });
    expect(retainLastGood({ data: 7, source: "agent" }, IDLE_STATE)).toMatchObject({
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
    act(() => rerender({ state: degraded, key: "live:1000" }));
    expect(result.current).toMatchObject({
      data: 2,
      stale: true,
      degraded: { reason: "agent gone" },
    });

    act(() => rerender({ state: fresh(3), key: "live:1000" }));
    expect(result.current).toMatchObject({ data: 3, stale: false });

    // A topic change means the kept value describes something else.
    act(() => rerender({ state: degraded, key: "live:500" }));
    expect(result.current).toMatchObject({ data: null, stale: false });
  });
});
