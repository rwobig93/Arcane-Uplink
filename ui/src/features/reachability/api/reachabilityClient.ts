import type { generated } from "../../../app/ipc/pillars";

type Command = generated.reachability.Command;
type Topic = generated.reachability.Topic;
type EventQuery = generated.query.EventQuery;
type HistoryQuery = generated.query.HistoryQuery;
type Target = generated.reachability.Target;
type ReachabilityEventKind = generated.reachability.ReachabilityEventKind;
type ReportFormat = generated.reachability.ReportFormat;

/**
 * Typed command/topic builders for the `reachability` pillar, kept separate
 * from the hooks that call them (`hooks/`) so the wire shape is defined once
 * and is trivially unit-testable. Mirrors
 * `ui/src/app/ipc/pillars/generated/reachability`. Reachability is agent-only
 * except `Capabilities` (per the plan's Corrections) - the fallback reports
 * `degraded` for every other command/topic below, which every hook surfaces
 * rather than hiding.
 */
export const reachabilityCommands = {
  targets: (): Command => ({ Read: "Targets" }),
  target: (targetId: string): Command => ({ Read: { Target: { target_id: targetId } } }),
  runs: (targetId: string, query: EventQuery): Command => ({
    Read: { Runs: { target_id: targetId, query } },
  }),
  latencyHistory: (targetId: string, query: HistoryQuery): Command => ({
    Read: { LatencyHistory: { target_id: targetId, query } },
  }),
  /** Rolling per-hop loss/latency stats over the analyzer's recent-runs window (item 2-11). */
  rollingHops: (targetId: string): Command => ({
    Read: { RollingHops: { target_id: targetId } },
  }),
  capabilities: (): Command => ({ Read: "Capabilities" }),
  events: (targetId: string | null, query: EventQuery): Command => ({
    Read: { Events: { target_id: targetId, query } },
  }),
  /**
   * A rendered report for one incident, named by the same
   * (target, kind, timestamp) triple the incident log keys its rows by. The
   * agent renders it from its own stored observations - the UI supplies the
   * incident's identity and the format, never its content.
   */
  incidentReport: (
    targetId: string,
    kind: ReachabilityEventKind,
    tsUnixMs: number,
    format: ReportFormat,
  ): Command => ({
    Read: { IncidentReport: { target_id: targetId, kind, ts_unix_ms: tsUnixMs, format } },
  }),
  upsertTarget: (target: Target): Command => ({ Configure: { UpsertTarget: target } }),
  removeTarget: (targetId: string): Command => ({
    Configure: { RemoveTarget: { target_id: targetId } },
  }),
  runNow: (targetId: string): Command => ({ Configure: { RunNow: { target_id: targetId } } }),
};

export const reachabilityTopics = {
  runs: (targetId: string | null): Topic => ({ Runs: { target_id: targetId } }),
  events: (): Topic => "Events",
};

type Response = generated.reachability.Response;
type ResponseKey =
  | "Targets"
  | "Target"
  | "Runs"
  | "LatencyHistory"
  | "RollingHops"
  | "Capabilities"
  | "Events"
  | "IncidentReport";

/**
 * Narrows a `reachability` pillar `Response` (which includes the bare string
 * `"Ack"`) down to one tagged variant's payload, or `null` when the reply is
 * absent/a different variant - used by every read hook so `usePillarQuery`
 * results stay `Data | null` (never a stale/mismatched variant).
 */
export function pickResponse<V>(data: Response | null, key: ResponseKey): V | null {
  if (!data || typeof data !== "object" || !(key in data)) return null;
  return (data as Record<ResponseKey, V>)[key];
}
