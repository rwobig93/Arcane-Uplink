import { describe, expect, it } from "vitest";

import { elevationGuidance, supportsInlineElevation } from "./elevation";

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
  });

  it("still explains the requirement is deliberate, not a bug", () => {
    const message = elevationGuidance("windows");
    expect(message).toMatch(/send or probe/i);
  });
});

/**
 * Item 19-8. The who/why half of the copy is unchanged; only the "what do I
 * do now" half moves, and only where an in-the-moment consent flow actually
 * exists. Every other caller - every other pillar, and every non-Windows
 * platform - keeps 19-5's instruction, because relaunching elevated really is
 * their only route.
 */
describe("elevationGuidance with in-the-moment consent (19-8)", () => {
  it("offers the one-action prompt on Windows when the caller has one", () => {
    const message = elevationGuidance("windows", { inlineConsentAvailable: true });
    expect(message).toMatch(/approve just this one action now/i);
    // The relaunch route is still named, because one prompt per action is the
    // wrong trade for someone about to make several changes.
    expect(message).toMatch(/Run as administrator/);
    // And the correction 19-5 made is untouched.
    expect(message).toMatch(/send or probe/i);
    expect(message).not.toMatch(/run arcane uplink's agent as an administrator/i);
  });

  it("keeps the relaunch instruction for callers with no in-app path", () => {
    const message = elevationGuidance("windows");
    expect(message).not.toMatch(/approve just this one action now/i);
    expect(message).toMatch(/Close Arcane Uplink/);
  });

  it("never mentions an in-app prompt on a non-Windows platform", () => {
    for (const platform of ["linux", "macos", "unknown"] as const) {
      const message = elevationGuidance(platform, { inlineConsentAvailable: true });
      expect(message).not.toMatch(/approve just this one action/i);
      expect(message).not.toMatch(/Windows/);
    }
  });
});

/**
 * Platform scope. `ConsentGate::check` allows a Unix peer unconditionally
 * because the `Configure` tier already cost a polkit `auth_admin` check for
 * the same command, so adding a second, Windows-shaped prompt on Linux would
 * re-introduce the asymmetry review finding F4 closed - in the other
 * direction.
 */
describe("supportsInlineElevation", () => {
  it("is Windows-only", () => {
    expect(supportsInlineElevation("windows")).toBe(true);
    expect(supportsInlineElevation("linux")).toBe(false);
    expect(supportsInlineElevation("macos")).toBe(false);
    expect(supportsInlineElevation("unknown")).toBe(false);
  });
});
