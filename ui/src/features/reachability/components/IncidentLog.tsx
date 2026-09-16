import type { ReactNode } from "react";

import { Badge, EmptyState, Panel, type BadgeTone } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { eventKindOf } from "../lib/incidentEvents";

type ReachabilityEventRecord = generated.reachability.ReachabilityEventRecord;
type ReachabilityEventKind = generated.reachability.ReachabilityEventKind;

export interface IncidentLogProps {
  records: ReachabilityEventRecord[];
  loading: boolean;
  degradedReason: string | null;
  /**
   * Extension point for item 5-2 (export incident report action): render
   * extra actions for a given record's row here.
   */
  rowActions?: (record: ReachabilityEventRecord) => ReactNode;
}

const KIND_TONE: Record<ReachabilityEventKind, BadgeTone> = {
  EndpointDown: "danger",
  EndpointRecovered: "success",
  HighLatency: "warning",
  PacketLoss: "warning",
  PathChanged: "info",
  HopFailure: "danger",
  HopsSilentDestinationReachable: "info",
};

function timestampOf(event: generated.reachability.ReachabilityEvent): number {
  return (Object.values(event)[0] as { ts_unix_ms: number }).ts_unix_ms;
}

/**
 * Incident log (plan step 10, Corrections): every entry's text is the
 * server-built `summary` from `ReachabilityEventRecord` - this component
 * never formats incident text itself, since alert text consistency with
 * item 3-5's alerts center depends on both features rendering the same
 * server-provided string.
 */
export function IncidentLog({ records, loading, degradedReason, rowActions }: IncidentLogProps) {
  if (degradedReason) {
    return (
      <Panel title="Incident log">
        <EmptyState title="Incident log requires the agent" description={degradedReason} />
      </Panel>
    );
  }

  if (!loading && records.length === 0) {
    return (
      <Panel title="Incident log">
        <EmptyState title="No incidents recorded" />
      </Panel>
    );
  }

  return (
    <Panel title="Incident log">
      <ul className="au-reachability__incident-log" role="list">
        {records.map((record) => {
          const kind = eventKindOf(record.event) as ReachabilityEventKind;
          const ts = timestampOf(record.event);
          return (
            <li key={`${kind}:${ts}:${record.summary}`} className="au-reachability__incident-row">
              <Badge tone={KIND_TONE[kind]}>{kind}</Badge>
              <time dateTime={new Date(ts).toISOString()}>{new Date(ts).toLocaleString()}</time>
              <span className="au-reachability__incident-summary">{record.summary}</span>
              {rowActions && (
                <span className="au-reachability__incident-actions">{rowActions(record)}</span>
              )}
            </li>
          );
        })}
      </ul>
    </Panel>
  );
}
