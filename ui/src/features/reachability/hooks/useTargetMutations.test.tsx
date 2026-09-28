import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { renderHook, waitFor } from "@testing-library/react";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { emptyTargetForm, targetFormToTarget } from "../lib/targetForm";
import { TargetMutationError, useTargetMutations } from "./useTargetMutations";

type Command = generated.reachability.Command;

function wrapper({ children }: { children: ReactNode }) {
  const client = new QueryClient();
  return <QueryClientProvider client={client}>{children}</QueryClientProvider>;
}

/**
 * Mocks the `reachability` pillar's `pillar_request` bridge call. `accepted`
 * acknowledges every `Configure` command, as the agent does for an
 * interactive Windows user since item 20-13; `denied` rejects it the way a
 * refusal that can still happen does (Linux polkit, a non-interactive
 * Windows token); `otherError` is an arbitrary non-permission failure.
 * `seen` records every host command the hook invoked.
 */
function mockReachabilityBridge(mode: "accepted" | "denied" | "otherError", seen: string[] = []) {
  mockIPC((cmd, rawArgs) => {
    seen.push(cmd);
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
            "this operation makes the agent send or probe on your behalf and requires an interactive signed-in user",
        };
      }
      if (mode === "otherError") {
        throw { kind: "rejected", code: "BadRequest", message: "invalid target" };
      }
    }
    return { status: "ok", source: "agent", data: "Ack" };
  });
}

afterEach(() => {
  clearMocks();
});

/**
 * Item 20-13: an interactive user adds and runs targets with no elevation,
 * so a save is a plain `pillar_request` and nothing ever reaches item 19-8's
 * `elevated_pillar_request` host command.
 */
describe("useTargetMutations - no elevation path (20-13)", () => {
  it("saves and runs a target with a plain request and never asks to elevate", async () => {
    const seen: string[] = [];
    mockReachabilityBridge("accepted", seen);
    const { result } = renderHook(() => useTargetMutations(), { wrapper });

    const target = { ...targetFormToTarget(emptyTargetForm()), id: "t-1", host: "example.test" };
    await result.current.upsertTarget(target);
    await result.current.runNow("t-1");

    expect(seen.filter((cmd) => cmd === "pillar_request")).toHaveLength(2);
    expect(seen).not.toContain("elevated_pillar_request");
    await waitFor(() => expect(result.current.error).toBeNull());
  });

  it("exposes no elevation affordance", () => {
    mockReachabilityBridge("accepted");
    const { result } = renderHook(() => useTargetMutations(), { wrapper });
    expect(Object.keys(result.current).sort()).toEqual(
      ["error", "pending", "removeTarget", "runNow", "upsertTarget"].sort(),
    );
  });
});

/**
 * Verifies item 19-5's second defect stays fixed: `useTargetMutations` used to
 * call the pillar client directly and let `PillarRequestError` propagate
 * bare, so `TargetFormModal` only ever saw the raw agent string. A
 * `PermissionDenied` that still happens must route through
 * `elevationGuidance()` exactly like every other `Configure`-tier control
 * (`useConfigureCommand`), and must name the app - never the agent - since
 * `ConsentGate::check` inspects the CONNECTING CLIENT's (the UI's)
 * impersonated token, not the agent's own.
 */
describe("useTargetMutations - permission guidance wiring (19-5)", () => {
  it("attaches app-naming guidance to a PermissionDenied upsert failure", async () => {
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
    expect(error.elevationGuidance).toMatch(/Arcane Uplink/);
    expect(error.elevationGuidance).not.toMatch(/run arcane uplink's agent as an administrator/i);
    expect(error.elevationGuidance).not.toMatch(/already runs elevated/i);
    expect(error.elevationGuidance).not.toMatch(/approve just this one action/i);
  });

  it("leaves other error kinds without guidance", async () => {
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

  it("also attaches guidance to a denied RunNow", async () => {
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
