import { describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { ExportTable } from "../../../design";
import { timelineExportTable } from "./timelineExport";

type InstallEvent = generated.installs.InstallEvent;
type PackageRecord = generated.installs.PackageRecord;

function pkg(overrides: Partial<PackageRecord> = {}): PackageRecord {
  return {
    key: "pkg",
    name: "Widget",
    version: "2.0.0",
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

function event(overrides: Partial<InstallEvent> = {}): InstallEvent {
  return {
    package: pkg(),
    kind: "Installed",
    ts_unix_ms: 1_700_000_000_000,
    precision: "Exact",
    detected_by: "Dpkg",
    ...overrides,
  };
}

describe("timeline export", () => {
  const events = [
    event({ kind: "Installed" }),
    event({
      kind: { Updated: { from_version: "1.0.0" } },
      package: pkg({ version: "2.0.0" }),
      precision: "ApproximateAtStartup",
    }),
  ];

  it("carries every visible event into export rows", () => {
    const table = timelineExportTable(events);
    expect(table.rows).toHaveLength(2);
    expect(table.rows[1][2]).toBe("1.0.0"); // from version
    expect(table.rows[1][3]).toBe("2.0.0"); // to version
    // A non-Updated event has no version diff: unknown, never "0" or "".
    expect(table.rows[0][2]).toBeNull();
    expect(table.rows[0][3]).toBeNull();
  });

  it("round-trips through CSV: same row count and matching fields", () => {
    const table = timelineExportTable(events);
    const [header, ...body] = ExportTable.parseCsv(table.toCsv());
    expect(header).toEqual([
      "Package",
      "Change",
      "From version",
      "To version",
      "Timestamp (unix ms)",
      "Timestamp precision",
      "Detected by",
    ]);
    expect(body).toHaveLength(table.rows.length);
    expect(body[1][1]).toBe("Updated");
    expect(body[1][2]).toBe("1.0.0");
    // No diff for the Installed event: empty cells, not "0".
    expect(body[0][2]).toBe("");
    expect(body[0][3]).toBe("");
  });

  it("round-trips through JSON: same row count and matching fields", () => {
    const table = timelineExportTable(events);
    const parsed = JSON.parse(table.toJson()) as { "From version": string | null }[];
    expect(parsed).toHaveLength(table.rows.length);
    expect(parsed[0]["From version"]).toBeNull();
    expect(parsed[1]["From version"]).toBe("1.0.0");
  });

  it("guards a package name that looks like a spreadsheet formula", () => {
    const table = timelineExportTable([event({ package: pkg({ name: "-2+3+cmd" }) })]);
    const [, row] = ExportTable.parseCsv(table.toCsv());
    expect(row[0]).toBe("'-2+3+cmd");
  });
});
