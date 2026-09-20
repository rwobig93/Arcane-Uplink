import type { generated } from "../../../app/ipc/pillars";
import { sourceKey, sourceLabel } from "./sourceLabels";

type PackageRecord = generated.installs.PackageRecord;
type PackageSourceKind = generated.installs.PackageSourceKind;

/**
 * Distinct `PackageSourceKind` values actually present in `records`, for the
 * Sources filter (defect: it used to list all 15 `KNOWN_SOURCE_KINDS`
 * regardless of what the current machine's inventory actually contains).
 *
 * Deduped by `sourceKey` - so two `{ Other: "..." }` records with different
 * inner strings stay distinct, matching `sourceKey`'s own namespacing - and
 * ordered alphabetically by `sourceLabel` for a stable, predictable option
 * list (not first-seen/registration order, which would reshuffle whenever
 * the fetched row order changes or a new source kind is added upstream).
 * Zero records in, zero options out - never falls back to the full known
 * list.
 */
export function distinctSourceKinds(records: Pick<PackageRecord, "source">[]): PackageSourceKind[] {
  const bySourceKey = new Map<string, PackageSourceKind>();
  for (const record of records) {
    const key = sourceKey(record.source);
    if (!bySourceKey.has(key)) bySourceKey.set(key, record.source);
  }
  return Array.from(bySourceKey.values()).sort((a, b) =>
    sourceLabel(a).localeCompare(sourceLabel(b)),
  );
}
