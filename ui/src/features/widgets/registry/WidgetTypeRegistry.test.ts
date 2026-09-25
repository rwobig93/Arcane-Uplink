import { describe, expect, it } from "vitest";

import type { WidgetTypeDefinition } from "./types";
import { WidgetTypeRegistry, widgetTypes } from "./index";

function definition(kind: string, order: number, label = kind): WidgetTypeDefinition {
  return {
    kind,
    label,
    description: "",
    defaultSize: { width: 100, height: 50 },
    minSize: { width: 100, height: 50 },
    defaultSettings: null,
    order,
    Body: () => null,
  };
}

describe("WidgetTypeRegistry", () => {
  it("discovers the bundled types from bodies/ without manual registration", () => {
    expect(widgetTypes.get("full")?.label).toBe("Full strip");
    expect(widgetTypes.get("compact-horizontal")?.label).toBe("Compact (horizontal)");
    expect(widgetTypes.get("compact-vertical")?.label).toBe("Compact (vertical)");
  });

  it("declares a minSize for every bundled type, wide enough on the full strip for a two-drive machine", () => {
    for (const kind of ["full", "compact-horizontal", "compact-vertical"]) {
      const type = widgetTypes.get(kind);
      expect(type?.minSize.width).toBeGreaterThan(0);
      expect(type?.minSize.height).toBeGreaterThan(0);
    }
    // 8 static tiles (FULL_DEFAULT_TILE_IDS) plus one per drive - two drives
    // is a realistic maximum - at the full tile's 88px min-width (17-7) in a
    // 4px-gap row (see the derivation comment in bodies/full/index.ts).
    const tileCount = 10;
    const tileMinWidth = 88;
    const gap = 4;
    const tilesWidth = tileCount * tileMinWidth + (tileCount - 1) * gap;
    expect(widgetTypes.get("full")?.minSize.width).toBeGreaterThanOrEqual(tilesWidth);
  });

  it("sorts by order, then label", () => {
    const registry = new WidgetTypeRegistry([
      definition("b", 2),
      definition("z", 1, "Zeta"),
      definition("a", 1, "Alpha"),
    ]);
    expect(registry.list().map((t) => t.kind)).toEqual(["a", "z", "b"]);
  });

  it("returns undefined for unknown kinds", () => {
    expect(new WidgetTypeRegistry([]).get("missing")).toBeUndefined();
  });

  it("refuses kinds the Rust side would reject and duplicates", () => {
    expect(() => new WidgetTypeRegistry([definition("Bad Kind", 0)])).toThrow();
    expect(() => new WidgetTypeRegistry([definition("a", 0), definition("a", 1)])).toThrow();
  });
});
