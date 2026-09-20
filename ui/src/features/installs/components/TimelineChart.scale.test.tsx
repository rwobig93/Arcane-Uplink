import { render } from "@testing-library/react";
import type uPlotType from "uplot";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ThemeProvider } from "../../../design";
import type { InstallBucket } from "../lib/buckets";
import { TimelineChart } from "./TimelineChart";

/**
 * `TimelineChart.test.tsx` mocks `uplot` entirely, which is exactly why a
 * chart that resolved to a permanently unranged x scale (and so rendered
 * nothing) shipped green - a fully mocked `redraw()`/`setData()` can't
 * reproduce uPlot's own internal scale bookkeeping, only assert on the
 * props the component handed it. This file uses the real `uplot` package
 * (wrapped only to capture the constructed instance) so the regression is
 * actually observable: `redraw()` (no args) clobbering uPlot's pending x
 * scale before its microtask-deferred `_commit()` applies it - see the
 * `redraw` effect's comment in `TimelineChart.tsx` for the full mechanism.
 *
 * jsdom has no `<canvas>` 2D context or `Path2D` (`getContext('2d')`
 * returns `null` without the optional `canvas` npm package), so both are
 * polyfilled below with just enough surface for uPlot's draw pass to run
 * without throwing. Nothing here asserts on pixels - only on
 * `u.scales`/`u.series`, which uPlot computes before it makes any canvas
 * call.
 */

const instances = vi.hoisted(() => [] as unknown[]);

vi.mock("uplot", async () => {
  // `uplot` is an `export =` module, so `typeof import("uplot")` types as the
  // class itself rather than a namespace with a `.default` - the module
  // namespace `vi.importActual` resolves at runtime does carry a `.default`
  // (same interop the component's own `import uPlot from "uplot"` relies
  // on), so the return type is spelled out explicitly here to match it.
  const actual = await vi.importActual<{ default: typeof uPlotType }>("uplot");
  class CapturingUPlot extends actual.default {
    constructor(...args: ConstructorParameters<typeof actual.default>) {
      super(...args);
      instances.push(this);
    }
  }
  return { ...actual, default: CapturingUPlot };
});

class FakePath2D {
  moveTo(): void {}
  lineTo(): void {}
  rect(): void {}
  arc(): void {}
  arcTo(): void {}
  bezierCurveTo(): void {}
  quadraticCurveTo(): void {}
  closePath(): void {}
}

function fakeContext2d(): CanvasRenderingContext2D {
  return {
    save: () => {},
    restore: () => {},
    beginPath: () => {},
    closePath: () => {},
    clearRect: () => {},
    clip: () => {},
    fill: () => {},
    stroke: () => {},
    rect: () => {},
    moveTo: () => {},
    lineTo: () => {},
    rotate: () => {},
    translate: () => {},
    setLineDash: () => {},
    fillText: () => {},
    fillStyle: "",
    strokeStyle: "",
    lineWidth: 1,
    lineCap: "butt",
    lineJoin: "miter",
    font: "",
    textAlign: "left",
    textBaseline: "alphabetic",
    globalAlpha: 1,
  } as unknown as CanvasRenderingContext2D;
}

class FakeResizeObserver {
  observe(): void {}
  unobserve(): void {}
  disconnect(): void {}
}

let originalGetContext: typeof HTMLCanvasElement.prototype.getContext;

beforeEach(() => {
  vi.stubGlobal("ResizeObserver", FakeResizeObserver);
  vi.stubGlobal("Path2D", FakePath2D);
  originalGetContext = HTMLCanvasElement.prototype.getContext;
  HTMLCanvasElement.prototype.getContext = ((contextId: string) => {
    if (contextId === "2d") return fakeContext2d();
    return null;
  }) as unknown as typeof HTMLCanvasElement.prototype.getContext;
});

afterEach(() => {
  HTMLCanvasElement.prototype.getContext = originalGetContext;
  instances.length = 0;
  vi.unstubAllGlobals();
});

function bucket(overrides: Partial<InstallBucket> = {}): InstallBucket {
  return {
    start_unix_ms: Date.now(),
    installed: 0,
    updated: 0,
    uninstalled: 0,
    failed: 0,
    ...overrides,
  };
}

/** Flush uPlot's microtask-deferred `_commit()` past every effect run in the same React commit. */
async function flushCommit(): Promise<void> {
  await new Promise((resolve) => setTimeout(resolve, 0));
}

describe("TimelineChart real uPlot scale resolution", () => {
  it("resolves a real x scale and a data-driven y max, not uPlot's null..null / 0-100 fallback", async () => {
    const hourMs = 60 * 60 * 1000;
    const start = Date.now() - 6 * hourMs;
    const buckets = Array.from({ length: 7 }, (_, i) =>
      bucket({ start_unix_ms: start + i * hourMs, installed: i === 3 ? 5 : 0 }),
    );

    render(
      <ThemeProvider>
        <TimelineChart
          buckets={buckets}
          bucketSize="hour"
          reliabilityEvents={[]}
          showReliability={false}
          onSelectionChange={() => {}}
        />
      </ThemeProvider>,
    );

    await flushCommit();

    expect(instances).toHaveLength(1);
    const u = instances[0] as uPlotType;

    // The proven defect: `u.scales.x` stayed `{ min: null, max: null }`
    // permanently, which made uPlot derive the y range from bucket 0
    // alone (`closestIdx(null, ...)` => `i0 = i1 = 0`) and fall back to
    // its documented 0-100 range.
    expect(u.scales.x.min).not.toBeNull();
    expect(u.scales.x.max).not.toBeNull();
    expect(u.scales.x.min).toBeCloseTo(start / 1000, 6);
    expect(u.scales.x.max).toBeCloseTo((start + 6 * hourMs) / 1000, 6);

    expect(u.scales.y.max).not.toBe(100);
    expect(u.scales.y.max).toBeGreaterThan(0);
    expect(u.scales.y.max).toBeLessThan(100);
  });
});
