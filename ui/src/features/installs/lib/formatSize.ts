import type { generated } from "../../../app/ipc/pillars";

type PackageRecord = generated.installs.PackageRecord;
type SizeSource = Pick<PackageRecord, "size_bytes" | "source" | "attributions">;

/**
 * Flatpak-reported sizes are approximate (GLib decimal units) per the
 * backend's Outcome notes (`temp/finished/2-13-phase3-backend-gaps.md`) -
 * true whenever Flatpak is the primary source or merged in as an
 * attribution, so a merged record still gets the approximate marker.
 */
export function isApproximateSize(record: SizeSource): boolean {
  return record.source === "Flatpak" || record.attributions.includes("Flatpak");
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

/** `size_bytes === null` renders as "unknown" - never `0` (2-13's unknown-values rule). */
export function formatSize(bytes: number | null): string {
  if (bytes === null) return "unknown";
  return formatBytes(bytes);
}

/** `formatSize` plus a leading `~` when the source's size is approximate (Flatpak). */
export function formatSizeWithApproximation(record: SizeSource): string {
  if (record.size_bytes === null) return "unknown";
  const formatted = formatBytes(record.size_bytes);
  return isApproximateSize(record) ? `~${formatted}` : formatted;
}
