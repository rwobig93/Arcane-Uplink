import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { renderHook, waitFor } from "@testing-library/react";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { ElevationOutcome } from "../../../app/ipc/elevation";
import type { generated } from "../../../app/ipc/pillars";
import { reachabilityCommands } from "../api/reachabilityClient";
import { emptyTargetForm, targetFormToTarget } from "../lib/targetForm";
import { TargetMutationError, useTargetMutations } from "./useTargetMutations";

type Command = generated.reachability.Command;

function wrapper({ children }: { children: ReactNode }) {
  const client = new QueryClient();
  return <QueryClientProvider client={client}>{children}</QueryClientProvider>;
}

/**
 * Mocks the `reachability` pillar's `pillar_request` bridge call, rejecting
 * every `Configure` command the way the agent's `ConsentGate` does (item
 * 19-5) when `denied` is set, or with an arbitrary non-elevation failure
 * otherwise.
 */
function mockReachabilityBridge(mode: "denied" | "otherError") {
  mockIPC((cmd, rawArgs) => {
    if (cmd === "current_platform") return "windows";
    if (cmd !== "pillar_request") return undefined;
    const args = rawArgs as { pillar: string; command: Command };
    if (args.pillar !== "reachability") return { status: "degraded", reason: "not requested" };
    if ("Configure" in args.command) {
      if (mode === "denied") {
        throw {
          kind: "rejected",
          code: "PermissionDenied",
          message:
            "this operation makes the agent send or probe on your behalf and requires an elevated administrator token",
        };
      }
      throw { kind: "rejected", code: "BadRequest", message: "invalid target" };
    }
    return { status: "ok", source: "agent", data: "Ack" };
  });
}

afterEach(() => {
  clearMocks();
});

/**
 * Verifies item 19-5's second defect is fixed: `useTargetMutations` used to
 * call the pillar client directly and let `PillarRequestError` propagate
 * bare, so `TargetFormModal` only ever saw the raw agent string. It must now
 * route `PermissionDenied` through `elevationGuidance()` exactly like every
 * other `Configure`-tier control (`useConfigureCommand`), and must name the
 * app - never the agent - since `ConsentGate::check` inspects the
 * CONNECTING CLIENT's (the UI's) impersonated token, not the agent's own.
 */
