import { act, render } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { mockOffsetDimensions, restoreOffsetDimensions } from "../../../test/mockOffsetDimensions";
import { ThemeProvider } from "../../theme/ThemeProvider";
import { themes } from "../../tokens/themes";
import { TimeSeries } from "./TimeSeries";

/**
 * jsdom has no real `ResizeObserver` - this fake captures the callback so a test can trigger it
 * manually and assert what `setSize` was called with, the same way `Tile.test.tsx` stubs uPlot.
 */
let triggerResize: (() => void) | null = null;

class FakeResizeObserver {
  constructor(callback: () => void) {
    triggerResize = callback;
  }
  observe(): void {}
  unobserve(): void {}
  disconnect(): void {}
}

vi.stubGlobal("ResizeObserver", FakeResizeObserver);

let setSizeCalls: Array<{ width: number; height: number }> = [];

/** Captures the `opts` handed to `uPlot`'s constructor so a test can assert on `scales`/`axes`
 * without a real canvas 2D context - jsdom has none, the same constraint `Tile.test.tsx` works
 * around for its own uPlot-backed assertions. */
type CapturedUPlotOpts = {
  scales?: Record<string, { range?: [number, number]; time?: boolean }>;
  axes?: Array<{ show?: boolean; stroke?: string }>;
  legend?: { show?: boolean };
  cursor?: { show?: boolean };
  hooks?: { setLegend?: Array<(u: { legend: { idx: number | null } }) => void> };
};
let lastOpts: CapturedUPlotOpts | null = null;
let constructCount = 0;

vi.mock("uplot", () => {
  class MockUPlot {
    static paths = { bars: () => () => {} };
    static pxRatio = 1;
    constructor(opts: CapturedUPlotOpts) {
      lastOpts = opts;
      constructCount++;
    }
    setData(): void {}
    setSize(size: { width: number; height: number }): void {
      setSizeCalls.push(size);
    }
    destroy(): void {}
  }
  return { default: MockUPlot };
});

/** A function call's return type is never narrowed by the caller, unlike a bare variable read -
 * avoids TS incorrectly treating `lastOpts` as permanently `null` after a reset. */
function currentOpts(): CapturedUPlotOpts | null {
  return lastOpts;
}

function stubRect(host: HTMLElement, width: number, height: number): void {
  vi.spyOn(host, "getBoundingClientRect").mockReturnValue({
    width,
    height,
    top: 0,
    left: 0,
    right: width,
    bottom: height,
    x: 0,
    y: 0,
    toJSON: () => {},
  } as DOMRect);
}

