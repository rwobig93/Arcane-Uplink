import { describe, expect, it } from "vitest";

import { KNOWN_SOURCE_KINDS, sourceKey, sourceLabel } from "./sourceLabels";

describe("sourceLabel", () => {
  it.each(KNOWN_SOURCE_KINDS)("returns a non-empty label for %s", (source) => {
    expect(sourceLabel(source)).toEqual(expect.any(String));
    expect(sourceLabel(source).length).toBeGreaterThan(0);
  });

  it("labels every known variant distinctly", () => {
    const labels = new Set(KNOWN_SOURCE_KINDS.map(sourceLabel));
    expect(labels.size).toBe(KNOWN_SOURCE_KINDS.length);
  });

  it("returns the inner string for the Other variant", () => {
    expect(sourceLabel({ Other: "custom-source" })).toBe("custom-source");
  });
});

describe("sourceKey", () => {
  it("returns the bare string for named variants", () => {
    expect(sourceKey("Flatpak")).toBe("Flatpak");
  });

  it("namespaces the Other variant by its inner value", () => {
    expect(sourceKey({ Other: "custom-source" })).toBe("Other:custom-source");
  });

  it("distinguishes different Other values", () => {
    expect(sourceKey({ Other: "a" })).not.toBe(sourceKey({ Other: "b" }));
  });
});
