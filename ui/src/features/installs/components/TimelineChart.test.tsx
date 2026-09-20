import { act, render, screen } from "@testing-library/react";
import type { ComponentProps } from "react";
import type uPlot from "uplot";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { ThemeProvider } from "../../../design";
import { themes } from "../../../design/tokens/themes";
import type { InstallBucket } from "../lib/buckets";
import { TimelineChart } from "./TimelineChart";

type ReliabilityEvent = generated.installs.ReliabilityEvent;

/**
 * jsdom has no `ResizeObserver` - stubbed the same way as the design
 * system's own `ResizeObserver` usage is exercised elsewhere (see
 * `useChartPointCount.test.tsx`); the chart never needs it to fire here.
 */
class FakeResizeObserver {
  observe(): void {}
  unobserve(): void {}
  disconnect(): void {}
}

vi.stubGlobal("ResizeObserver", FakeResizeObserver);

/**
 * jsdom has no real `<canvas>` 2D context (`getContext('2d')` returns
 * `null` without the optional `canvas` npm package), which crashes real
 * uPlot's async draw pass. These tests only assert on the empty-state text
 * rendered *around* the chart host (never inside the canvas itself), so a
 * minimal `uplot` stub is enough - it keeps the tests exercising the real
 * component tree/props instead of also depending on a canvas polyfill.
 */

/**
 * Every `new uPlot(opts, data, host)` call this mock sees, plus every
 * `setData` call on the resulting instance - lets tests assert on the exact
 * options/data the component hands to uPlot without needing a real canvas
 * (see the `constructorCalls`/`setDataCalls` resets in `beforeEach` below).
 */
const constructorCalls: { opts: uPlot.Options; data: uPlot.AlignedData }[] = [];
const setDataCalls: uPlot.AlignedData[] = [];

vi.mock("uplot", () => {
  class MockUPlot {
    static paths = { bars: () => () => {} };
    static pxRatio = 1;
    select = { left: 0, top: 0, width: 0, height: 0 };
    constructor(opts: uPlot.Options, data: uPlot.AlignedData) {
      constructorCalls.push({ opts, data });
    }
    setData(data: uPlot.AlignedData): void {
      setDataCalls.push(data);
    }
    setSize(): void {}
    setSelect(): void {}
    posToVal(): number {
      return 0;
    }
    valToPos(): number {
      return 0;
    }
    redraw(): void {}
    destroy(): void {}
  }
  return { default: MockUPlot };
});

afterEach(() => {
  constructorCalls.length = 0;
  setDataCalls.length = 0;
});

function bucket(overrides: Partial<InstallBucket> = {}): InstallBucket {
  return {
    start_unix_ms: Date.now(),
    installed: 1,
    updated: 0,
    uninstalled: 0,
    failed: 0,
    ...overrides,
  };
}

function reliabilityEvent(overrides: Partial<ReliabilityEvent> = {}): ReliabilityEvent {
  return {
    kind: "Crash",
    app_name: "Widget",
    app_identity_id: null,
    exe_path: null,
    app_version: null,
    ts_unix_ms: Date.now(),
    source_record_id: 1,
    provider: "Application Error",
    message: "Widget crashed",
    ...overrides,
  };
}

function renderChart(props: Partial<ComponentProps<typeof TimelineChart>> = {}) {
  return render(
    <ThemeProvider>
      <TimelineChart
        buckets={[bucket()]}
        bucketSize="hour"
        reliabilityEvents={[]}
        showReliability={false}
        onSelectionChange={vi.fn()}
        {...props}
      />
    </ThemeProvider>,
  );
}

describe("TimelineChart empty states", () => {
  it("shows the no-activity empty state when there are no buckets", () => {
    render(
      <ThemeProvider>
        <TimelineChart
          buckets={[]}
          bucketSize="hour"
          reliabilityEvents={[]}
          showReliability={false}
          onSelectionChange={vi.fn()}
        />
      </ThemeProvider>,
    );
    expect(screen.getByText("No install activity in this range")).toBeInTheDocument();
  });

  it("shows the reliability empty-state line when the overlay is on and there are no reliability events", () => {
    renderChart({ showReliability: true, reliabilityEvents: [] });
    expect(screen.getByText("No crashes or hangs recorded in this range.")).toBeInTheDocument();
  });

  it("hides the reliability empty-state line when there are reliability events", () => {
    renderChart({ showReliability: true, reliabilityEvents: [reliabilityEvent()] });
    expect(
      screen.queryByText("No crashes or hangs recorded in this range."),
    ).not.toBeInTheDocument();
  });

  it("hides the reliability empty-state line when the overlay is off", () => {
    renderChart({ showReliability: false, reliabilityEvents: [] });
    expect(
      screen.queryByText("No crashes or hangs recorded in this range."),
    ).not.toBeInTheDocument();
  });
});

