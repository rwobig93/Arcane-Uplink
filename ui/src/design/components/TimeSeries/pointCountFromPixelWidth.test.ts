import { describe, expect, it } from "vitest";

import { pointCountFromPixelWidth } from "./pointCountFromPixelWidth";

describe("pointCountFromPixelWidth", () => {
  it("divides pixel width by the minimum px-per-point (default 2)", () => {
    expect(pointCountFromPixelWidth(600)).toBe(300);
  });

  it("respects a custom minPxPerPoint", () => {
    expect(pointCountFromPixelWidth(600, { minPxPerPoint: 3 })).toBe(200);
  });

  it("floors the result at minPoints (default 2)", () => {
    expect(pointCountFromPixelWidth(1)).toBe(2);
    expect(pointCountFromPixelWidth(0)).toBe(2);
  });

  it("respects a custom minPoints floor", () => {
    expect(pointCountFromPixelWidth(1, { minPoints: 10 })).toBe(10);
  });

  it("caps the result at maxPoints", () => {
    expect(pointCountFromPixelWidth(10_000, { maxPoints: 500 })).toBe(500);
  });

  it("returns minPoints for a non-positive or non-finite width (not yet laid out)", () => {
    expect(pointCountFromPixelWidth(0)).toBe(2);
    expect(pointCountFromPixelWidth(-50)).toBe(2);
    expect(pointCountFromPixelWidth(Number.NaN)).toBe(2);
  });

  it("matches the spike's worst-case sizing when inverted (3600 points into a 300px sparkline is far too dense)", () => {
    // The spike's ChartsGrid deliberately over-retained 3600 points for a ~300px chart;
    // the helper should recommend a much smaller, visually-resolvable count for that width.
    const recommended = pointCountFromPixelWidth(300);
    expect(recommended).toBeLessThan(3600);
    expect(recommended).toBe(150);
  });
});
