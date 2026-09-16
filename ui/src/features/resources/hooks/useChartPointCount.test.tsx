import { act, render } from "@testing-library/react";
import { useEffect } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { useChartPointCount, type UseChartPointCountResult } from "./useChartPointCount";
import type { HistoryRangeId } from "../lib/timeRanges";

/**
 * jsdom does not compute real layout (`getBoundingClientRect`/`clientWidth`
 * always report 0), so `ResizeObserver`'s width reporting is exercised via
 * a fake implementation that captures its callback and lets the test invoke
 * it directly with a synthetic `contentRect`, per the existing pattern for
 * the design system's own `ResizeObserver` usage in `TimeSeries`.
 */
class FakeResizeObserver {
  static instances: FakeResizeObserver[] = [];
  callback: ResizeObserverCallback;

  constructor(callback: ResizeObserverCallback) {
    this.callback = callback;
    FakeResizeObserver.instances.push(this);
  }

  observe(): void {}
  unobserve(): void {}
  disconnect(): void {}

  fire(width: number): void {
    this.callback(
      [{ contentRect: { width } } as ResizeObserverEntry],
      this as unknown as ResizeObserver,
    );
  }
}

function Harness({
  rangeId,
  onResult,
}: {
  rangeId: HistoryRangeId;
  onResult: (result: UseChartPointCountResult) => void;
}) {
  const { containerRef, width, pointCount } = useChartPointCount(rangeId);
  useEffect(() => {
    onResult({ containerRef, width, pointCount });
  });
  return <div ref={containerRef} />;
}

describe("useChartPointCount", () => {
  afterEach(() => {
    FakeResizeObserver.instances = [];
    vi.unstubAllGlobals();
  });

  it("recomputes the point count when the container resizes", () => {
    vi.stubGlobal("ResizeObserver", FakeResizeObserver);
    let latest: UseChartPointCountResult | undefined;
    render(<Harness rangeId="1h" onResult={(r) => (latest = r)} />);

    expect(latest?.width).toBe(0);
    expect(latest?.pointCount).toBe(2); // minPoints floor at width 0

    act(() => FakeResizeObserver.instances[0]?.fire(600));
    expect(latest?.width).toBe(600);
    expect(latest?.pointCount).toBe(300);

    act(() => FakeResizeObserver.instances[0]?.fire(1200));
    expect(latest?.width).toBe(1200);
    expect(latest?.pointCount).toBe(600);
  });

  it("recomputes the point count when the selected range changes, same width", () => {
    vi.stubGlobal("ResizeObserver", FakeResizeObserver);
    let latest: UseChartPointCountResult | undefined;
    const { rerender } = render(<Harness rangeId="1h" onResult={(r) => (latest = r)} />);
    act(() => FakeResizeObserver.instances[0]?.fire(100_000));
    expect(latest?.pointCount).toBe(3600); // 1h's raw-tier ceiling

    rerender(<Harness rangeId="5m" onResult={(r) => (latest = r)} />);
    expect(latest?.pointCount).toBe(300); // 5m's raw-tier ceiling, same width
  });
});