describe("TimelineChart uPlot wiring", () => {
  it("turns off uPlot's built-in legend so it can't overlap the React footer", () => {
    renderChart();
    expect(constructorCalls).toHaveLength(1);
    expect(constructorCalls[0]!.opts.legend?.show).toBe(false);
  });

  it("gives both axes a non-black stroke sourced from the theme, not uPlot's #000 default", () => {
    renderChart();
    const [axisX, axisY] = constructorCalls[0]!.opts.axes!;
    const expectedStroke = themes.arcane.colors.text.secondary;
    expect(expectedStroke).not.toBe("#000");
    expect(expectedStroke).not.toBe("black");
    expect(axisX!.stroke).toBe(expectedStroke);
    expect(axisY!.stroke).toBe(expectedStroke);
  });

  /**
   * A sanity check that the bucket -> uPlot data pipeline itself carries
   * real counts through - `stackBuckets` was already proven correct by
   * runtime evidence (see `TimelineChart.tsx`'s `redraw` effect comment),
   * so this assertion already passed before that fix and can't by itself
   * catch a regression there. The regression test for the empty-graph
   * defect is `TimelineChart.scale.test.tsx`, which uses the real `uplot`
   * package instead of this mock - only the real library's own scale
   * resolution can observe the bug (a `redraw()` call clobbering uPlot's
   * pending x scale before its microtask-deferred commit applies it), and
   * this mock's `redraw` is a no-op.
   */
  it("hands uPlot at least one non-zero series value for buckets with events", () => {
    renderChart({ buckets: [bucket({ installed: 3 }), bucket({ installed: 4 })] });
    const [, ...series] = constructorCalls[0]!.data;
    const allValues = series.flatMap((s) => Array.from(s as number[]));
    expect(allValues.some((v) => v > 0)).toBe(true);
  });

  it("pushes count updates for the same domain through setData rather than a rebuild", () => {
    // Same `start_unix_ms` on both renders so the x-domain the constructor
    // effect keys off (`domainStart`/`domainEnd`) is unchanged and the
    // update is routed through `setData`, not a second `new uPlot(...)`.
    const start_unix_ms = Date.now();
    const { rerender } = renderChart({ buckets: [bucket({ start_unix_ms, installed: 1 })] });
    rerender(
      <ThemeProvider>
        <TimelineChart
          buckets={[bucket({ start_unix_ms, installed: 5 })]}
          bucketSize="hour"
          reliabilityEvents={[]}
          showReliability={false}
          onSelectionChange={vi.fn()}
        />
      </ThemeProvider>,
    );
    expect(constructorCalls).toHaveLength(1);
    expect(setDataCalls.length).toBeGreaterThan(0);
    const [, ...series] = setDataCalls[setDataCalls.length - 1]!;
    const allValues = series.flatMap((s) => Array.from(s as number[]));
    expect(allValues.some((v) => v > 0)).toBe(true);
  });
});

/**
 * These exercise the `setLegend` hook wiring by calling the captured handler
 * directly with a fake `u` (`{ legend: { idx } }`), the same shape uPlot
 * itself hands the hook (`uPlot.esm.js`'s `updateCursor()`: `legend.idx =
 * idx; setLegend();`) - this proves what the *component* does with a given
 * `legend.idx`, not that the real library calls the hook with that idx at
 * the right time. That library-level behaviour (fires only on an actual idx
 * change, `idx` is `null` outside the plot/data range) was confirmed by
 * reading the vendored `uplot` 1.6.32 source, not asserted by a test here -
 * this mock has no cursor-tracking logic to exercise it against.
 */
describe("TimelineChart hover readout", () => {
  it("wires a setLegend hook so the footer can react to the real cursor idx", () => {
    renderChart();
    const setLegendHooks = constructorCalls[0]!.opts.hooks?.setLegend;
    expect(setLegendHooks).toBeDefined();
    expect(setLegendHooks!.length).toBeGreaterThan(0);
  });

  it("shows the hovered bucket's timestamp and per-series counts instead of the static legend", () => {
    renderChart({ buckets: [bucket({ installed: 3, updated: 1, uninstalled: 0, failed: 2 })] });
    const setLegend = constructorCalls[0]!.opts.hooks!.setLegend![0]!;
    act(() => {
      setLegend({ legend: { idx: 0 } } as unknown as uPlot);
    });
    const hover = screen.getByLabelText("Hovered bucket");
    expect(hover.textContent).toContain("Installed: 3");
    expect(hover.textContent).toContain("Updated: 1");
    expect(hover.textContent).toContain("Uninstalled: 0");
    expect(hover.textContent).toContain("Failed: 2");
    expect(screen.queryByLabelText("Timeline chart legend")).not.toBeInTheDocument();
  });

  it("falls back to the static legend, not a fabricated readout, when idx is null (cursor outside the data range)", () => {
    renderChart();
    const setLegend = constructorCalls[0]!.opts.hooks!.setLegend![0]!;
    act(() => {
      setLegend({ legend: { idx: 0 } } as unknown as uPlot);
    });
    expect(screen.getByLabelText("Hovered bucket")).toBeInTheDocument();

    act(() => {
      setLegend({ legend: { idx: null } } as unknown as uPlot);
    });
    expect(screen.queryByLabelText("Hovered bucket")).not.toBeInTheDocument();
    expect(screen.getByLabelText("Timeline chart legend")).toBeInTheDocument();
  });

  it("renders a bucket that genuinely has zero events as 0, not '-' or blank", () => {
    renderChart({ buckets: [bucket({ installed: 0, updated: 0, uninstalled: 0, failed: 0 })] });
    const setLegend = constructorCalls[0]!.opts.hooks!.setLegend![0]!;
    act(() => {
      setLegend({ legend: { idx: 0 } } as unknown as uPlot);
    });
    const hover = screen.getByLabelText("Hovered bucket");
    expect(hover.textContent).toContain("Installed: 0");
    expect(hover.textContent).not.toMatch(/Installed: -/);
  });
});
