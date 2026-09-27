import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";

import { currentPlatform } from "../../../app/ipc/client";
import { elevationGuidance, type ElevationOutcome } from "../../../app/ipc/elevation";
import {
  pillarClient,
  toPillarError,
  PillarRequestError,
  type PillarError,
} from "../../../app/ipc/pillars";
import type { generated } from "../../../app/ipc/pillars";
import { useInlineElevation } from "../../../app/ipc/useInlineElevation";
import { reachabilityCommands } from "../api/reachabilityClient";

type Target = generated.reachability.Target;

export interface TargetMutationResult {
  upsertTarget: (target: Target) => Promise<void>;
  removeTarget: (targetId: string) => Promise<void>;
  runNow: (targetId: string) => Promise<void>;
  /**
   * Retries a target save behind a fresh Windows consent prompt (item 19-8).
   * Only meaningful when [`elevationSupported`] is true; resolves once the
   * agent has accepted the save, and throws a [`TargetMutationError`]
   * describing what happened otherwise - a cancelled prompt included.
   */
  upsertTargetElevated: (target: Target) => Promise<void>;
  /** Whether this platform has an in-the-moment consent flow (Windows only). */
  elevationSupported: boolean;
  /** True while an elevated retry is in flight, including the UAC prompt. */
  elevating: boolean;
  pending: boolean;
  error: PillarError | null;
}

/**
 * Every `UpsertTarget`/`RunNow` refusal is the same `ConsentGate::check`
 * (`crates/uplink-collectors/src/reachability/consent.rs`) that classifies by
 * COMMAND NAME, not by `ProbeProtocol` - so it refuses ICMP, TCP, UDP/HTTP
 * and DNS targets identically. Appended to `elevationGuidance()`'s
 * who/why so a user who hit this on an ICMP target doesn't try another
 * protocol expecting it to work.
 */
const NOT_PROTOCOL_SPECIFIC =
  "This is not specific to ICMP - creating or running any target (TCP, HTTP, DNS, " +
  "or ICMP) is refused the same way, because the check runs on the create/run " +
  "command itself, not on which probe it uses.";

/**
 * Thrown by every mutation below in place of a bare `PillarRequestError`, so
 * `TargetFormModal` can show actionable guidance instead of the raw agent
 * string (item 19-5) without needing its own copy of the elevation-detection
 * logic `useConfigureCommand` already centralizes for other pillars.
 *
 * The presence of `elevationGuidance` is also item 19-8's trigger: it means
 * "this failure was the elevation gate", which is a typed signal rather than
 * a match on the agent's error text.
 */
export class TargetMutationError extends PillarRequestError {
  readonly elevationGuidance?: string;

  constructor(error: PillarError, elevationGuidance?: string) {
    super(error);
    this.name = "TargetMutationError";
    this.elevationGuidance = elevationGuidance;
  }
}

/**
 * Turns a non-`completed` elevation outcome into the error the form shows.
 *
 * `retryable` decides whether the elevation affordance stays on screen:
 * cancelling, an approval that arrived after the request expired, or a
 * transient failure can be retried, but a refusal by the helper, an
 * unsupported platform, or a refusal *by the agent after a successful
 * elevation* cannot - prompting again would only reach the same answer, and
 * offering it would be dishonest.
 */
function elevationFailure(outcome: Exclude<ElevationOutcome, { outcome: "completed" }>): {
  error: PillarError;
  retryable: boolean;
} {
  switch (outcome.outcome) {
    case "cancelled":
      return {
        error: {
          kind: "failed",
          message:
            "Windows elevation was cancelled, so nothing was changed. Your changes are still here.",
        },
        retryable: true,
      };
    case "agentRejected":
      return {
        error: { kind: "rejected", code: "Rejected", message: outcome.reason },
        retryable: false,
      };
    case "refused":
    case "unsupported":
      return { error: { kind: "failed", message: outcome.reason }, retryable: false };
    case "expired":
    case "failed":
      return { error: { kind: "failed", message: outcome.reason }, retryable: true };
  }
}

/**
 * Target CRUD (plan step 3) - `Configure`-tier commands, so these are
 * agent-only (the fallback only serves `Read`, see
 * item 2-11's tier guard); a rejection here
 * surfaces as `error`, not a silent no-op. Every mutation invalidates the
 * cached `Targets` read so the target manager and status board refetch.
 */
export function useTargetMutations(): TargetMutationResult {
  const queryClient = useQueryClient();
  const elevation = useInlineElevation();
  const [elevating, setElevating] = useState(false);
  const invalidate = () => queryClient.invalidateQueries({ queryKey: ["pillar", "reachability"] });

  const mutation = useMutation({
    mutationFn: (command: generated.reachability.Command) =>
      pillarClient.request("reachability", command),
    onSuccess: invalidate,
  });

  const guidanceFor = async () => {
    const platform = await currentPlatform().catch(() => "unknown" as const);
    return `${elevationGuidance(platform, { inlineConsentAvailable: elevation.supported })} ${NOT_PROTOCOL_SPECIFIC}`;
  };

  const run = async (command: generated.reachability.Command) => {
    try {
      await mutation.mutateAsync(command);
    } catch (error) {
      const pillarError = toPillarError(error);
      let guidance: string | undefined;
      if (pillarError.kind === "rejected" && pillarError.code === "PermissionDenied") {
        guidance = await guidanceFor();
      }
      throw new TargetMutationError(pillarError, guidance);
    }
  };

  /**
   * The in-the-moment path (item 19-8). Deliberately reachable only after the
   * ordinary save has already been refused by the elevation gate: the user
   * asked for a prompt when the action requires one, never up front.
   */
  const upsertTargetElevated = async (target: Target) => {
    setElevating(true);
    try {
      const outcome = await elevation.request(
        "reachability",
        reachabilityCommands.upsertTarget(target),
      );
      if (outcome.outcome === "completed") {
        await invalidate();
        return;
      }
      const { error, retryable } = elevationFailure(outcome);
      throw new TargetMutationError(error, retryable ? await guidanceFor() : undefined);
    } finally {
      setElevating(false);
    }
  };

  return {
    upsertTarget: (target) => run(reachabilityCommands.upsertTarget(target)),
    removeTarget: (targetId) => run(reachabilityCommands.removeTarget(targetId)),
    runNow: (targetId) => run(reachabilityCommands.runNow(targetId)),
    upsertTargetElevated,
    elevationSupported: elevation.supported,
    elevating,
    pending: mutation.isPending,
    error: mutation.error ? toPillarError(mutation.error) : null,
  };
}
