import { renderHook } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { useSparklineBuffer, type SparklinePoint } from "./useSparklineBuffer";

const WINDOW_MS = 5 * 60_000;

function renderBuffer(
  initialPoint: SparklinePoint | null,
  initialSeed: SparklinePoint[] | null = null,
) {
  return renderHook(
    ({ point, seed }: { point: SparklinePoint | null; seed: SparklinePoint[] | null }) =>
      useSparklineBuffer(point, WINDOW_MS, seed),
    { initialProps: { point: initialPoint, seed: initialSeed } },
  );
}

describe("useSparklineBuffer", () => {
  it("merges a seed's points into the buffer once it arrives", () => {
    const seed: SparklinePoint[] = [
      { ts: 900_000, value: 10 },
      { ts: 950_000, value: 20 },
    ];
    const { result, rerender } = renderBuffer(null, null);
    expect(result.current).toEqual([]);

    rerender({ point: null, seed });
    expect(result.current).toEqual(seed);
  });

  it("dedupes a live point against an existing timestamp instead of appending a duplicate", () => {
    const seed: SparklinePoint[] = [{ ts: 1_000_000, value: 1 }];
    const { result, rerender } = renderBuffer(null, null);
    rerender({ point: null, seed });
    expect(result.current).toEqual(seed);

    rerender({ point: { ts: 1_000_000, value: 2 }, seed });
    expect(result.current).toEqual([{ ts: 1_000_000, value: 2 }]);
  });

  it("evicts points once they fall outside the time window", () => {
    const seed: SparklinePoint[] = [{ ts: 0, value: 1 }];
    const { result, rerender } = renderBuffer(null, null);
    rerender({ point: null, seed });
    expect(result.current).toEqual(seed);

    // A live point far enough past the seeded one pushes it outside the window relative to
    // the newest known timestamp - eviction is time-based, not a max point count.
    rerender({ point: { ts: WINDOW_MS + 50, value: 2 }, seed });
    expect(result.current).toEqual([{ ts: WINDOW_MS + 50, value: 2 }]);
  });

  it("skips a null point instead of pushing a fabricated value", () => {
    const { result, rerender } = renderBuffer(null, null);
    expect(result.current).toEqual([]);
    rerender({ point: null, seed: null });
    expect(result.current).toEqual([]);
  });
});
