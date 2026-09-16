import { useEffect } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";

import { agentStatus, onAgentStatus } from "../ipc/client";
import type { AgentStatus } from "../ipc/types";
import { useConnectionStatus } from "./connectionStatus";

export const agentStatusQueryKey = ["agent", "status"] as const;

/**
 * Query-cached agent status, kept fresh by `agent://status` push events
 * (see `ui/src-tauri/src/ipc/mod.rs`). Only attempts the initial
 * `agent_status` read while connected - it always fails with `NotConnected`
 * otherwise, which would just add noise to the query's error state during
 * degraded mode.
 */
export function useAgentStatus() {
  const queryClient = useQueryClient();
  const { data: connectionStatus } = useConnectionStatus();
  const connected = connectionStatus?.state === "connected";

  const query = useQuery({
    queryKey: agentStatusQueryKey,
    queryFn: agentStatus,
    enabled: connected,
  });

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    onAgentStatus((status: AgentStatus) => {
      queryClient.setQueryData(agentStatusQueryKey, status);
    }).then((fn) => {
      if (cancelled) fn();
      else unlisten = fn;
    });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [queryClient]);

  return query;
}