describe("TimeSeries", () => {
  it("honours an explicit height below the auto-size floor instead of stretching the canvas past it", () => {
    setSizeCalls = [];
    const { container } = render(
      <ThemeProvider>
        <TimeSeries data={[[], []]} series={[{ label: "CPU" }]} height={32} />
      </ThemeProvider>,
    );

    // Widget tiles request exactly this: a 32px-tall host that's genuinely 32px in the DOM (no
    // shrinking flex parent involved here) - the canvas must match it, not the old 50px floor.
    stubRect(container.querySelector(".au-time-series") as HTMLElement, 100, 32);
    triggerResize?.();

    expect(setSizeCalls[setSizeCalls.length - 1]?.height).toBe(32);
  });

  it("still floors auto-sized charts (no explicit height) so a transient near-zero measurement doesn't hide them", () => {
    setSizeCalls = [];
    const { container } = render(
      <ThemeProvider>
        <TimeSeries data={[[], []]} series={[{ label: "CPU" }]} />
      </ThemeProvider>,
    );

    stubRect(container.querySelector(".au-time-series") as HTMLElement, 100, 10);
    triggerResize?.();

    expect(setSizeCalls[setSizeCalls.length - 1]?.height).toBe(50);
  });

  it("pins the y scale when `yRange` is set, and leaves it to uPlot's auto-scale otherwise", () => {
    lastOpts = null;
    render(
      <ThemeProvider>
        <TimeSeries data={[[], []]} series={[{ label: "Disk" }]} yRange={[0, 100]} />
      </ThemeProvider>,
    );
    expect(currentOpts()?.scales?.y?.range).toEqual([0, 100]);

    lastOpts = null;
    render(
      <ThemeProvider>
        <TimeSeries data={[[], []]} series={[{ label: "Network" }]} />
      </ThemeProvider>,
    );
    // Guards every non-percentage caller (bytes/sec, temperatures): omitting `yRange` must not
    // leave a stray `y` scale behind for uPlot to auto-scale strangely.
    expect(currentOpts()?.scales?.y).toBeUndefined();
  });

  it("reuses the chart when a re-render only brings new data and a structurally identical series", () => {
    // The resources overview HUD re-renders on every 1s snapshot and passes a fresh `series`
    // literal each time (item 9-16). Rebuilding uPlot - canvas, ResizeObserver and all - five
    // times a second is what pushed the ambient scene's frame off its budget.
    constructCount = 0;
    const { rerender } = render(
      <ThemeProvider defaultThemeId="arcane">
        <TimeSeries data={[[1], [10]]} series={[{ label: "CPU" }]} height={40} />
      </ThemeProvider>,
    );
    expect(constructCount).toBe(1);

    rerender(
      <ThemeProvider defaultThemeId="arcane">
        <TimeSeries
          data={[
            [1, 2],
            [10, 11],
          ]}
          series={[{ label: "CPU" }]}
          height={40}
        />
      </ThemeProvider>,
    );

    expect(constructCount).toBe(1);
  });

  it("rebuilds the chart when the series or the y range genuinely changes", () => {
    constructCount = 0;
    const { rerender } = render(
      <ThemeProvider defaultThemeId="arcane">
        <TimeSeries data={[[1], [10]]} series={[{ label: "CPU" }]} height={40} />
      </ThemeProvider>,
    );

    rerender(
      <ThemeProvider defaultThemeId="arcane">
        <TimeSeries data={[[1], [10]]} series={[{ label: "GPU" }]} height={40} />
      </ThemeProvider>,
    );
    expect(constructCount).toBe(2);

    rerender(
      <ThemeProvider defaultThemeId="arcane">
        <TimeSeries data={[[1], [10]]} series={[{ label: "GPU", color: "#ff0000" }]} height={40} />
      </ThemeProvider>,
    );
    expect(constructCount).toBe(3);

    rerender(
      <ThemeProvider defaultThemeId="arcane">
        <TimeSeries
          data={[[1], [10]]}
          series={[{ label: "GPU", color: "#ff0000" }]}
          height={40}
          yRange={[0, 100]}
        />
      </ThemeProvider>,
    );
    expect(constructCount).toBe(4);
  });

  it("draws axes with a theme-derived stroke, not uPlot's default black", () => {
    lastOpts = null;
    render(
      <ThemeProvider defaultThemeId="arcane">
        <TimeSeries data={[[], []]} series={[{ label: "CPU" }]} showAxes />
      </ThemeProvider>,
    );
    const strokes = currentOpts()?.axes?.map((axis) => axis.stroke);
    expect(strokes).toEqual([
      themes.arcane.colors.text.secondary,
      themes.arcane.colors.text.secondary,
    ]);
  });

  it("never enables uPlot's native legend, regardless of `showLegend`", () => {
    // The native legend is a `<table>` that renders in normal flow inside the fixed-height chart
    // host with no reserved space - see the uPlot entry in `library-gotchas.md`. `legend.show`
    // must stay `false` at the uPlot options level in every case; the caller-visible legend is the
    // React footer asserted separately below.
    lastOpts = null;
    render(
      <ThemeProvider>
        <TimeSeries data={[[], []]} series={[{ label: "CPU" }]} showLegend={false} />
      </ThemeProvider>,
    );
    expect(currentOpts()?.legend).toEqual({ show: false });

    lastOpts = null;
    render(
      <ThemeProvider>
        <TimeSeries data={[[], []]} series={[{ label: "CPU" }]} showLegend />
      </ThemeProvider>,
    );
    expect(currentOpts()?.legend).toEqual({ show: false });
  });

  it("decouples the hover cursor from `showLegend`: on by default with the legend off, and can be turned off independently of the legend", () => {
    lastOpts = null;
    render(
      <ThemeProvider>
        <TimeSeries data={[[], []]} series={[{ label: "CPU" }]} />
      </ThemeProvider>,
    );
    // Old behaviour gated the cursor on `showLegend` (`cursor: { show: !showLegend ? false : true
    // }`), so a legend-less caller had no hover readout at all - the new default restores it.
    expect(currentOpts()?.cursor).toEqual({ show: true });

    lastOpts = null;
    render(
      <ThemeProvider>
        <TimeSeries data={[[], []]} series={[{ label: "CPU" }]} showCursor={false} />
      </ThemeProvider>,
    );
    expect(currentOpts()?.cursor).toEqual({ show: false });

    lastOpts = null;
    render(
      <ThemeProvider>
        <TimeSeries data={[[], []]} series={[{ label: "CPU" }]} showLegend showCursor={false} />
      </ThemeProvider>,
    );
    // The previously-impossible combination: legend on, cursor off.
    expect(currentOpts()?.cursor).toEqual({ show: false });
  });

  it("renders the React legend footer only when `showLegend` is on, as a sibling of the chart host rather than nested inside it", () => {
    const { container: withoutLegend } = render(
      <ThemeProvider>
        <TimeSeries data={[[], []]} series={[{ label: "CPU" }]} />
      </ThemeProvider>,
    );
    expect(withoutLegend.querySelector(".au-time-series__footer")).toBeNull();

    const { container: withLegend } = render(
      <ThemeProvider>
        <TimeSeries data={[[], []]} series={[{ label: "CPU" }, { label: "Memory" }]} showLegend />
      </ThemeProvider>,
    );
    const host = withLegend.querySelector(".au-time-series") as HTMLElement;
    const footer = withLegend.querySelector(".au-time-series__footer") as HTMLElement;
    expect(footer).not.toBeNull();
    expect(footer.textContent).toContain("CPU");
    expect(footer.textContent).toContain("Memory");
    // A footer nested INSIDE the fixed-height chart host would reproduce exactly the overflow bug
    // the native legend had - it must be a sibling instead.
    expect(host.contains(footer)).toBe(false);
    expect(footer.parentElement).toBe(host.parentElement);
  });

  it("shows the hovered per-series value in the footer once uPlot's setLegend hook fires, and falls back to a static label-only list otherwise", () => {
    lastOpts = null;
    const { container } = render(
      <ThemeProvider>
        <TimeSeries
          data={[
            [1, 2, 3],
            [10, 20, 30],
          ]}
          series={[{ label: "CPU" }]}
          showLegend
        />
      </ThemeProvider>,
    );

    const footerBefore = container.querySelector(".au-time-series__footer") as HTMLElement;
    expect(footerBefore.textContent?.trim()).toBe("CPU");

    act(() => {
      currentOpts()?.hooks?.setLegend?.[0]?.({ legend: { idx: 1 } });
    });

    const footerAfter = container.querySelector(".au-time-series__footer") as HTMLElement;
    expect(footerAfter.textContent).toContain("CPU: 20");
  });

  it("uses a caller-supplied `formatValue` for the hovered legend value when given (item 17-10)", () => {
    lastOpts = null;
    const { container } = render(
      <ThemeProvider>
        <TimeSeries
          data={[
            [1, 2, 3],
            [10, 20, 30],
          ]}
          series={[{ label: "CPU" }]}
          showLegend
          formatValue={(value) => `~${value}~`}
        />
      </ThemeProvider>,
    );

    act(() => {
      currentOpts()?.hooks?.setLegend?.[0]?.({ legend: { idx: 1 } });
    });

    const footer = container.querySelector(".au-time-series__footer") as HTMLElement;
    expect(footer.textContent).toContain("CPU: ~20~");
  });

  it("still renders a dash for a null/NaN hovered value even with `formatValue` set, without ever calling it", () => {
    lastOpts = null;
    const formatValue = vi.fn((value: number) => String(value));
    const { container } = render(
      <ThemeProvider>
        <TimeSeries
          data={[
            [1, 2],
            [10, null as unknown as number],
          ]}
          series={[{ label: "CPU" }]}
          showLegend
          formatValue={formatValue}
        />
      </ThemeProvider>,
    );

    act(() => {
      currentOpts()?.hooks?.setLegend?.[0]?.({ legend: { idx: 1 } });
    });

    const footer = container.querySelector(".au-time-series__footer") as HTMLElement;
    expect(footer.textContent).toContain("CPU: -");
    expect(formatValue).not.toHaveBeenCalled();
  });

  it("omitting `formatValue` keeps the exact historical legend formatting - purely additive (item 17-10)", () => {
    lastOpts = null;
    const { container } = render(
      <ThemeProvider>
        <TimeSeries
          data={[
            [1, 2],
            [10, 20.5],
          ]}
          series={[{ label: "CPU" }]}
          showLegend
        />
      </ThemeProvider>,
    );

    act(() => {
      currentOpts()?.hooks?.setLegend?.[0]?.({ legend: { idx: 1 } });
    });

    const footer = container.querySelector(".au-time-series__footer") as HTMLElement;
    // Non-integer still rounds to 2 decimals, exactly as before `formatValue` existed.
    expect(footer.textContent).toContain("CPU: 20.50");
  });

  it("does not let the legend footer overflow the fixed-height chart host - the wrapping container carries no fixed height of its own", () => {
    mockOffsetDimensions(20);
    const { container } = render(
      <ThemeProvider>
        <TimeSeries
          data={[
            [1, 2],
            [10, 20],
          ]}
          series={[{ label: "CPU" }]}
          height={100}
          showLegend
        />
      </ThemeProvider>,
    );

    const root = container.querySelector(".au-time-series-root") as HTMLElement;
    const host = container.querySelector(".au-time-series") as HTMLElement;

    // The chart host still gets exactly the requested plot-area height...
    expect(host.style.height).toBe("100px");
    // ...but the wrapping root has no fixed/clipped height of its own, so the footer below the
    // host gets real, additional layout space instead of being squeezed into or overflowing past
    // a box sized only for the chart (the old bug: a fixed-height host with unreserved legend
    // space inside it).
    expect(root.style.height).toBe("");

    restoreOffsetDimensions();
  });
});
