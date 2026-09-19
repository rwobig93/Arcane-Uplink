import { createDataTableColumnHelper, DataTable } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { formatByteRateValue, type NetworkDataAvailability } from "../lib/degradedLabels";
import { flowIdleSecs, flowRowId, formatRateOrIdle } from "../lib/liveActivity";
import { HostCell } from "./EncryptedDnsBadge";

type FlowStat = generated.network.FlowStat;
type EndpointAsn = generated.network.EndpointAsn;
type EndpointGeo = generated.network.EndpointGeo;

export interface EndpointsTableProps {
  flows: FlowStat[];
  availability: NetworkDataAvailability;
}

function formatBytes(value: number): string {
  if (value < 1024) return `${value} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let n = value / 1024;
  let unitIndex = 0;
  while (n >= 1024 && unitIndex < units.length - 1) {
    n /= 1024;
    unitIndex += 1;
  }
  return `${n.toFixed(1)} ${units[unitIndex]}`;
}

/**
 * Enrichment is absent for private/bogon addresses (never looked up) and in
 * degraded/fallback mode (no enrichment at all), so both formatters render
 * an explicit "unknown" rather than an empty cell or a fabricated value.
 */
function formatAsn(asn: EndpointAsn | null): string {
  if (!asn) return "unknown";
  return asn.org ? `AS${asn.number} (${asn.org})` : `AS${asn.number}`;
}

function formatCountry(geo: EndpointGeo | null): string {
  return geo?.country_code ?? "unknown";
}

const columnHelper = createDataTableColumnHelper<FlowStat>();

/**
 * Endpoint detail sub-table (plan step 3): remote IP, domain/host (encrypted
 * DNS badge per step 10), ASN, country, port, protocol, rate (or "idle Ns"
 * for an open flow that moved nothing this window, item 6-1), bytes. Reused by
 * both the per-app expandable rows and the per-host aggregate view (plan
 * step 4).
 */
export function EndpointsTable({ flows, availability }: EndpointsTableProps) {
  const columns = [
    columnHelper.accessor((row) => row.remote.ip, {
      id: "ip",
      header: "Remote IP",
    }),
    columnHelper.accessor((row) => row, {
      id: "host",
      header: "Host",
      cell: (info) => <HostCell remote={info.getValue().remote} />,
    }),
    columnHelper.accessor((row) => row.remote.asn, {
      id: "asn",
      header: "ASN",
      cell: (info) => formatAsn(info.getValue()),
    }),
    columnHelper.accessor((row) => row.remote.geo, {
      id: "country",
      header: "Country",
      cell: (info) => {
        const geo = info.getValue();
        // The city is the finest location enrichment carries; it qualifies
        // the country rather than earning a column of its own.
        return <span title={geo?.city ?? undefined}>{formatCountry(geo)}</span>;
      },
    }),
    columnHelper.accessor((row) => row.remote.port, {
      id: "port",
      header: "Port",
    }),
    columnHelper.accessor((row) => row.transport, {
      id: "transport",
      header: "Protocol",
    }),
    columnHelper.accessor((row) => row, {
      id: "up",
      header: "Up",
      cell: (info) => {
        const row = info.getValue();
        return formatRateOrIdle(row.tx_bps, flowIdleSecs(row), availability);
      },
    }),
    columnHelper.accessor((row) => row, {
      id: "down",
      header: "Down",
      cell: (info) => {
        const row = info.getValue();
        return formatRateOrIdle(row.rx_bps, flowIdleSecs(row), availability);
      },
    }),
    columnHelper.accessor((row) => row.bytes_sent, {
      id: "bytes_sent",
      header: "Sent",
      cell: (info) => formatByteRateValue(info.getValue(), availability, formatBytes),
    }),
    columnHelper.accessor((row) => row.bytes_recv, {
      id: "bytes_recv",
      header: "Received",
      cell: (info) => formatByteRateValue(info.getValue(), availability, formatBytes),
    }),
    columnHelper.accessor((row) => row.connection_count, {
      id: "connection_count",
      header: "Connections",
    }),
  ];

  return (
    <DataTable
      data={flows}
      columns={columns}
      getRowId={flowRowId}
      height={240}
      emptyMessage="No endpoints"
    />
  );
}
