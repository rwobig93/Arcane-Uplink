import { describe, expect, it } from "vitest";

import { elevationGuidance } from "./elevation";

/**
 * Item 19-5: `ConsentGate::check` (`crates/uplink-collectors/src/reachability/
 * consent.rs`) is enforced by impersonating the CONNECTING CLIENT's token
 * over the named pipe (`query_pipe_client`,
 * `crates/uplink-proto/src/transport/windows.rs`) - that connecting client is
 * this app, never the agent. The previous copy told users to run the agent
 * elevated, or install/start it as a service; neither changes the token this
 * check inspects, so neither can ever satisfy it. This is the defect being
 * fixed, and every assertion below targets it directly.
 */
describe("elevationGuidance", () => {
  it("names the app, not the agent, on Windows", () => {
    const message = elevationGuidance("windows");

    expect(message).toMatch(/Arcane Uplink/);
    expect(message).toMatch(/administrator/i);
    // The old, structurally-impossible instruction - "run the agent as an
    // administrator, or install/start it as a service which already runs
    // elevated" - must be gone. It is fine for the new copy to *mention* the
    // agent/service while explaining why that path has no effect (it does,
    // deliberately); what must never reappear is telling the user to do it.
    expect(message).not.toMatch(/run arcane uplink's agent as an administrator/i);
    expect(message).not.toMatch(/already runs elevated/i);
    expect(message).toMatch(/Close Arcane Uplink/);
  });

  /**
   * Item 20-13: only machine-wide changes (local API, auto-update) still need
   * elevation on Windows, so the copy must not claim the refusal is about
   * sending or probing - those actions no longer reach this path.
   */
  it("explains the requirement as a machine-wide change, not a send or probe", () => {
    const message = elevationGuidance("windows");
    expect(message).toMatch(/machine-wide setting/i);
    expect(message).not.toMatch(/send or probe/i);
  });

  /** Item 20-13 removed the in-the-moment consent flow along with its copy. */
  it("never offers an in-app prompt", () => {
    for (const platform of ["windows", "linux", "macos", "unknown"] as const) {
      expect(elevationGuidance(platform)).not.toMatch(/approve just this one action/i);
    }
  });

  it("points Linux at polkit, never at Windows", () => {
    const message = elevationGuidance("linux");
    expect(message).toMatch(/polkit/);
    expect(message).not.toMatch(/Windows/);
  });
});
