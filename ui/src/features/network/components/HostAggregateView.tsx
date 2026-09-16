import { useMemo, useState } from "react";

import { createDataTableColumnHelper, DataTable, Panel } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { aggregateFlowsByHost, type HostAggregate } from "../lib/aggregateByHost";
import type { NetworkDataAvailability } from "../lib/degradedLabels";
import { HostCell } from "./EncryptedDnsBadge";
import { EndpointsTable } from "./EndpointsTable";

type FlowStat = generated.network.FlowStat;

export interface HostAggregateViewProps {
  flows: FlowStat[];
  availability: NetworkDataAvailability;
}

function formatBytes(value: number): string {
  if (value < 1024 * 1024) return `${(value / 1024).toFixed(1)} KB`;
  return `${(value / 1024 / 1024).toFixed(1)} MB`;
}

const columnHelper = createDataTableColumnHelper<HostAggregate>();

/**
 * Per-host aggregate view (plan step 4): the same live flow data grouped by
 * remote host instead of by app. Expanding a host reuses `EndpointsTable`
 * (the same "endpoint sub-table component" `LiveAppTable` uses), filtered
 * to that host's flows across every contributing app.
 */
export function HostAggregateView({ flows, availability }: HostAggregateViewProps) {
  const [expandedHostKey, setExpandedHostKey] = useState<string | null>(null);
  const hosts = useMemo(() => aggregateFlowsByHost(flows), [flows]);
  const expandedFlows = useMemo(
    () => (expandedHostKey ? flows.filter((f) => f.remote.ip === expandedHostKey) : []),
    [flows, expandedHostKey],
  );

  const columns = [
    columnHelper.accessor((row) => row, {
      id: "host",
      header: "Remote host",
      cell: (info) => {
        const row = info.getValue();
        const expanded = row.key === expandedHostKey;
        return (
          <button
            type="button"
            className="au-network__expand-toggle"
            aria-expanded={expanded}
            onClick={() => setExpandedHostKey(expanded ? null : row.key)}
          >
            {expanded ? "▾" : "▸"} <HostCell remote={row.remote} />
          </button>
        );
      },
    }),
    columnHelper.accessor((row) => row.appIdentityIds.length, {
      id: "apps",
      header: "Apps",
    }),
    columnHelper.accessor((row) => row, {
      id: "bytes",
      header: "Total bytes",
      cell: (info) => {
        const row = info.getValue();
        if (row.bytesSent === null || row.bytesRecv === null || !availability.byteCountsAvailable) {
          return "unknown";
        }
        return formatBytes(row.bytesSent + row.bytesRecv);
      },
    }),
    columnHelper.accessor((row) => row.connectionCount, {
      id: "connections",
      header: "Connections",
    }),
  ];

  const expandedHost = hosts.find((h) => h.key === expandedHostKey) ?? null;

  return (
    <div className="au-network__host-view">
      <DataTable
        data={hosts}
        columns={columns}
        getRowId={(row) => row.key}
        height={360}
        emptyMessage="No active remote hosts"
      />
      {expandedHost && (
        <Panel title={`Apps talking to ${expandedHost.hostLabel}`}>
          <EndpointsTable flows={expandedFlows} availability={availability} />
        </Panel>
      )}
    </div>
  );
}
