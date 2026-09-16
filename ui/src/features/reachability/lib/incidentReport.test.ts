import { describe, expect, it, vi } from "vitest";

import { PillarRequestError } from "../../../app/ipc/pillars";
import type { PillarClient, generated } from "../../../app/ipc/pillars";
import { IncidentReportClient, REPORT_FORMATS, saveReport } from "./incidentReport";

type IncidentReportDoc = generated.reachability.IncidentReportDoc;
type ReachabilityEventRecord = generated.reachability.ReachabilityEventRecord;

const TS = 1_700_000_000_000;

/** A PDF's first bytes plus two above 0x7F - a string round trip would grow. */
const PDF_BYTES = [0x25, 0x50, 0x44, 0x46, 0x80, 0xff];

function record(): ReachabilityEventRecord {
  return {
    event: { EndpointDown: { target_id: "t-1", ts_unix_ms: TS } },
    summary: "t-1 unreachable; loss begins at hop 2",
  } as unknown as ReachabilityEventRecord;
}

function doc(overrides: Partial<IncidentReportDoc> = {}): IncidentReportDoc {
  return {
    format: "Pdf",
    file_name: "incident-t-1-EndpointDown-1700000000000.pdf",
    media_type: "application/pdf",
    bytes: PDF_BYTES,
    ...overrides,
  };
}

/** A stubbed bridge; `request` is asserted on directly. */
function clientOver(reply: unknown) {
  const request = vi.fn().mockResolvedValue(reply);
  return {
    request,
    reports: new IncidentReportClient({ request } as unknown as Pick<PillarClient, "request">),
  };
}

/** Captures what `saveReport` hands to the browser. */
function captureDownload() {
  const blobs: Blob[] = [];
  const createObjectURL = vi.fn((blob: Blob) => {
    blobs.push(blob);
    return "blob:report";
  });
  const revokeObjectURL = vi.fn();
  Object.assign(URL, { createObjectURL, revokeObjectURL });
  const names: string[] = [];
  vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function (
    this: HTMLAnchorElement,
  ) {
    names.push(this.download);
  });
  return { createObjectURL, revokeObjectURL, names };
}

describe("IncidentReportClient", () => {
  it("offers both formats, HTML first", () => {
    expect(REPORT_FORMATS.map((entry) => entry.format)).toEqual(["Html", "Pdf"]);
  });

  it("asks the agent for the incident named by the row, in the requested format", async () => {
    const { request, reports } = clientOver({
      status: "ok",
      source: "agent",
      data: { IncidentReport: doc() },
    });

    await reports.fetch(record(), "Pdf");

    expect(request).toHaveBeenCalledWith("reachability", {
      Read: {
        IncidentReport: {
          target_id: "t-1",
          kind: "EndpointDown",
          ts_unix_ms: TS,
          format: "Pdf",
        },
      },
    });
  });

  it("returns the agent-rendered document as-is", async () => {
    const html = doc({ format: "Html", file_name: "incident.html", media_type: "text/html" });
    const { reports } = clientOver({
      status: "ok",
      source: "agent",
      data: { IncidentReport: html },
    });

    await expect(reports.fetch(record(), "Html")).resolves.toEqual(html);
  });

  // Reachability is agent-only, so a degraded bridge has no stored incident to
  // render: the reason must surface rather than an empty file being saved.
  it("raises the degraded reason when the agent is absent", async () => {
    const { reports } = clientOver({ status: "degraded", reason: "agent not connected" });

    await expect(reports.fetch(record(), "Pdf")).rejects.toEqual({
      kind: "failed",
      message: "agent not connected",
    });
  });

  it("refuses an unexpected reply instead of saving an empty report", async () => {
    const { reports } = clientOver({ status: "ok", source: "agent", data: "Ack" });

    await expect(reports.fetch(record(), "Pdf")).rejects.toEqual({
      kind: "failed",
      message: "The agent did not return an incident report.",
    });
  });

  it("unwraps a refusal into the shared tagged error shape", async () => {
    const request = vi.fn().mockRejectedValue(
      new PillarRequestError({
        kind: "rejected",
        code: "BadRequest",
        message: "no such incident",
      }),
    );
    const reports = new IncidentReportClient({ request } as unknown as Pick<
      PillarClient,
      "request"
    >);

    await expect(reports.fetch(record(), "Html")).rejects.toEqual({
      kind: "rejected",
      code: "BadRequest",
      message: "no such incident",
    });
  });

  it("saves under the agent's file name, with the bytes unaltered", async () => {
    const { createObjectURL, revokeObjectURL, names } = captureDownload();
    const { reports } = clientOver({
      status: "ok",
      source: "agent",
      data: { IncidentReport: doc() },
    });

    await reports.download(record(), "Pdf");

    expect(names).toEqual(["incident-t-1-EndpointDown-1700000000000.pdf"]);
    const blob = createObjectURL.mock.calls[0][0] as unknown as Blob;
    expect(blob.type).toBe("application/pdf");
    // Binary-safe: carried as a string, 0x80/0xFF would re-encode to 4 bytes.
    expect(blob.size).toBe(PDF_BYTES.length);
    expect(revokeObjectURL).toHaveBeenCalledWith("blob:report");
  });

  it("revokes the object URL even when the anchor throws", () => {
    const { revokeObjectURL } = captureDownload();
    vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {
      throw new Error("click failed");
    });

    expect(() => saveReport(doc())).toThrow("click failed");
    expect(revokeObjectURL).toHaveBeenCalledWith("blob:report");
  });
});
