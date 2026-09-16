import type { generated } from "../../../app/ipc/pillars";

type HopRef = generated.reachability.HopRef;
type PillarEvent = generated.reachability.Event;
type ReachabilityEvent = generated.reachability.ReachabilityEvent;
type ReachabilityEventRecord = generated.reachability.ReachabilityEventRecord;

/**
 * The summarised incident carried by a live `Events` topic message, or
 * `null` for the legacy summary-less `Reachability` payload (still decodable
 * on the wire, no longer emitted). A `null` return means the caller must
 * refetch history for the server-built summary rather than render an
 * un-summarised event - per the plan's "server-built summary only" rule.
 */
export function liveIncidentRecord(event: PillarEvent): ReachabilityEventRecord | null {
  return "Incident" in event ? event.Incident : null;
}

/** Payload-free discriminant, mirroring `ReachabilityEventKind`. */
export function eventKindOf(event: ReachabilityEvent): string {
  return Object.keys(event)[0];
}

function targetIdOf(event: ReachabilityEvent): string {
  const payload = Object.values(event)[0] as { target_id: string };
  return payload.target_id;
}

function timestampOf(event: ReachabilityEvent): number {
  const payload = Object.values(event)[0] as { ts_unix_ms: number };
  return payload.ts_unix_ms;
}

/**
 * Stable identity for a `ReachabilityEventRecord` used to dedupe the
 * incident log's history load (`ReadCommand::Events`) against the live
 * `Events` topic (plan Corrections: "appends live `Events` topic entries
 * without duplicates (dedupe by event id/time)") - events carry no server
 * id, so the key is the discriminant + target + timestamp, which is unique
 * per emitted event in practice (the engine emits at most one event of a
 * given kind per target per millisecond).
 */
export function eventRecordKey(record: ReachabilityEventRecord): string {
  return `${eventKindOf(record.event)}:${targetIdOf(record.event)}:${timestampOf(record.event)}`;
}

/**
 * Merges live-appended records into a history list, newest first, without
 * duplicates - used by `useIncidentLog`.
 */
export function mergeEventRecords(
  history: ReachabilityEventRecord[],
  live: ReachabilityEventRecord[],
): ReachabilityEventRecord[] {
  const seen = new Set(history.map(eventRecordKey));
  const merged = [...history];
  for (const record of live) {
    const key = eventRecordKey(record);
    if (seen.has(key)) continue;
    seen.add(key);
    merged.push(record);
  }
  return merged.sort((a, b) => timestampOf(b.event) - timestampOf(a.event));
}

/**
 * The hop a `ReachabilityEvent` blames, when it names one - used to
 * highlight the failing hop in the hop table/path graph.
 */
export function blamedHopOf(event: ReachabilityEvent): HopRef | null {
  if ("EndpointDown" in event) return event.EndpointDown.blamed_hop;
  if ("PacketLoss" in event) return event.PacketLoss.from_hop;
  if ("HopFailure" in event) return event.HopFailure.hop;
  return null;
}

/**
 * Most recent hop blamed for a target across a set of records (newest
 * first), or `null` when nothing names a hop - drives the blamed-hop
 * highlight in the hop table/path graph without inventing a new algorithm
 * (the engine already decided which hop to blame; this only picks the
 * latest one for display).
 */
export function latestBlamedHop(
  records: ReachabilityEventRecord[],
  targetId: string,
): HopRef | null {
  for (const record of records) {
    if (targetIdOf(record.event) !== targetId) continue;
    const hop = blamedHopOf(record.event);
    if (hop) return hop;
  }
  return null;
}

/**
 * The most recent `PathChanged` event for a target, or `null` - the engine
 * supplies both `baseline` and `observed` hop-address arrays at the moment
 * of the change, which the path graph renders directly (plan caveat: do not
 * invent a client-side baseline algorithm).
 */
export function latestPathChange(
  records: ReachabilityEventRecord[],
  targetId: string,
): Extract<ReachabilityEvent, { PathChanged: unknown }>["PathChanged"] | null {
  for (const record of records) {
    if (targetIdOf(record.event) !== targetId) continue;
    if ("PathChanged" in record.event) return record.event.PathChanged;
  }
  return null;
}
