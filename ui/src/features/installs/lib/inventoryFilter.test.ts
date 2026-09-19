import { describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { EMPTY_INVENTORY_FILTERS, filterInventory, type InventoryFilters } from "./inventoryFilter";

type PackageRecord = generated.installs.PackageRecord;

function record(overrides: Partial<PackageRecord> = {}): PackageRecord {
  return {
    key: overrides.name ?? "pkg",
    name: "Widget",
    version: "1.0.0",
    publisher: "Acme",
    source: "Dpkg",
    attributions: [],
    scope: "System",
    install_location: null,
    installed_at_unix_ms: null,
    managed: true,
    hidden: false,
    app_identity_id: null,
    extra: {},
    size_bytes: null,
    last_updated_unix_ms: null,
    ...overrides,
  };
}

function filters(overrides: Partial<InventoryFilters> = {}): InventoryFilters {
  return { ...EMPTY_INVENTORY_FILTERS, ...overrides };
}

describe("filterInventory", () => {
  const records = [
    record({ key: "a", name: "Alpha Editor", publisher: "Acme", source: "Winget" }),
    record({ key: "b", name: "Beta Tool", publisher: "Contoso", source: "Dpkg" }),
    record({ key: "c", name: "Gamma Suite", publisher: "Acme", source: "Flatpak" }),
  ];

  it("returns every record for empty filters", () => {
    expect(filterInventory(records, filters())).toHaveLength(3);
  });

  it("filters by case-insensitive text search across name/publisher/version", () => {
    expect(filterInventory(records, filters({ search: "acme" }))).toHaveLength(2);
    expect(filterInventory(records, filters({ search: "beta" }))).toEqual([records[1]]);
  });

  it("filters by a single selected source", () => {
    expect(filterInventory(records, filters({ sources: ["Flatpak"] }))).toEqual([records[2]]);
  });

  it("filters by multiple selected sources (union)", () => {
    const result = filterInventory(records, filters({ sources: ["Winget", "Flatpak"] }));
    expect(result).toEqual([records[0], records[2]]);
  });

  it("combines search and source filters", () => {
    const result = filterInventory(records, filters({ search: "acme", sources: ["Flatpak"] }));
    expect(result).toEqual([records[2]]);
  });

  describe("date range", () => {
    const dated = [
      record({ key: "old", name: "Old", installed_at_unix_ms: 1_000 }),
      record({ key: "mid", name: "Mid", installed_at_unix_ms: 5_000 }),
      record({ key: "new", name: "New", installed_at_unix_ms: 9_000 }),
      record({ key: "unknown-date", name: "Unknown date", installed_at_unix_ms: null }),
    ];

    it("includes everything (including unknown dates) when no bound is set", () => {
      expect(filterInventory(dated, filters())).toHaveLength(4);
    });

    it("excludes records before the start bound", () => {
      const result = filterInventory(dated, filters({ dateRange: { start: 4_000, end: null } }));
      expect(result.map((r) => r.key)).toEqual(["mid", "new"]);
    });

    it("excludes records after the end bound", () => {
      const result = filterInventory(dated, filters({ dateRange: { start: null, end: 6_000 } }));
      expect(result.map((r) => r.key)).toEqual(["old", "mid"]);
    });

    it("excludes records with an unknown install date once any bound is set", () => {
      const result = filterInventory(dated, filters({ dateRange: { start: 0, end: 10_000 } }));
      expect(result.map((r) => r.key)).not.toContain("unknown-date");
    });
  });
});
