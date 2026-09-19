import { describe, expect, it } from "vitest";

import { WidgetBudget } from "./budget";
import { EMPTY_FEED, reduceFeed } from "./feed";
import type { WidgetFeedMessage } from "./types";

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
    expect(degraded).toEqual({ snapshot, source: "agent", problem: "offline" });
    const errored = reduceFeed(degraded, { kind: "error", message: "boom" });
    expect(errored.snapshot).toBe(snapshot);
    expect(errored.problem).toBe("boom");
    expect(
      reduceFeed(errored, { kind: "snapshot", source: "fallback", snapshot }).problem,
    ).toBeNull();
  });
});
