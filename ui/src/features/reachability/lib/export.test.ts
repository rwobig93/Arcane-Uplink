import { describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { ExportTable } from "../../../design";
import { incidentsTable, targetsTable, timeSeriesTable } from "./export";
import { emptyTargetForm, targetFormToTarget } from "./targetForm";

type ReachabilityEventRecord = generated.reachability.ReachabilityEventRecord;
type TargetStatus = generated.reachability.TargetStatus;

function target(overrides: Partial<generated.reachability.Target> = {}) {
  return {
    ...targetFormToTarget({ ...emptyTargetForm(), name: "Example", host: "example.com" }),
    id: "t-1",
    ...overrides,
  };
}

function status(overrides: Partial<generated.reachability.Target> = {}): TargetStatus {
  return { target: target(overrides) } as TargetStatus;
}

function record(kind: string, ts: number, summary: string): ReachabilityEventRecord {
  return {
    event: { [kind]: { target_id: "t-1", ts_unix_ms: ts } },
    summary,
  } as unknown as ReachabilityEventRecord;
}

// Generic CSV/JSON dialect rules (quoting, CRLF, unknown-as-empty/null,
// determinism, formula-injection guard) are covered once by
// `ui/src/design/components/ExportButtons/csvExport.test.ts`; this file only
// covers the domain-specific row-shaping below.

describe("export round-trip", () => {
  it("round-trips an event table through CSV and JSON", () => {
    const records = [
      record("EndpointDown", 1_700_000_000_000, "loss begins at hop 3 (AS64500, Example)"),
      record("EndpointRecovered", 1_700_000_060_000, "recovered, summary with, a comma"),
    ];
    const table = incidentsTable(records);

    const parsed = ExportTable.parseCsv(table.toCsv());
    expect(parsed).toHaveLength(records.length + 1);
    expect(parsed[0]).toEqual(["kind", "ts_unix_ms", "timestamp", "summary"]);
    expect(parsed[1][0]).toBe("EndpointDown");
    expect(parsed[1][3]).toBe(records[0].summary);
    expect(parsed[2][3]).toBe(records[1].summary);

    const json = JSON.parse(table.toJson()) as { kind: string; summary: string }[];
    expect(json).toHaveLength(records.length);
    expect(json.map((row) => row.summary)).toEqual(records.map((r) => r.summary));
  });

  it("round-trips a time-series table, keeping missing samples empty", () => {
    const table = timeSeriesTable([
      {
        label: "rtt_ms",
        points: [
          { ts_unix_ms: 1_000, value: 12.5 },
          { ts_unix_ms: 2_000, value: 13 },
        ],
      },
      { label: "loss_pct", points: [{ ts_unix_ms: 2_000, value: 50 }] },
    ]);

    const parsed = ExportTable.parseCsv(table.toCsv());
    expect(parsed).toHaveLength(3);
    expect(parsed[0]).toEqual(["ts_unix_ms", "timestamp", "rtt_ms", "loss_pct"]);
    // 1000 has no loss sample: empty, not "0".
    expect(parsed[1]).toEqual(["1000", "1970-01-01T00:00:01.000Z", "12.5", ""]);
    expect(parsed[2]).toEqual(["2000", "1970-01-01T00:00:02.000Z", "13", "50"]);

    const json = JSON.parse(table.toJson()) as { rtt_ms: number; loss_pct: number | null }[];
    expect(json[0].loss_pct).toBeNull();
    expect(json[1].loss_pct).toBe(50);
  });

  it("round-trips the targets table, including the service check", () => {
    const withCheck = status({
      check: {
        kind: { Http: { url: "https://example.com/health", method: "Get" } },
        conditions: ["[STATUS] == 200", "[RESPONSE_TIME] < 500ms"],
        allow_private_networks: false,
        allow_plaintext_http: false,
        url_set: false,
      },
    });
    const table = targetsTable([status(), withCheck]);
    const parsed = ExportTable.parseCsv(table.toCsv());

    expect(parsed[0]).toEqual([
      "id",
      "name",
      "host",
      "protocol",
      "family",
      "enabled",
      "check_kind",
      "conditions",
    ]);
    // A probe-only target has no check: empty cells, not "None".
    expect(parsed[1][6]).toBe("");
    expect(parsed[1][7]).toBe("");
    expect(parsed[2][6]).toBe("Http");
    expect(parsed[2][7]).toBe("[STATUS] == 200; [RESPONSE_TIME] < 500ms");

    const json = JSON.parse(table.toJson()) as { check_kind: string | null }[];
    expect(json[0].check_kind).toBeNull();
    expect(json[1].check_kind).toBe("Http");
  });
});

// The single-incident report download moved to `lib/incidentReport.ts` when
// item 5-4 step 6 replaced the JSON stop-gap with the agent-rendered report
// command; it is covered by `incidentReport.test.ts`.
