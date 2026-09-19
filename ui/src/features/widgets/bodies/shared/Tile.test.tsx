import { render } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { ThemeProvider } from "../../../../design";
import type { TileValue } from "../../lib/tiles";
import { Tile } from "./Tile";

/**
 * jsdom has no `ResizeObserver` - stubbed the same way as the design system's other uPlot-backed
 * tests (see `TimelineChart.test.tsx`).
 */
class FakeResizeObserver {
  observe(): void {}
  unobserve(): void {}
  disconnect(): void {}
}

vi.stubGlobal("ResizeObserver", FakeResizeObserver);

/**
 * Counts real `uPlot` construction so a test can prove a data-only update reuses the existing
 * chart instance instead of tearing it down and rebuilding it (see `TimeSeries.tsx`'s
 * `series`-keyed effect). jsdom has no real `<canvas>` 2D context, so this stub stands in for
 * uPlot the same way `TimelineChart.test.tsx` does.
 */
let constructCount = 0;

vi.mock("uplot", () => {
  class MockUPlot {
    static paths = { bars: () => () => {} };
    static pxRatio = 1;
    constructor() {
      constructCount += 1;
    }
    setData(): void {}
    setSize(): void {}
    destroy(): void {}
  }
  return { default: MockUPlot };
});

function tile(overrides: Partial<TileValue> = {}): TileValue {
  return {
    id: "cpu-load",
    group: "cpu",
    label: "CPU",
    value: "10%",
    raw: 10,
    ...overrides,
  };
}

describe("Tile", () => {
  it("does not recreate the uPlot chart when only the sparkline data updates", () => {
    constructCount = 0;
    // The sparkline buffer needs >= 2 points before `TimeSeries` leaves its empty state and
    // mounts a chart, so the first uPlot construction happens on the second tick.
    const { rerender } = render(
      <ThemeProvider>
        <Tile tile={tile({ raw: 10 })} ts={1_000} size="full" />
      </ThemeProvider>,
    );
    expect(constructCount).toBe(0);

    rerender(
      <ThemeProvider>
        <Tile tile={tile({ raw: 20 })} ts={2_000} size="full" />
      </ThemeProvider>,
    );
    expect(constructCount).toBe(1);

    // A later feed tick: a brand-new `TileValue` object (as `buildTiles` produces every time)
    // with the same label/group but a different reading and timestamp - only the chart's
    // `data` should change.
    rerender(
      <ThemeProvider>
        <Tile tile={tile({ raw: 30 })} ts={3_000} size="full" />
      </ThemeProvider>,
    );

    expect(constructCount).toBe(1);
  });
});
