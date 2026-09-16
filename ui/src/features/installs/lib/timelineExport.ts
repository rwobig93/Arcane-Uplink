import type { generated } from "../../../app/ipc/pillars";
import { ExportTable } from "../../../design";
import { eventKindLabel, versionDiffFor } from "./timeline";
import { sourceLabel } from "./sourceLabels";

type InstallEvent = generated.installs.InstallEvent;

const CSV_HEADERS = [
  "Package",
  "Change",
  "From version",
  "To version",
  "Timestamp (unix ms)",
  "Timestamp precision",
  "Detected by",
];

/**
 * Export table for the timeline event list (plan step 7), built from
 * whatever `InstallEvent[]` the caller already loaded for the visible date
 * range - export never triggers a separate unbounded query (plan caveat).
 */
export function timelineExportTable(events: InstallEvent[]): ExportTable {
  return ExportTable.fromRows(CSV_HEADERS, events, (event) => {
    const diff = versionDiffFor(event);
    return [
      event.package.name,
      eventKindLabel(event.kind),
      diff?.from ?? null,
      diff?.to ?? null,
      event.ts_unix_ms,
      event.precision,
      sourceLabel(event.detected_by),
    ];
  });
}
