import { render, screen } from "@testing-library/react";
import type { ComponentProps } from "react";
import { describe, expect, it, vi } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { ThemeProvider } from "../../../design";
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
vi.mock("uplot", () => {
  class MockUPlot {
    static paths = { bars: () => () => {} };
    static pxRatio = 1;
    select = { left: 0, top: 0, width: 0, height: 0 };
    setData(): void {}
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
