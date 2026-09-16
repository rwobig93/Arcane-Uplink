import { PillarRequestError, pillarClient } from "../../../app/ipc/pillars";
import type { PillarClient, PillarError, generated } from "../../../app/ipc/pillars";
import { pickResponse, reachabilityCommands } from "../api/reachabilityClient";
import { eventKindOf } from "./incidentEvents";

type IncidentReportDoc = generated.reachability.IncidentReportDoc;
type ReachabilityEventKind = generated.reachability.ReachabilityEventKind;
type ReachabilityEventRecord = generated.reachability.ReachabilityEventRecord;
type ReportFormat = generated.reachability.ReportFormat;

/** The formats the incident log offers, in the order it renders them. */
export const REPORT_FORMATS: { format: ReportFormat; label: string }[] = [
  { format: "Html", label: "HTML" },
  { format: "Pdf", label: "PDF" },
];

/** The report command for one incident record. */
function commandFor(record: ReachabilityEventRecord, format: ReportFormat) {
  const payload = Object.values(record.event)[0] as { target_id: string; ts_unix_ms: number };
  return reachabilityCommands.incidentReport(
    payload.target_id,
    eventKindOf(record.event) as ReachabilityEventKind,
    payload.ts_unix_ms,
    format,
  );
}

/**
 * Fetches and saves rendered incident reports.
 *
 * The document is built by the agent from its own stored observations, so a
 * shared report always matches what the agent actually recorded. This replaces
 * item 5-2's stop-gap, which exported the incident's raw Read-tier record as
 * JSON because no report command existed yet.
 *
 * Reachability is agent-only (item 3-4 Corrections), so in degraded mode there
 * is no stored incident to render - the degraded reason is raised rather than
 * a silently empty file being saved.
 */
export class IncidentReportClient {
  constructor(private readonly client: Pick<PillarClient, "request"> = pillarClient) {}

  /** The rendered document. Throws a tagged failure on any refusal. */
  async fetch(record: ReachabilityEventRecord, format: ReportFormat): Promise<IncidentReportDoc> {
    let reply;
    try {
      reply = await this.client.request("reachability", commandFor(record, format));
    } catch (error) {
      // `PillarError` and `IpcCommandError` share one tagged shape, so
      // unwrapping keeps the shared error handling instead of a bespoke path.
      if (error instanceof PillarRequestError) throw error.error;
      throw error;
    }
    if (reply.status === "degraded") {
      throw { kind: "failed", message: reply.reason } satisfies PillarError;
    }
    const doc = pickResponse<IncidentReportDoc>(reply.data, "IncidentReport");
    if (!doc) {
      // Never save a file off an unexpected reply - it would look like a
      // successful export of an empty report.
      throw {
        kind: "failed",
        message: "The agent did not return an incident report.",
      } satisfies PillarError;
    }
    return doc;
  }

  /** Fetches the report and saves it under the agent's suggested name. */
  async download(record: ReachabilityEventRecord, format: ReportFormat): Promise<void> {
    saveReport(await this.fetch(record, format));
  }
}

export const incidentReportClient = new IncidentReportClient();

/**
 * Saves a report through the same object-URL + anchor mechanism the design
 * system's `triggerDownload` uses for CSV/JSON exports, but over bytes rather
 * than a string: a PDF does not survive being carried as a JS string (any byte
 * above 0x7F would be re-encoded as UTF-8), so the shared string-based helper
 * cannot serve this one.
 *
 * The file name comes from the agent, which sanitises it - the UI never builds
 * one out of a target id.
 */
export function saveReport(report: IncidentReportDoc): void {
  const blob = new Blob([new Uint8Array(report.bytes)], { type: report.media_type });
  const url = URL.createObjectURL(blob);
  try {
    const anchor = document.createElement("a");
    anchor.href = url;
    anchor.download = report.file_name;
    anchor.click();
  } finally {
    URL.revokeObjectURL(url);
  }
}
