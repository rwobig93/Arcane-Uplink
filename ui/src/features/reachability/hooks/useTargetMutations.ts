import { useMutation, useQueryClient } from "@tanstack/react-query";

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
 * Target CRUD (plan step 3) - `Configure`-tier commands, so these are
 * agent-only (the fallback only serves `Read`, see
 * `temp/finished/2-11-ui-pillar-bridge.md`'s tier guard); a rejection here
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
      throw new PillarRequestError(toPillarError(error));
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