describe("useTargetMutations - elevation guidance wiring (19-5)", () => {
  it("attaches app-naming elevation guidance to a PermissionDenied upsert failure", async () => {
    mockReachabilityBridge("denied");
    const { result } = renderHook(() => useTargetMutations(), { wrapper });

    const target = targetFormToTarget(emptyTargetForm());
    let caught: unknown;
    try {
      await result.current.upsertTarget(target);
    } catch (error) {
      caught = error;
    }

    expect(caught).toBeInstanceOf(TargetMutationError);
    const error = caught as TargetMutationError;
    expect(error.elevationGuidance).toBeDefined();
    // The defect being fixed: guidance must name the app, not the agent.
    expect(error.elevationGuidance).toMatch(/Arcane Uplink/);
    expect(error.elevationGuidance).not.toMatch(/run arcane uplink's agent as an administrator/i);
    expect(error.elevationGuidance).not.toMatch(/already runs elevated/i);
    // Not ICMP-specific: the user reported this against an ICMP target and
    // must not be led to believe another protocol would be treated
    // differently by the same command-name-based check.
    expect(error.elevationGuidance).toMatch(/not specific to ICMP/i);
    expect(error.elevationGuidance).toMatch(/TCP/);
    expect(error.elevationGuidance).toMatch(/DNS|HTTP/);
  });

  it("leaves other error kinds without elevation guidance", async () => {
    mockReachabilityBridge("otherError");
    const { result } = renderHook(() => useTargetMutations(), { wrapper });

    const target = targetFormToTarget(emptyTargetForm());
    let caught: unknown;
    try {
      await result.current.upsertTarget(target);
    } catch (error) {
      caught = error;
    }

    expect(caught).toBeInstanceOf(TargetMutationError);
    const error = caught as TargetMutationError;
    expect(error.elevationGuidance).toBeUndefined();
    expect(error.message).toBe("invalid target");
  });

  it("also attaches guidance to a denied RunNow (Egress, not just UpsertTarget)", async () => {
    mockReachabilityBridge("denied");
    const { result } = renderHook(() => useTargetMutations(), { wrapper });

    let caught: unknown;
    try {
      await result.current.runNow("target-1");
    } catch (error) {
      caught = error;
    }

    expect(caught).toBeInstanceOf(TargetMutationError);
    expect((caught as TargetMutationError).elevationGuidance).toMatch(/Arcane Uplink/);
    await waitFor(() => expect(result.current.pending).toBe(false));
  });
});

/**
 * Mocks the bridge plus item 19-8's host command. `platform` decides whether
 * the in-the-moment consent flow exists at all; `elevation` is what the host
 * reports back from the elevated helper's exit code.
 */
function mockElevationBridge(options: {
  platform: "windows" | "linux";
  elevation?: ElevationOutcome;
  onElevated?: (pillar: string, command: Command) => void;
}) {
  mockIPC((cmd, rawArgs) => {
    if (cmd === "current_platform") return options.platform;
    if (cmd === "elevated_pillar_request") {
      const args = rawArgs as { pillar: string; command: Command };
      options.onElevated?.(args.pillar, args.command);
      return options.elevation ?? { outcome: "completed" };
    }
    if (cmd !== "pillar_request") return undefined;
    throw {
      kind: "rejected",
      code: "PermissionDenied",
      message:
        "this operation makes the agent send or probe on your behalf and requires an elevated administrator token",
    };
  });
}

describe("useTargetMutations - in-the-moment elevation (19-8)", () => {
  /**
   * Linux already prompts per request at this exact boundary (polkit
   * `auth_admin`), and `ConsentGate::check` deliberately always allows a Unix
   * peer, so a second Windows-shaped prompt would re-introduce the asymmetry
   * review finding F4 closed. The affordance must never be advertised there.
   */
  it("is unsupported on Linux, so the affordance is never offered", async () => {
    mockElevationBridge({ platform: "linux" });
    const { result } = renderHook(() => useTargetMutations(), { wrapper });

    // Let the platform probe resolve before asserting it stayed false, so
    // this cannot pass merely because the effect has not run yet.
    await waitFor(() => expect(result.current.error).toBeNull());
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(result.current.elevationSupported).toBe(false);
  });

  it("is supported on Windows", async () => {
    mockElevationBridge({ platform: "windows" });
    const { result } = renderHook(() => useTargetMutations(), { wrapper });
    await waitFor(() => expect(result.current.elevationSupported).toBe(true));
  });

  it("sends the same UpsertTarget command the unelevated path would have sent", async () => {
    const seen: { pillar: string; command: Command }[] = [];
    mockElevationBridge({
      platform: "windows",
      onElevated: (pillar, command) => seen.push({ pillar, command }),
    });
    const { result } = renderHook(() => useTargetMutations(), { wrapper });
    await waitFor(() => expect(result.current.elevationSupported).toBe(true));

    const target = { ...targetFormToTarget(emptyTargetForm()), id: "t-1", host: "example.test" };
    await result.current.upsertTargetElevated(target);

    expect(seen).toHaveLength(1);
    expect(seen[0].pillar).toBe("reachability");
    expect(seen[0].command).toEqual(reachabilityCommands.upsertTarget(target));
  });

  it("refreshes the cached target list after a completed elevated save", async () => {
    mockElevationBridge({ platform: "windows", elevation: { outcome: "completed" } });
    const client = new QueryClient();
    const invalidate = vi.spyOn(client, "invalidateQueries");
    const { result } = renderHook(() => useTargetMutations(), {
      wrapper: ({ children }: { children: ReactNode }) => (
        <QueryClientProvider client={client}>{children}</QueryClientProvider>
      ),
    });
    await waitFor(() => expect(result.current.elevationSupported).toBe(true));

    await result.current.upsertTargetElevated(targetFormToTarget(emptyTargetForm()));

    expect(invalidate).toHaveBeenCalledWith({ queryKey: ["pillar", "reachability"] });
  });

  it("reports a cancelled prompt as a retryable failure, not a success", async () => {
    mockElevationBridge({ platform: "windows", elevation: { outcome: "cancelled" } });
    const { result } = renderHook(() => useTargetMutations(), { wrapper });
    await waitFor(() => expect(result.current.elevationSupported).toBe(true));

    let caught: unknown;
    try {
      await result.current.upsertTargetElevated(targetFormToTarget(emptyTargetForm()));
    } catch (error) {
      caught = error;
    }

    expect(caught).toBeInstanceOf(TargetMutationError);
    const error = caught as TargetMutationError;
    expect(error.message).toMatch(/cancelled/i);
    expect(error.message).toMatch(/nothing was changed/i);
    // Retryable, so the form keeps offering the prompt.
    expect(error.elevationGuidance).toBeDefined();
  });

  it("does not re-offer the prompt when the agent refused the elevated action", async () => {
    mockElevationBridge({
      platform: "windows",
      elevation: { outcome: "agentRejected", reason: "the agent refused the change" },
    });
    const { result } = renderHook(() => useTargetMutations(), { wrapper });
    await waitFor(() => expect(result.current.elevationSupported).toBe(true));

    let caught: unknown;
    try {
      await result.current.upsertTargetElevated(targetFormToTarget(emptyTargetForm()));
    } catch (error) {
      caught = error;
    }

    expect((caught as TargetMutationError).message).toMatch(/refused the change/);
    expect((caught as TargetMutationError).elevationGuidance).toBeUndefined();
  });

  /**
   * An approval that arrived after the request expired is a slow human, not
   * a security refusal: the copy must say so, and the affordance must stay
   * on screen because trying again is exactly what works.
   */
  it("re-offers the prompt when the approval arrived after the request expired", async () => {
    mockElevationBridge({
      platform: "windows",
      elevation: {
        outcome: "expired",
        reason: "the request expired before it was approved - try again.",
      },
    });
    const { result } = renderHook(() => useTargetMutations(), { wrapper });
    await waitFor(() => expect(result.current.elevationSupported).toBe(true));

    let caught: unknown;
    try {
      await result.current.upsertTargetElevated(targetFormToTarget(emptyTargetForm()));
    } catch (error) {
      caught = error;
    }

    const error = caught as TargetMutationError;
    expect(error).toBeInstanceOf(TargetMutationError);
    expect(error.message).toMatch(/expired/i);
    expect(error.message).not.toMatch(/fixed set of actions/i);
    expect(error.elevationGuidance).toBeDefined();
  });

  it("does not re-offer the prompt when the host refused the command outright", async () => {
    mockElevationBridge({
      platform: "windows",
      elevation: { outcome: "refused", reason: "not supported for this action" },
    });
    const { result } = renderHook(() => useTargetMutations(), { wrapper });
    await waitFor(() => expect(result.current.elevationSupported).toBe(true));

    await expect(
      result.current.upsertTargetElevated(targetFormToTarget(emptyTargetForm())),
    ).rejects.toThrow(/not supported for this action/);
  });

  /**
   * The Windows guidance shown alongside the offer must name the in-app
   * route; without the offer (Linux, or an unknown platform) it keeps 19-5's
   * relaunch instruction, which is the only route available there.
   */
  it("adapts the guidance copy to whether the prompt is actually on offer", async () => {
    mockElevationBridge({ platform: "windows" });
    const { result } = renderHook(() => useTargetMutations(), { wrapper });
    await waitFor(() => expect(result.current.elevationSupported).toBe(true));

    let caught: unknown;
    try {
      await result.current.upsertTarget(targetFormToTarget(emptyTargetForm()));
    } catch (error) {
      caught = error;
    }
    const guidance = (caught as TargetMutationError).elevationGuidance ?? "";
    expect(guidance).toMatch(/approve just this one action now/i);
    expect(guidance).toMatch(/not specific to ICMP/i);
  });
});
