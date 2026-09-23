import { render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import * as themeContext from "../../../design/theme/ThemeContext";
import { ThemeProvider, themes } from "../../../design";
import { heatmapColor, heatmapTextColor } from "../lib/heatmapColor";
import { CpuHeatmap } from "./CpuHeatmap";

const stops = {
  success: themes.arcane.colors.status.success,
  warning: themes.arcane.colors.status.warning,
  danger: themes.arcane.colors.status.danger,
};

function renderHeatmap(perCorePct: number[] | null) {
  return render(
    <ThemeProvider>
      <CpuHeatmap perCorePct={perCorePct} />
    </ThemeProvider>,
  );
}

/**
 * A render-count spy for `CpuHeatmap`'s memoisation tests (13-6). `React.Profiler`'s `onRender`
 * turned out not to be a reliable signal here: calling `render(...).rerender(...)` always
 * re-executes every ancestor passed to it (`ThemeProvider` included), and that alone makes React
 * revisit/diff the `Profiler` fiber and fire `onRender` even when a `React.memo` child underneath
 * it fully bails out and never re-executes (verified empirically - a `console.log` placed directly
 * in the component body proved the body itself ran only once while `onRender` fired twice).
 *
 * `useTheme` is called unconditionally by `CpuHeatmap` and by `Panel` (its own child, part of the
 * same memoised subtree), on every genuine execution and never otherwise, so spying on it is an
 * exact, content-independent signal of whether that subtree actually re-rendered - unlike spying
 * on `heatmapColor`/`heatmapTextColor`, which are skipped entirely when every core is unknown.
 * Spied via its source module (`design/theme/ThemeContext`) rather than the `design` barrel:
 * `Panel` imports `useTheme` directly from that source module, bypassing the barrel re-export, so
 * a barrel-level spy misses its calls.
 */
function renderCountSpy() {
  return vi.spyOn(themeContext, "useTheme");
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe("CpuHeatmap", () => {
  it("shows every core's number and percentage", () => {
    renderHeatmap([12, 87]);
    expect(screen.getByText("C0")).toBeInTheDocument();
    expect(screen.getByText("12%")).toBeInTheDocument();
    expect(screen.getByText("C1")).toBeInTheDocument();
    expect(screen.getByText("87%")).toBeInTheDocument();
  });

  it("shows a dash, not 0, for an unknown core value", () => {
    renderHeatmap([50, Number.NaN]);
    const cells = screen.getAllByRole("listitem");
    expect(cells[1]).toHaveTextContent("—");
    expect(cells[1]).not.toHaveTextContent("0%");
    expect(screen.queryByText("0%")).not.toBeInTheDocument();
  });

  it("picks a text colour that contrasts with the cell's fill", () => {
    renderHeatmap([0, 100]);
    const cells = screen.getAllByRole("listitem");

    const lowBackground = heatmapColor(0, stops);
    const highBackground = heatmapColor(100, stops);
    expect(cells[0]).toHaveStyle({ color: heatmapTextColor(lowBackground) });
    expect(cells[1]).toHaveStyle({ color: heatmapTextColor(highBackground) });
    // The two fills are different enough that they resolve to different
    // (contrasting) text colours - not the same colour for every cell.
    expect(heatmapTextColor(lowBackground)).not.toBe(heatmapTextColor(highBackground));
  });

  // 13-6: `perCorePct` arrives as a fresh array reference every IPC tick even when every core's
  // own value is unchanged, so a plain `React.memo` would be a no-op - these assert the custom
  // comparator actually engages (and, in the other direction, never masks a real change).
  describe("re-render memoisation", () => {
    it("does not re-render when every core's value is unchanged, only the array reference", () => {
      const spy = renderCountSpy();
      const view = renderHeatmap([12, 87]);
      const callsBefore = spy.mock.calls.length;
      // New array, same values - simulates an unrelated field changing elsewhere in the tick.
      view.rerender(
        <ThemeProvider>
          <CpuHeatmap perCorePct={[12, 87]} />
        </ThemeProvider>,
      );
      expect(spy.mock.calls.length).toBe(callsBefore);
    });

    it("re-renders when a core's own value changes", () => {
      const spy = renderCountSpy();
      const view = renderHeatmap([12, 87]);
      const callsBefore = spy.mock.calls.length;
      view.rerender(
        <ThemeProvider>
          <CpuHeatmap perCorePct={[12, 90]} />
        </ThemeProvider>,
      );
      expect(spy.mock.calls.length).toBeGreaterThan(callsBefore);
    });

    it("re-renders when the core count changes", () => {
      const spy = renderCountSpy();
      const view = renderHeatmap([12, 87]);
      const callsBefore = spy.mock.calls.length;
      view.rerender(
        <ThemeProvider>
          <CpuHeatmap perCorePct={[12, 87, 30]} />
        </ThemeProvider>,
      );
      expect(spy.mock.calls.length).toBeGreaterThan(callsBefore);
    });

    it("re-renders when a core goes from a known value to unknown (NaN)", () => {
      const spy = renderCountSpy();
      const view = renderHeatmap([12, 87]);
      const callsBefore = spy.mock.calls.length;
      view.rerender(
        <ThemeProvider>
          <CpuHeatmap perCorePct={[12, Number.NaN]} />
        </ThemeProvider>,
      );
      expect(spy.mock.calls.length).toBeGreaterThan(callsBefore);
    });

    it("re-renders when a core goes from unknown (NaN) back to a known value", () => {
      const spy = renderCountSpy();
      const view = renderHeatmap([12, Number.NaN]);
      const callsBefore = spy.mock.calls.length;
      view.rerender(
        <ThemeProvider>
          <CpuHeatmap perCorePct={[12, 87]} />
        </ThemeProvider>,
      );
      expect(spy.mock.calls.length).toBeGreaterThan(callsBefore);
    });

    it("does not re-render when the same unknown (NaN) reading repeats", () => {
      const spy = renderCountSpy();
      const view = renderHeatmap([12, Number.NaN]);
      const callsBefore = spy.mock.calls.length;
      view.rerender(
        <ThemeProvider>
          <CpuHeatmap perCorePct={[12, Number.NaN]} />
        </ThemeProvider>,
      );
      expect(spy.mock.calls.length).toBe(callsBefore);
    });

    it("re-renders when perCorePct itself goes from an array to null (unknown)", () => {
      const spy = renderCountSpy();
      const view = renderHeatmap([12, 87]);
      const callsBefore = spy.mock.calls.length;
      view.rerender(
        <ThemeProvider>
          <CpuHeatmap perCorePct={null} />
        </ThemeProvider>,
      );
      expect(spy.mock.calls.length).toBeGreaterThan(callsBefore);
    });
  });
});
