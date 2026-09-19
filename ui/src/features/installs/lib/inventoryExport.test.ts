import { describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { ExportTable } from "../../../design";
import { inventoryExportTable } from "./inventoryExport";

type PackageRecord = generated.installs.PackageRecord;

function record(overrides: Partial<PackageRecord> = {}): PackageRecord {
  return {
    key: "pkg",
    name: "Widget, Deluxe",
    version: "1.0.0",
    publisher: 'Acme "Inc"',
    source: "Flatpak",
    attributions: [],
    scope: "System",
    install_location: null,
    installed_at_unix_ms: 1_700_000_000_000,
    managed: true,
    hidden: false,
    app_identity_id: null,
    extra: {},
    size_bytes: 2048,
    last_updated_unix_ms: null,
    ...overrides,
  };
}

describe("inventory export", () => {
  const records = [record({ key: "a" }), record({ key: "b", source: "Winget", size_bytes: null })];

  it("carries every filtered record into export rows", () => {
    const table = inventoryExportTable(records);
    expect(table.rows).toHaveLength(2);
    expect(table.rows[0][6]).toBe(true); // approximate size (Flatpak)
    expect(table.rows[1][5]).toBeNull(); // size_bytes: unknown, never 0
  });

  it("round-trips through CSV: same row count and matching fields", () => {
    const table = inventoryExportTable(records);
    const [header, ...body] = ExportTable.parseCsv(table.toCsv());

    expect(header).toEqual([
      "Name",
      "Version",
      "Publisher",
      "Source",
      "Installed at (unix ms)",
      "Size (bytes)",
      "Approximate size",
    ]);
    expect(body).toHaveLength(table.rows.length);
    expect(body[0][0]).toBe(records[0].name);
    expect(body[0][6]).toBe("true");
    // Unknown size exports as an empty cell, never "0".
    expect(body[1][5]).toBe("");
  });

  it("round-trips through JSON: same row count and matching fields, unknown size as null", () => {
    const table = inventoryExportTable(records);
    const parsed = JSON.parse(table.toJson()) as { "Size (bytes)": number | null }[];
    expect(parsed).toHaveLength(records.length);
    expect(parsed[0]["Size (bytes)"]).toBe(2048);
    expect(parsed[1]["Size (bytes)"]).toBeNull();
  });

  it("guards a publisher/name value that looks like a spreadsheet formula", () => {
    const table = inventoryExportTable([record({ name: "=cmd|' /c calc'!A0" })]);
    const [, row] = ExportTable.parseCsv(table.toCsv());
    expect(row[0]).toBe("'=cmd|' /c calc'!A0");
  });
});
