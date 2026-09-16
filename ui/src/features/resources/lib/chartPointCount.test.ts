import { describe, expect, it } from "vitest";

import { pointCountForChart } from "./chartPointCount";
import { maxPointsForRange } from "./timeRanges";

describe("pointCountForChart", () => {
  it("floors at the design system's minPoints for a zero or unmeasured width", () => {
    expect(pointCountForChart(0, "1h")).toBe(2);
    expect(pointCountForChart(-100, "1h")).toBe(2);
  });

  it("returns one point per 2px at typical widths, below the range's cap", () => {
    expect(pointCountForChart(600, "1y")).toBe(300);
    expect(pointCountForChart(601, "1y")).toBe(300);
  });

  it("caps a very wide chart at the range's rollup ceiling instead of the raw pixel count", () => {
    // 5 minutes of 1s samples can never be more than 300 points, no matter
    // how wide the chart renders.
    expect(maxPointsForRange("5m")).toBe(300);
    expect(pointCountForChart(100_000, "5m")).toBe(300);
  });

  it("changes the cap purely based on the selected range, same width", () => {
    const width = 100_000;
    expect(pointCountForChart(width, "5m")).toBe(maxPointsForRange("5m"));
    expect(pointCountForChart(width, "1h")).toBe(maxPointsForRange("1h"));
    expect(pointCountForChart(width, "1y")).toBe(maxPointsForRange("1y"));
    expect(pointCountForChart(width, "5m")).toBeLessThan(pointCountForChart(width, "1h"));
    expect(pointCountForChart(width, "1h")).toBeLessThan(pointCountForChart(width, "1y"));
  });
});
