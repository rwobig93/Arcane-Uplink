import { describe, expect, it } from "vitest";

import { WidgetBudget } from "./budget";
import { EMPTY_FEED, reduceFeed, reduceReplay } from "./feed";
import type { WidgetFeedMessage, WidgetSeedSeries } from "./types";

describe("WidgetBudget", () => {
  it("scales the per-widget budget with the number of open widgets", () => {
    expect(WidgetBudget.estimate(0)).toEqual({ memoryMb: 0, cpuPct: 0 });
    expect(WidgetBudget.estimate(3)).toEqual({ memoryMb: 240, cpuPct: 3 });
    expect(WidgetBudget.estimate(-1)).toEqual({ memoryMb: 0, cpuPct: 0 });
  });
});

describe("reduceFeed", () => {
  const snapshot = { ts_unix_ms: 1 } as unknown as Extract<
    WidgetFeedMessage,
    { kind: "snapshot" }
  >["snapshot"];

  it("keeps the last snapshot through degraded and error messages, and clears the problem on recovery", () => {
    const live = reduceFeed(EMPTY_FEED, { kind: "snapshot", source: "agent", snapshot });
    const degraded = reduceFeed(live, { kind: "degraded", reason: "offline" });
    expect(degraded).toEqual({ snapshot, source: "agent", problem: "offline", seed: null });
    const errored = reduceFeed(degraded, { kind: "error", message: "boom" });
    expect(errored.snapshot).toBe(snapshot);
    expect(errored.problem).toBe("boom");
    expect(
      reduceFeed(errored, { kind: "snapshot", source: "fallback", snapshot }).problem,
    ).toBeNull();
  });

  it("keeps the history seed across later snapshots", () => {
    const series: WidgetSeedSeries[] = [
      { key: { metric: "CpuTotalPct", instance: null }, ts: [1], values: [2] },
    ];
    const seeded = reduceFeed(EMPTY_FEED, { kind: "seed", series });
    expect(seeded.seed).toBe(series);
    expect(reduceFeed(seeded, { kind: "snapshot", source: "agent", snapshot }).seed).toBe(series);
  });
});

describe("reduceReplay", () => {
  const snapshot = { ts_unix_ms: 1 } as unknown as Extract<
    WidgetFeedMessage,
    { kind: "snapshot" }
  >["snapshot"];
  const live = { ts_unix_ms: 2 } as unknown as typeof snapshot;
  const series: WidgetSeedSeries[] = [
    { key: { metric: "CpuTotalPct", instance: null }, ts: [1], values: [2] },
  ];

  it("fills in what the live feed has not delivered yet", () => {
    const replay: WidgetFeedMessage[] = [
      { kind: "seed", series },
      { kind: "snapshot", source: "agent", snapshot },
    ];
    const state = replay.reduce(reduceReplay, EMPTY_FEED);
    expect(state.seed).toBe(series);
    expect(state.snapshot).toBe(snapshot);
  });

  it("never replaces what the live feed already delivered while the replay was in flight", () => {
    const current = reduceFeed(reduceFeed(EMPTY_FEED, { kind: "seed", series }), {
      kind: "snapshot",
      source: "agent",
      snapshot: live,
    });
    const replay: WidgetFeedMessage[] = [
      { kind: "seed", series: [] },
      { kind: "snapshot", source: "agent", snapshot },
    ];
    const state = replay.reduce(reduceReplay, current);
    expect(state).toBe(current);
  });
});
