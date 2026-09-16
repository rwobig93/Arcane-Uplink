import { describe, expect, it } from "vitest";

import { precisionDisplay } from "./precision";

describe("precisionDisplay", () => {
  it("marks Exact as not muted", () => {
    expect(precisionDisplay("Exact").muted).toBe(false);
  });

  it("marks Detected as not muted", () => {
    expect(precisionDisplay("Detected").muted).toBe(false);
  });

  it("marks ApproximateAtStartup as muted with an explanatory label", () => {
    const display = precisionDisplay("ApproximateAtStartup");
    expect(display.muted).toBe(true);
    expect(display.label.toLowerCase()).toContain("startup");
    expect(display.label.toLowerCase()).toContain("unknown");
  });

  it("gives each precision a distinct label", () => {
    const labels = new Set(
      (["Exact", "Detected", "ApproximateAtStartup"] as const).map(
        (p) => precisionDisplay(p).label,
      ),
    );
    expect(labels.size).toBe(3);
  });
});
