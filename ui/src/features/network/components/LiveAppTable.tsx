import { useMemo, useState } from "react";

import { createDataTableColumnHelper, DataTable, Panel } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import type { NetworkDataAvailability } from "../lib/degradedLabels";
import { appIdleSecs, formatRateOrIdle } from "../lib/liveActivity";
import { EndpointsTable } from "./EndpointsTable";

type AppTraffic = generated.network.AppTraffic;
type FlowStat = generated.network.FlowStat;

export interface LiveAppTableProps {
  apps: AppTraffic[];
  flows: FlowStat[];
  availability: NetworkDataAvailability;
}

function formatBytes(value: number): string {
  if (value < 1024 * 1024) return `${(value / 1024).toFixed(1)} KB`;
  return `${(value / 1024 / 1024).toFixed(1)} MB`;
}

/**
 * Sort value for the Up/Down rate columns: `undefined` in exactly the cases
 * `formatRateOrIdle` renders non-numeric text ("idle Ns" or "unknown") -
 * byte counts unavailable, an idle app, or the rate itself unknown - so
 * `sortUndefined` can place those rows consistently instead of the "auto"
 * sortFn's whole-row-object no-op (silently unsortable) or treating an
 * unknown/idle rate as a literal `0` (sorts as if it were the quietest app).
 */
function rateSortValue(
  value: number | null,
  idleSecs: number | null,
  availability: NetworkDataAvailability,
): number | undefined {
  if (!availability.byteCountsAvailable) return undefined;
  if (idleSecs !== null) return undefined;
  if (value === null) return undefined;
  return value;
}

/**
 * Sort value for the Total column, mirroring its cell's own "unknown"
 * condition - `undefined` (never a fabricated `0`) whenever either byte
 * count is unknown or byte counts aren't available at all.
 */
function totalSortValue(
  row: AppTraffic,
  availability: NetworkDataAvailability,
): number | undefined {
  if (row.bytes_sent === null || row.bytes_recv === null || !availability.byteCountsAvailable) {
    return undefined;
  }
  return row.bytes_sent + row.bytes_recv;
}

const columnHelper = createDataTableColumnHelper<AppTraffic>();

/**
 * Live per-app bandwidth table (plan step 3): app, service/unit, up/down
 * rate (or "idle Ns" once every flow of the app is idle, item 6-1), total,
 * connection count. Rows are keyed by app identity so they keep their DOM
 * node across the 1s pushes. Selecting a row's expand toggle reveals its
 * endpoints below the table via the shared `EndpointsTable` (plan step 4:
 * "reusing the endpoint sub-table component"), sourced from the same 1s
 * live snapshot (`flows`) rather than a separate query - that's the one
 * data source that stays populated in degraded mode too (fallback serves
 * the `Live` topic; the `Flows`/history read commands are agent-only per
 * the plan's Corrections), which matters for showing "connections only"
 * rather than an empty degraded table.
 */
export function LiveAppTable({ apps, flows, availability }: LiveAppTableProps) {
  const [expandedAppId, setExpandedAppId] = useState<string | null>(null);

  const flowsByApp = useMemo(() => {
    const map = new Map<string, FlowStat[]>();
    for (const flow of flows) {
      const list = map.get(flow.app.app_identity_id);
      if (list) list.push(flow);
      else map.set(flow.app.app_identity_id, [flow]);
    }
    return map;
  }, [flows]);

  const expandedApp = apps.find((a) => a.app.app_identity_id === expandedAppId) ?? null;
  const idleOf = (row: AppTraffic) => appIdleSecs(flowsByApp.get(row.app.app_identity_id) ?? []);

  const columns = [
    columnHelper.accessor((row) => row.app.display_name, {
      id: "name",
      header: "App",
      cell: (info) => {
        const row = info.row.original;
        const id = row.app.app_identity_id;
        const expanded = id === expandedAppId;
        return (
          <button
            type="button"
            className="au-network__expand-toggle"
            aria-expanded={expanded}
            onClick={() => setExpandedAppId(expanded ? null : id)}
          >
            {expanded ? "▾" : "▸"} {info.getValue()}
          </button>
        );
      },
    }),
    columnHelper.accessor(
      (row) => row.app.services.join(", ") || row.app.systemd_unit || "unknown",
      {
        id: "service",
        header: "Service / unit",
      },
    ),
    columnHelper.accessor((row) => rateSortValue(row.tx_bps, idleOf(row), availability), {
      id: "up",
      header: "Up",
      sortUndefined: "last",
      cell: (info) => {
        const row = info.row.original;
        return formatRateOrIdle(row.tx_bps, idleOf(row), availability);
      },
    }),
    columnHelper.accessor((row) => rateSortValue(row.rx_bps, idleOf(row), availability), {
      id: "down",
      header: "Down",
      sortUndefined: "last",
      cell: (info) => {
        const row = info.row.original;
        return formatRateOrIdle(row.rx_bps, idleOf(row), availability);
      },
    }),
    columnHelper.accessor((row) => totalSortValue(row, availability), {
      id: "total",
      header: "Total",
      sortUndefined: "last",
      cell: (info) => {
        const row = info.row.original;
        if (
          row.bytes_sent === null ||
          row.bytes_recv === null ||
          !availability.byteCountsAvailable
        ) {
          return "unknown";
        }
        return formatBytes(row.bytes_sent + row.bytes_recv);
      },
    }),
    columnHelper.accessor((row) => row.active_flows, {
      id: "connections",
      header: "Connections",
    }),
  ];

  return (
    <div className="au-network__live-table">
      <DataTable
        data={apps}
        columns={columns}
        getRowId={(row) => row.app.app_identity_id}
        height={360}
        emptyMessage="No active app traffic"
      />
      {expandedApp && (
        <Panel title={`Endpoints - ${expandedApp.app.display_name}`}>
          <EndpointsTable
            flows={flowsByApp.get(expandedApp.app.app_identity_id) ?? []}
            availability={availability}
          />
        </Panel>
      )}
    </div>
  );
}
