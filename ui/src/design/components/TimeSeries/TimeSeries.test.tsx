import { render } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { ThemeProvider } from "../../theme/ThemeProvider";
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

vi.mock("uplot", () => {
  class MockUPlot {
    static paths = { bars: () => () => {} };
    static pxRatio = 1;
    constructor() {}
    setData(): void {}
    setSize(size: { width: number; height: number }): void {
      setSizeCalls.push(size);
    }
    destroy(): void {}
  }
  return { default: MockUPlot };
});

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
});
