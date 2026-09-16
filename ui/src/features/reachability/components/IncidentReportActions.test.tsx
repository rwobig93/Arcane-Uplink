import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { IncidentReportActions } from "./IncidentReportActions";

type ReachabilityEventRecord = generated.reachability.ReachabilityEventRecord;

function record(): ReachabilityEventRecord {
  return {
    event: { EndpointDown: { target_id: "t-1", ts_unix_ms: 1_700_000_000_000 } },
    summary: "t-1 unreachable; loss begins at hop 2",
  } as unknown as ReachabilityEventRecord;
}

describe("IncidentReportActions", () => {
  it("exports the row's incident in the format the operator picked", async () => {
    const download = vi.fn().mockResolvedValue(undefined);
    const incident = record();
    render(<IncidentReportActions record={incident} client={{ download }} />);

    fireEvent.click(screen.getByRole("button", { name: "Export PDF" }));

    await waitFor(() => expect(download).toHaveBeenCalledWith(incident, "Pdf"));
    fireEvent.click(screen.getByRole("button", { name: "Export HTML" }));
    await waitFor(() => expect(download).toHaveBeenCalledWith(incident, "Html"));
  });

  // Including the agent-absent degraded path, which is a refusal like any
  // other: it must be shown, not swallowed into a silent no-op.
  it("shows a refusal next to the row instead of failing silently", async () => {
    const download = vi.fn().mockRejectedValue({ kind: "failed", message: "agent not connected" });
    render(<IncidentReportActions record={record()} client={{ download }} />);

    fireEvent.click(screen.getByRole("button", { name: "Export HTML" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("agent not connected");
    // The action stays usable after a refusal.
    expect(screen.getByRole("button", { name: "Export HTML" })).toBeEnabled();
  });
});
