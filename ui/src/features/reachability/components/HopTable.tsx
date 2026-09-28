import {
  createDataTableColumnHelper,
  DataTable,
  StatusGlyph,
  type StatusGlyphTone,
} from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { hopSeverity, type HopSeverity } from "../lib/pathLayout";

type HopStat = generated.reachability.HopStat;

export interface HopTableProps {
  hops: HopStat[];
  /** Row(s) matching the currently blamed hop (plan step 6: "explicit visual highlighting of the currently failing hop"). */
  blamedTtl?: number | null;
  blamedAddress?: string | null;
}

const SEVERITY_TONE: Record<HopSeverity, StatusGlyphTone> = {
  ok: "success",
  warning: "warning",
  danger: "danger",
  unknown: "neutral",
};

function formatMs(value: number | null): string {
  return value === null ? "unknown" : `${value.toFixed(1)} ms`;
}

const columnHelper = createDataTableColumnHelper<HopStat>();

/**
 * mtr-style hop table (plan step 5): hop, host, ASN, loss %, sent,
 * last/avg/best(min)/worst(max)/stdev(jitter) latency. `hops` is the
 * caller's rolling per-hop window (`useRollingHops`, item 2-11) so a single
 * noisy run does not dominate the display; falls back to the latest run's
 * own hops until that window has accumulated. Unknown values (no reply at
 * this ttl, a stat not yet computed, or a hop read back from the store,
 * which has no column for the discrete last RTT) render as "unknown", never
 * `0`.
 */
export function HopTable({ hops, blamedTtl = null, blamedAddress = null }: HopTableProps) {
  const columns = [
    columnHelper.accessor((row) => row.ttl, {
      id: "hop",
      header: "Hop",
      cell: (info) => {
        const hop = info.row.original;
        const blamed =
          blamedTtl !== null &&
          hop.ttl === blamedTtl &&
          (blamedAddress === null || blamedAddress === hop.address);
        return (
          <span className={blamed ? "au-reachability__hop-blamed" : undefined}>
            <StatusGlyph tone={SEVERITY_TONE[hopSeverity(hop)]} />
            {info.getValue()}
            {blamed && " (blamed)"}
          </span>
        );
      },
    }),
    columnHelper.accessor((row) => row.address, {
      id: "host",
      header: "Host",
      cell: (info) => {
        const hop = info.row.original;
        if (hop.address === null) return "unknown";
        return hop.enrichment?.rdns ?? hop.address;
      },
    }),
    columnHelper.accessor((row) => row.enrichment, {
      id: "asn",
      header: "ASN",
      cell: (info) => {
        const enrichment = info.getValue();
        if (!enrichment || enrichment.asn === null) return "unknown";
        return enrichment.as_name
          ? `AS${enrichment.asn} (${enrichment.as_name})`
          : `AS${enrichment.asn}`;
      },
    }),
    columnHelper.accessor((row) => row.loss_pct, {
      id: "loss",
      header: "Loss %",
      cell: (info) => `${info.getValue().toFixed(0)}%`,
    }),
    columnHelper.accessor((row) => row.sent, { id: "sent", header: "Sent" }),
    columnHelper.accessor((row) => row.last_rtt_ms, {
      id: "last",
      header: "Last",
      cell: (info) => formatMs(info.getValue()),
    }),
    columnHelper.accessor((row) => row.rtt_avg_ms, {
      id: "avg",
      header: "Avg",
      cell: (info) => formatMs(info.getValue()),
    }),
    columnHelper.accessor((row) => row.rtt_min_ms, {
      id: "best",
      header: "Best",
      cell: (info) => formatMs(info.getValue()),
    }),
    columnHelper.accessor((row) => row.rtt_max_ms, {
      id: "worst",
      header: "Worst",
      cell: (info) => formatMs(info.getValue()),
    }),
    columnHelper.accessor((row) => row.jitter_ms, {
      id: "stdev",
      header: "StDev",
      cell: (info) => formatMs(info.getValue()),
    }),
  ];

  return (
    <DataTable
      data={hops}
      columns={columns}
      getRowId={(row) => `${row.ttl}:${row.address ?? "none"}`}
      emptyMessage="No trace data yet"
    />
  );
}
