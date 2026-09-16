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

const columnHelper = createDataTableColumnHelper<PackageRecord>();

/**
 * Package inventory table (plan step 3): name, version, publisher, source
 * badge, install date, size. Client-side virtualisation for the full
 * inventory comes from `DataTable` itself (`@tanstack/react-virtual`) - the
 * plan's Corrections say the inventory read has no pagination, so this
 * always receives the whole (filtered) list.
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
    columnHelper.accessor((row) => row, {
      id: "size",
      header: "Size",
      cell: (info) => formatSizeWithApproximation(info.getValue()),
    }),
  ];

  return (
    <DataTable
      data={records}
      columns={columns}
      getRowId={(row) => row.key}
      height={480}
      emptyMessage="No packages match the current filters"
    />
  );
}
