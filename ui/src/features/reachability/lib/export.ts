import type { generated } from "../../../app/ipc/pillars";
import { ExportTable } from "../../../design";
import { eventKindOf } from "./incidentEvents";

type ReachabilityEventRecord = generated.reachability.ReachabilityEventRecord;
type SeriesPoint = generated.query.SeriesPoint;
type TargetStatus = generated.reachability.TargetStatus;

function protocolOf(target: generated.reachability.Target): string {
  if (target.protocol === "Icmp") return "Icmp";
  return "Tcp" in target.protocol
    ? `Tcp/${target.protocol.Tcp.port}`
    : `Udp/${target.protocol.Udp.port}`;
}

function checkKindOf(check: generated.reachability.ServiceCheck | null): string | null {
  return check === null ? null : Object.keys(check.kind)[0];
}

/** Configured targets, including any item 5-2 service check. */
export function targetsTable(statuses: TargetStatus[]): ExportTable {
  return ExportTable.fromRows(
    ["id", "name", "host", "protocol", "family", "enabled", "check_kind", "conditions"],
    statuses,
    ({ target }) => [
      target.id,
      target.name,
      target.host,
      protocolOf(target),
      target.family,
      target.enabled,
      checkKindOf(target.check),
      target.check === null ? null : target.check.conditions.join("; "),
    ],
  );
}

function timestampOf(event: generated.reachability.ReachabilityEvent): number {
  return (Object.values(event)[0] as { ts_unix_ms: number }).ts_unix_ms;
}

/**
 * Event table export. The text is the server-built `summary` verbatim - the
 * UI never formats incident text itself (item 3-4), so an exported report
 * and the alerts centre always read the same.
 */
export function incidentsTable(records: ReachabilityEventRecord[]): ExportTable {
  return ExportTable.fromRows(["kind", "ts_unix_ms", "timestamp", "summary"], records, (record) => [
    eventKindOf(record.event),
    timestampOf(record.event),
    new Date(timestampOf(record.event)).toISOString(),
    record.summary,
  ]);
}

export interface NamedSeries {
  label: string;
  points: SeriesPoint[];
}

/**
 * Time-series export: several series merged on their timestamp, one column
 * each. A series with no sample at a timestamp exports an empty cell, never
 * a zero - a missing sample is unknown, not "no latency".
 */
export function timeSeriesTable(series: NamedSeries[]): ExportTable {
  const byTimestamp = new Map<number, Map<string, number>>();
  for (const { label, points } of series) {
    for (const point of points) {
      const row = byTimestamp.get(point.ts_unix_ms) ?? new Map<string, number>();
      row.set(label, point.value);
      byTimestamp.set(point.ts_unix_ms, row);
    }
  }
  const timestamps = [...byTimestamp.keys()].sort((a, b) => a - b);
  return new ExportTable(
    ["ts_unix_ms", "timestamp", ...series.map((s) => s.label)],
    timestamps.map((ts) => [
      ts,
      new Date(ts).toISOString(),
      ...series.map((s) => byTimestamp.get(ts)?.get(s.label) ?? null),
    ]),
  );
}

// The single-incident report download that used to live here (item 5-2's
// stop-gap, which exported the raw Read-tier record as JSON because no report
// command existed) is now `lib/incidentReport.ts`, backed by the agent's
// `ReadCommand::IncidentReport`.
