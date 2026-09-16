import { useState } from "react";

import type { generated } from "../../../app/ipc/pillars";
import {
  incidentReportClient,
  REPORT_FORMATS,
  type IncidentReportClient,
} from "../lib/incidentReport";

type ReachabilityEventRecord = generated.reachability.ReachabilityEventRecord;
type ReportFormat = generated.reachability.ReportFormat;

export interface IncidentReportActionsProps {
  record: ReachabilityEventRecord;
  /** Injected in tests; defaults to the real client. */
  client?: Pick<IncidentReportClient, "download">;
}

/** Any refusal shape - tagged `PillarError` or thrown `Error` - as one line. */
function messageOf(failure: unknown): string {
  if (typeof failure === "object" && failure !== null && "message" in failure) {
    return String((failure as { message: unknown }).message);
  }
  return String(failure);
}

/**
 * Per-incident "export report" actions (the `IncidentLog.rowActions`
 * extension point item 3-4 left for this).
 *
 * Both formats come from one agent-rendered model. A refusal - including the
 * agent-absent degraded path, since reachability is agent-only - is shown next
 * to the row instead of failing silently or saving an empty file.
 */
export function IncidentReportActions({
  record,
  client = incidentReportClient,
}: IncidentReportActionsProps) {
  const [busy, setBusy] = useState<ReportFormat | null>(null);
  const [error, setError] = useState<string | null>(null);

  const run = async (format: ReportFormat) => {
    setBusy(format);
    setError(null);
    try {
      await client.download(record, format);
    } catch (failure) {
      setError(messageOf(failure));
    } finally {
      setBusy(null);
    }
  };

  return (
    <>
      {REPORT_FORMATS.map(({ format, label }) => (
        <button
          key={format}
          type="button"
          disabled={busy !== null}
          onClick={() => void run(format)}
        >
          {busy === format ? `Exporting ${label}...` : `Export ${label}`}
        </button>
      ))}
      {error && (
        <span role="alert" className="au-reachability__incident-error">
          {error}
        </span>
      )}
    </>
  );
}
