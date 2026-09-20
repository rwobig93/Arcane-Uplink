import { render } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { ThemeProvider } from "../../../../design";
import { themes } from "../../../../design/tokens/themes";
import { tileGroupChartColor, type TileValue } from "../../lib/tiles";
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
let setDataCount = 0;
type CapturedUPlotOpts = { series: Array<{ stroke?: string }> };
let lastOpts: CapturedUPlotOpts | null = null;

vi.mock("uplot", () => {
  class MockUPlot {
    static paths = { bars: () => () => {} };
    static pxRatio = 1;
    constructor(opts: CapturedUPlotOpts) {
      constructCount += 1;
      lastOpts = opts;
    }
    setData(): void {
      setDataCount += 1;
    }
    setSize(): void {}
    destroy(): void {}
  }
  return { default: MockUPlot };
});

/** A function call's return type is never narrowed by the caller, unlike a bare variable read -
 * avoids TS incorrectly treating `lastOpts` as permanently `null` after the reset below. */
function currentOpts(): CapturedUPlotOpts | null {
  return lastOpts;
}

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

  it("does not redraw the chart when a render brings no new reading", () => {
    const { rerender } = render(
      <ThemeProvider>
        <Tile tile={tile({ raw: 10 })} ts={1_000} size="full" />
      </ThemeProvider>,
    );
    rerender(
      <ThemeProvider>
        <Tile tile={tile({ raw: 20 })} ts={2_000} size="full" />
      </ThemeProvider>,
    );
    setDataCount = 0;

    // Same snapshot timestamp and reading, re-rendered for some other reason
    // (a config push, the problem banner appearing): the sparkline window has
    // not moved, so uPlot must not be handed new data - item 8-2.
    rerender(
      <ThemeProvider>
        <Tile tile={tile({ raw: 20 })} ts={2_000} size="full" />
      </ThemeProvider>,
    );
    expect(setDataCount).toBe(0);

    rerender(
      <ThemeProvider>
        <Tile tile={tile({ raw: 30 })} ts={3_000} size="full" />
      </ThemeProvider>,
    );
    expect(setDataCount).toBe(1);
  });

  it("keeps the value outside the chart element so the two can never overlap", () => {
    const { container } = render(
      <ThemeProvider>
        <Tile tile={tile()} ts={1_000} size="full" />
      </ThemeProvider>,
    );
    const chart = container.querySelector(".au-widget-tile__chart");
    const value = container.querySelector(".au-widget-tile__value");
    expect(chart).not.toBeNull();
    expect(value).not.toBeNull();
    expect(chart?.contains(value)).toBe(false);
  });

  it.each(Object.keys(themes) as Array<keyof typeof themes>)(
    "gives the chart a resolved theme colour, not the border's CSS var, in the %s theme",
    (themeId) => {
      lastOpts = null;
      const { rerender } = render(
        <ThemeProvider themeId={themeId}>
          <Tile tile={tile({ raw: 10 })} ts={1_000} size="full" />
        </ThemeProvider>,
      );
      // The chart only mounts once the sparkline has >= 2 points - see the first test above.
      rerender(
        <ThemeProvider themeId={themeId}>
          <Tile tile={tile({ raw: 20 })} ts={2_000} size="full" />
        </ThemeProvider>,
      );

      const stroke = currentOpts()?.series[1]?.stroke;
      // `CanvasRenderingContext2D`/uPlot's `stroke` never resolves `var(...)` - passing one
      // through silently draws in black, which was the user-reported bug.
      expect(stroke).not.toMatch(/^var\(/);
      expect(stroke).toBe(tileGroupChartColor("cpu", themes[themeId]));
    },
  );
});
