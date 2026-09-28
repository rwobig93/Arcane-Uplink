import { useMutation, useQueryClient } from "@tanstack/react-query";

import { currentPlatform } from "../../../app/ipc/client";
import { elevationGuidance } from "../../../app/ipc/elevation";
import {
  pillarClient,
  toPillarError,
  PillarRequestError,
  type PillarError,
} from "../../../app/ipc/pillars";
import type { generated } from "../../../app/ipc/pillars";
import { reachabilityCommands } from "../api/reachabilityClient";

type Target = generated.reachability.Target;

export interface TargetMutationResult {
  upsertTarget: (target: Target) => Promise<void>;
  removeTarget: (targetId: string) => Promise<void>;
  runNow: (targetId: string) => Promise<void>;
  pending: boolean;
  error: PillarError | null;
}

/**
 * Thrown by every mutation below in place of a bare `PillarRequestError`, so
 * `TargetFormModal` can show actionable guidance instead of the raw agent
 * string (item 19-5), matching what `useConfigureCommand` does for every
 * other `Configure`-tier control.
 *
 * Since item 20-13 an interactive Windows user is never refused for these
 * commands, so `elevationGuidance` is set only for a `PermissionDenied` that
 * still happens: a Linux polkit refusal, or a non-interactive Windows token.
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
 * Target CRUD (plan step 3) - `Configure`-tier commands, so these are
 * agent-only (the fallback only serves `Read`, see
 * item 2-11's tier guard); a rejection here
 * surfaces as `error`, not a silent no-op. Every mutation invalidates the
 * cached `Targets` read so the target manager and status board refetch.
 */
export function useTargetMutations(): TargetMutationResult {
  const queryClient = useQueryClient();
  const invalidate = () => queryClient.invalidateQueries({ queryKey: ["pillar", "reachability"] });

  const mutation = useMutation({
    mutationFn: (command: generated.reachability.Command) =>
      pillarClient.request("reachability", command),
    onSuccess: invalidate,
  });

  const run = async (command: generated.reachability.Command) => {
    try {
      await mutation.mutateAsync(command);
    } catch (error) {
      const pillarError = toPillarError(error);
      let guidance: string | undefined;
      if (pillarError.kind === "rejected" && pillarError.code === "PermissionDenied") {
        const platform = await currentPlatform().catch(() => "unknown" as const);
        guidance = elevationGuidance(platform);
      }
      throw new TargetMutationError(pillarError, guidance);
    }
  };

  return {
    upsertTarget: (target) => run(reachabilityCommands.upsertTarget(target)),
    removeTarget: (targetId) => run(reachabilityCommands.removeTarget(targetId)),
    runNow: (targetId) => run(reachabilityCommands.runNow(targetId)),
    pending: mutation.isPending,
    error: mutation.error ? toPillarError(mutation.error) : null,
  };
}
