import { useEffect } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";

import { ipcConnectionStatus, onConnectionStatus } from "../ipc/client";
import type { ConnectionStatus } from "../ipc/types";

export const connectionStatusQueryKey = ["ipc", "connection-status"] as const;

/**
 * Query-cached, event-kept-fresh connection status - see
 * `ui/src/app/store/index.ts` for the TanStack Query vs Zustand split.
 * Seeds from `ipc_connection_status` (works even if the agent is absent -
 * the command itself always resolves), then every
 * `ipc://connection-status` event is pushed into the cache directly rather
 * than triggering a refetch.
 */
export function useConnectionStatus() {
  const queryClient = useQueryClient();

  const query = useQuery({
    queryKey: connectionStatusQueryKey,
    queryFn: ipcConnectionStatus,
  });

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    onConnectionStatus((status: ConnectionStatus) => {
      queryClient.setQueryData(connectionStatusQueryKey, status);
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
