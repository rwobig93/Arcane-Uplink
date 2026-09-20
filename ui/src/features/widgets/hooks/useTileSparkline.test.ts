import { renderHook } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { TileSparkline, useTileSparkline, type SparklineSample } from "./useTileSparkline";

const WINDOW_MS = 60_000;

describe("TileSparkline", () => {
  it("plots uPlot-aligned seconds and values", () => {
    const sparkline = TileSparkline.of({ ts: 2_000, value: 5 }).append(
      { ts: 3_000, value: 7 },
      WINDOW_MS,
    );
    expect(sparkline.data).toEqual([
      [2, 3],
      [5, 7],
    ]);
    expect(sparkline.length).toBe(2);
  });

  it("drops samples older than the window, measured from the newest sample", () => {
    let sparkline = TileSparkline.of({ ts: 0, value: 1 });
    sparkline = sparkline.append({ ts: 30_000, value: 2 }, WINDOW_MS);
    // Exactly `windowMs` old is still inside the window; older is dropped.
    sparkline = sparkline.append({ ts: 90_000, value: 3 }, WINDOW_MS);
    expect(sparkline.data).toEqual([
      [30, 90],
      [2, 3],
    ]);
    expect(sparkline.append({ ts: 91_000, value: 4 }, WINDOW_MS).data).toEqual([
      [90, 91],
      [3, 4],
    ]);
  });

  it("returns the same instance for a repeated or out-of-order sample, so the chart is not redrawn", () => {
    const sparkline = TileSparkline.of({ ts: 5_000, value: 1 }).append(
      { ts: 6_000, value: 2 },
      WINDOW_MS,
    );
    expect(sparkline.append({ ts: 6_000, value: 9 }, WINDOW_MS)).toBe(sparkline);
    expect(sparkline.append({ ts: 4_000, value: 9 }, WINDOW_MS)).toBe(sparkline);
  });

  it("starts empty for an unknown reading rather than plotting a fabricated zero", () => {
    expect(TileSparkline.of(null).length).toBe(0);
    expect(TileSparkline.of(null).data).toEqual([[], []]);
  });
});

describe("useTileSparkline", () => {
  it("appends each new sample and keeps `data` identity stable while nothing arrives", () => {
    const { result, rerender } = renderHook(
      ({ sample }: { sample: SparklineSample | null }) => useTileSparkline(sample, WINDOW_MS),
      { initialProps: { sample: { ts: 1_000, value: 1 } as SparklineSample | null } },
    );
    const first = result.current.data;

    rerender({ sample: { ts: 2_000, value: 2 } });
    expect(result.current.data).toEqual([
      [1, 2],
      [1, 2],
    ]);
    expect(result.current.data).not.toBe(first);

    const second = result.current.data;
    // A render with no new reading (e.g. a config push) must not hand
    // `TimeSeries` a new `data` array, which would force a uPlot redraw.
    rerender({ sample: null });
    expect(result.current.data).toBe(second);
  });
});
