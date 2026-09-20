import { renderHook } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import {
  TileSparkline,
  useTileSparkline,
  type SparklineSample,
  type SparklineSeed,
} from "./useTileSparkline";

const WINDOW_MS = 60_000;
/** Far enough from 0 that the window's left edge stays a readable number of seconds. */
const NOW_MS = 600_000;

function sparkline(...samples: SparklineSample[]): TileSparkline {
  return samples.reduce(
    (current, sample) => current.append(sample, WINDOW_MS),
    TileSparkline.EMPTY,
  );
}

describe("TileSparkline", () => {
  it("plots uPlot-aligned seconds and values", () => {
    const chart = sparkline({ ts: NOW_MS, value: 5 }, { ts: NOW_MS + 1_000, value: 7 });
    // The window's left edge moves with the newest reading: 601s back to 541s.
    expect(chart.data).toEqual([
      [541, 600, 601],
      [null, 5, 7],
    ]);
    expect(chart.length).toBe(2);
  });

  it("spans the whole window from its first reading rather than shrinking to it", () => {
    const chart = sparkline({ ts: NOW_MS, value: 5 });
    // The left edge is a null, not a zero: nothing was measured back there, and
    // a flat 0 line would read as a real measurement.
    expect(chart.data).toEqual([
      [540, 600],
      [null, 5],
    ]);
    expect(chart.length).toBe(1);
  });

  it("drops samples older than the window and breaks the line across the hole they left", () => {
    let chart = sparkline({ ts: NOW_MS, value: 1 }, { ts: NOW_MS + 30_000, value: 2 });
    // Exactly `windowMs` old is still inside the window; older is dropped.
    chart = chart.append({ ts: NOW_MS + 90_000, value: 3 }, WINDOW_MS);
    expect(chart.data).toEqual([
      [630, 631, 690],
      [2, null, 3],
    ]);
    expect(chart.length).toBe(2);
  });

  it("returns the same instance for a repeated or out-of-order sample, so the chart is not redrawn", () => {
    const chart = sparkline({ ts: NOW_MS, value: 1 }, { ts: NOW_MS + 1_000, value: 2 });
    expect(chart.append({ ts: NOW_MS + 1_000, value: 9 }, WINDOW_MS)).toBe(chart);
    expect(chart.append({ ts: NOW_MS - 1_000, value: 9 }, WINDOW_MS)).toBe(chart);
    expect(chart.merge({ ts: [], values: [] }, WINDOW_MS)).toBe(chart);
  });

  it("starts empty for an unknown reading rather than plotting a fabricated zero", () => {
    expect(TileSparkline.EMPTY.length).toBe(0);
    expect(TileSparkline.EMPTY.data).toEqual([[], []]);
  });

  it("merges seeded history with live readings and keeps the live value on a shared timestamp", () => {
    const seed: SparklineSeed = {
      ts: [NOW_MS - 3_000, NOW_MS - 2_000, NOW_MS - 1_000, NOW_MS],
      values: [1, 2, 3, 99],
    };
    const chart = sparkline({ ts: NOW_MS, value: 5 }).merge(seed, WINDOW_MS);
    expect(chart.data).toEqual([
      [540, 597, 598, 599, 600],
      [null, 1, 2, 3, 5],
    ]);
    expect(chart.length).toBe(4);
  });

  it("leaves the stretch between seeded history and the live readings a gap", () => {
    const seed: SparklineSeed = {
      ts: [NOW_MS - 60_000, NOW_MS - 59_000, NOW_MS - 58_000],
      values: [1, 2, 3],
    };
    const chart = sparkline({ ts: NOW_MS, value: 5 }).merge(seed, WINDOW_MS);
    expect(chart.data).toEqual([
      [540, 541, 542, 543, 600],
      [1, 2, 3, null, 5],
    ]);
  });

  it("evicts seeded points that fall outside the window", () => {
    const seed: SparklineSeed = { ts: [NOW_MS - 120_000, NOW_MS - 30_000], values: [1, 2] };
    const chart = sparkline({ ts: NOW_MS, value: 5 }).merge(seed, WINDOW_MS);
    expect(chart.data).toEqual([
      [540, 570, 571, 600],
      [null, 2, null, 5],
    ]);
  });
});

describe("useTileSparkline", () => {
  it("appends each new sample and keeps `data` identity stable while nothing arrives", () => {
    const { result, rerender } = renderHook(
      ({ sample }: { sample: SparklineSample | null }) => useTileSparkline(sample, WINDOW_MS),
      { initialProps: { sample: { ts: NOW_MS, value: 1 } as SparklineSample | null } },
    );
    const first = result.current.data;

    rerender({ sample: { ts: NOW_MS + 1_000, value: 2 } });
    expect(result.current.data).toEqual([
      [541, 600, 601],
      [null, 1, 2],
    ]);
    expect(result.current.data).not.toBe(first);

    const second = result.current.data;
    // A render with no new reading (e.g. a config push) must not hand
    // `TimeSeries` a new `data` array, which would force a uPlot redraw.
    rerender({ sample: null });
    expect(result.current.data).toBe(second);
  });

  it("merges a late seed once, then keeps appending live readings", () => {
    const seed: SparklineSeed = { ts: [NOW_MS - 2_000, NOW_MS - 1_000], values: [1, 2] };
    const { result, rerender } = renderHook(
      ({ sample, seed }: { sample: SparklineSample | null; seed: SparklineSeed | null }) =>
        useTileSparkline(sample, WINDOW_MS, seed),
      {
        initialProps: {
          sample: { ts: NOW_MS, value: 3 } as SparklineSample | null,
          seed: null as SparklineSeed | null,
        },
      },
    );
    expect(result.current.length).toBe(1);

    rerender({ sample: { ts: NOW_MS, value: 3 }, seed });
    expect(result.current.data).toEqual([
      [540, 598, 599, 600],
      [null, 1, 2, 3],
    ]);

    const merged = result.current.data;
    // The same seed on a later render must not be merged again.
    rerender({ sample: { ts: NOW_MS + 1_000, value: 4 }, seed });
    expect(result.current.data).toEqual([
      [541, 598, 599, 600, 601],
      [null, 1, 2, 3, 4],
    ]);

    rerender({ sample: null, seed });
    expect(result.current.data).not.toBe(merged);
    expect(result.current.length).toBe(4);
  });
});
