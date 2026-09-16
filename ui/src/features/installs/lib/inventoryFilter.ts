import type { generated } from "../../../app/ipc/pillars";
import { sourceKey } from "./sourceLabels";

type PackageRecord = generated.installs.PackageRecord;
type PackageSourceKind = generated.installs.PackageSourceKind;

export interface InventoryDateRange {
  /** Inclusive, unix ms, or `null` for no lower bound. */
  start: number | null;
  /** Inclusive, unix ms, or `null` for no upper bound. */
  end: number | null;
}

export interface InventoryFilters {
  /** Matched case-insensitively against name/publisher/version. */
  search: string;
  /** Empty = every source. */
  sources: PackageSourceKind[];
  dateRange: InventoryDateRange;
}

export const EMPTY_INVENTORY_FILTERS: InventoryFilters = {
  search: "",
  sources: [],
  dateRange: { start: null, end: null },
};

/**
 * Pure filter-bar logic (plan step 3/9: "text search, source multi-select,
 * date range"), kept separate from the table component so it's unit
 * testable without mounting anything. A record with no `installed_at_unix_ms`
 * is excluded once a date bound is set, since "unknown" can't be judged to
 * fall inside a chosen range.
 */
export function filterInventory(
  records: PackageRecord[],
  filters: InventoryFilters,
): PackageRecord[] {
  const search = filters.search.trim().toLowerCase();
  const sourceKeys = filters.sources.length > 0 ? new Set(filters.sources.map(sourceKey)) : null;
  const hasDateBound = filters.dateRange.start !== null || filters.dateRange.end !== null;

  return records.filter((record) => {
    if (sourceKeys && !sourceKeys.has(sourceKey(record.source))) return false;

    if (search) {
      const haystack =
        `${record.name} ${record.publisher ?? ""} ${record.version ?? ""}`.toLowerCase();
      if (!haystack.includes(search)) return false;
    }

    if (hasDateBound) {
      if (record.installed_at_unix_ms === null) return false;
      if (
        filters.dateRange.start !== null &&
        record.installed_at_unix_ms < filters.dateRange.start
      ) {
        return false;
      }
      if (filters.dateRange.end !== null && record.installed_at_unix_ms > filters.dateRange.end) {
        return false;
      }
    }

    return true;
  });
}
