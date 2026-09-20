import { createDataTableColumnHelper, DataTable } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { formatSizeWithApproximation } from "../lib/formatSize";
import { SourceBadge } from "./SourceBadge";

type PackageRecord = generated.installs.PackageRecord;

export interface InventoryTableProps {
  records: PackageRecord[];
}

function formatInstallDate(value: number | null): string {
  if (value === null) return "unknown";
  return new Date(value).toLocaleDateString();
}

/** `last_updated_unix_ms` falling back to `installed_at_unix_ms` (6-11's
 * default sort decision) - `null` only when neither is known. */
function effectiveLastUpdated(row: PackageRecord): number | null {
  return row.last_updated_unix_ms ?? row.installed_at_unix_ms;
}

/** A dash, never "unknown" or `0`, when neither timestamp is known. */
function formatLastUpdated(value: number | null): string {
  if (value === null) return "-";
  return new Date(value).toLocaleDateString();
}

/**
 * A dash, never `0`, when `size_bytes` is unknown; otherwise
 * `formatSizeWithApproximation`'s formatted size (with its `~` prefix for
 * approximate sources) - matches `formatLastUpdated`'s dash convention for
 * this table rather than `formatSize`'s standalone "unknown" label.
 */
function formatSizeCell(record: PackageRecord): string {
  if (record.size_bytes === null) return "-";
  return formatSizeWithApproximation(record);
}

const columnHelper = createDataTableColumnHelper<PackageRecord>();

/** Newest first by effective last-updated time (6-11's default sort). */
const initialSorting = [{ id: "last_updated", desc: true }];

/**
 * Package inventory table (plan step 3): name, version, publisher, source
 * badge, install date, last updated, size. Client-side virtualisation for
 * the full inventory comes from `DataTable` itself
 * (`@tanstack/react-virtual`) - the plan's Corrections say the inventory
 * read has no pagination, so this always receives the whole (filtered)
 * list. Sorted newest-updated-first by default (item 6-11).
 */
export function InventoryTable({ records }: InventoryTableProps) {
  const columns = [
    columnHelper.accessor((row) => row.name, {
      id: "name",
      header: "Name",
    }),
    columnHelper.accessor((row) => row.version, {
      id: "version",
      header: "Version",
      cell: (info) => info.getValue() ?? "unknown",
    }),
    columnHelper.accessor((row) => row.publisher, {
      id: "publisher",
      header: "Publisher",
      cell: (info) => info.getValue() ?? "unknown",
    }),
    columnHelper.accessor((row) => row.source, {
      id: "source",
      header: "Source",
      cell: (info) => <SourceBadge source={info.getValue()} />,
    }),
    columnHelper.accessor((row) => row.installed_at_unix_ms, {
      id: "installed_at",
      header: "Install date",
      cell: (info) => formatInstallDate(info.getValue()),
    }),
    columnHelper.accessor(effectiveLastUpdated, {
      id: "last_updated",
      header: "Last updated",
      cell: (info) => formatLastUpdated(info.getValue()),
    }),
    columnHelper.accessor((row) => row.size_bytes, {
      id: "size",
      header: "Size",
      // Numeric column ("auto" sort falls back to a plain `>`/`<` compare
      // for numbers), so unlike the previous whole-record accessor this
      // actually orders by byte count. `size_bytes === null` compares as
      // the lowest value under that compare, landing consistently at one
      // end - first ascending, last descending - never at an arbitrary
      // position, and the cell below still reads "-", never "0".
      // `sortDescFirst: false` overrides `@tanstack/react-table`'s
      // auto-direction (which defaults numeric columns to descending-first)
      // so the first click is ascending - smallest size first, matching
      // conventional size-column UX.
      sortDescFirst: false,
      cell: (info) => formatSizeCell(info.row.original),
    }),
  ];

  return (
    <DataTable
      data={records}
      columns={columns}
      getRowId={(row) => row.key}
      initialSorting={initialSorting}
      height={480}
      emptyMessage="No packages match the current filters"
    />
  );
}
