import type { generated } from "../../../app/ipc/pillars";
import { ExportTable } from "../../../design";
import { isApproximateSize } from "./formatSize";
import { sourceLabel } from "./sourceLabels";

type PackageRecord = generated.installs.PackageRecord;

const CSV_HEADERS = [
  "Name",
  "Version",
  "Publisher",
  "Source",
  "Installed at (unix ms)",
  "Size (bytes)",
  "Approximate size",
];

/**
 * Export table for the inventory tab (plan step 7), built from whatever
 * `PackageRecord[]` the caller already filtered - this never issues its own
 * query, so export always reflects the active filters (plan caveat).
 */
export function inventoryExportTable(records: PackageRecord[]): ExportTable {
  return ExportTable.fromRows(CSV_HEADERS, records, (record) => [
    record.name,
    record.version,
    record.publisher,
    sourceLabel(record.source),
    record.installed_at_unix_ms,
    record.size_bytes,
    isApproximateSize(record),
  ]);
}
