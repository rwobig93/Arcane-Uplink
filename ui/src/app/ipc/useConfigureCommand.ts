import { useCallback, useState } from "react";

import { currentPlatform } from "./client";
import { elevationGuidance } from "./elevation";
import { toIpcCommandError } from "./client";

export type ConfigureCommandState =
  | { status: "idle" }
  | { status: "pending" }
  | { status: "success" }
  | { status: "error"; message: string; elevationGuidance?: string };

/**
 * Generic `Configure`-tier IPC action wrapper. Every Settings control that
 * writes through IPC (retention/sampling/notifier config, rule config, this
 * item's agent log-level control) should go through this rather than
 * catching `IpcCommandError` ad hoc, so `PermissionDenied` always surfaces
 * the same OS-appropriate elevation guidance instead of failing silently -
 * per `docs/architecture/contracts.md`'s Configure-tier requirement.
 */
export function useConfigureCommand<Args extends unknown[]>(
  action: (...args: Args) => Promise<void>,
): { state: ConfigureCommandState; run: (...args: Args) => Promise<void>; reset: () => void } {
  const [state, setState] = useState<ConfigureCommandState>({ status: "idle" });

  const run = useCallback(
    async (...args: Args) => {
      setState({ status: "pending" });
      try {
        await action(...args);
        setState({ status: "success" });
      } catch (rawError) {
        const error = toIpcCommandError(rawError);
        if (error.kind === "notConnected") {
          setState({
            status: "error",
            message: "Not connected to the agent. Start the agent and try again.",
          });
          return;
        }
        if (error.kind === "rejected" && error.code === "PermissionDenied") {
          const platform = await currentPlatform().catch(() => "unknown" as const);
          setState({
            status: "error",
            message: error.message || "Permission denied.",
            elevationGuidance: elevationGuidance(platform),
          });
          return;
        }
        setState({
          status: "error",
          message: error.kind === "rejected" ? error.message : error.message,
        });
      }
    },
    [action],
  );

  const reset = useCallback(() => setState({ status: "idle" }), []);

  return { state, run, reset };
}
