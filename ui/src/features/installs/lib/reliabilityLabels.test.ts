import { describe, expect, it } from "vitest";

import { reliabilityKindLabel } from "./reliabilityLabels";

describe("reliabilityKindLabel", () => {
  it.each(["Crash", "Hang", "InstallFailure"] as const)(
    "returns a non-empty label for %s",
    (kind) => {
      expect(reliabilityKindLabel(kind).length).toBeGreaterThan(0);
    },
  );

  it("gives each kind a distinct label", () => {
    const labels = new Set(
      (["Crash", "Hang", "InstallFailure"] as const).map(reliabilityKindLabel),
    );
    expect(labels.size).toBe(3);
  });
});
