import { useEffect } from "react";
import { useQuery } from "@tanstack/react-query";

import { pillarClient, toPillarError } from "./PillarClient";
import type { PillarName, PillarState, PillarTypes } from "./types";

export interface UsePillarQueryOptions {
  enabled?: boolean;
}

export interface UsePillarQueryResult<Data> extends PillarState<Data> {
  refetch: () => void;
}

/**
 * Tauri's real `listen()` unlisten function is `async` internally, so a
 * teardown-time failure (e.g. the mocked event-plugin internals already
 * being cleared in tests) surfaces as a promise rejection rather than a
 * synchronous throw - best-effort cleanup, so it's swallowed either way.
 */
function safeUnlisten(fn: (() => void) | undefined): void {
  if (!fn) return;
  try {
    void Promise.resolve(fn()).catch(() => undefined);
  } catch {
    // ignore - cleanup is best-effort and must never throw on unmount
  }
}

/**
 * One pillar command through TanStack Query (key `["pillar", pillar, command]`),
 * refetched whenever the bridge switches between agent and fallback.
 * `degraded` is set and `data` is `null` when the active route cannot serve it.
 */
export function usePillarQuery<P extends PillarName>(
  pillar: P,
  command: PillarTypes[P]["command"],
  { enabled = true }: UsePillarQueryOptions = {},
): UsePillarQueryResult<PillarTypes[P]["response"]> {
  const query = useQuery({
    queryKey: ["pillar", pillar, command],
    queryFn: () => pillarClient.request(pillar, command),
    enabled,
    retry: false,
  });
  const { refetch } = query;

  useEffect(() => {
    if (!enabled) return;
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    void pillarClient
      .onModeChange(() => void refetch())
      .then((fn) => {
        if (cancelled) safeUnlisten(fn);
        else unlisten = fn;
      });
    return () => {
      cancelled = true;
      safeUnlisten(unlisten);
    };
  }, [enabled, refetch]);

  const reply = query.data;
  const ok = reply?.status === "ok";
  return {
    loading: enabled && query.isPending,
    error: query.error === null ? null : toPillarError(query.error),
    degraded: reply?.status === "degraded" ? { reason: reply.reason } : null,
    data: ok ? reply.data : null,
    source: ok ? reply.source : null,
    // `dataUpdatedAt` is TanStack Query's own "when did this resolve"
    // timestamp (Decision 4) - reading it here means this object updates
    // whenever a fresh reply lands, with no second `Date.now()` call to
    // drift from what TanStack itself considers fresh. `0` means "never
    // fetched"; matches `data`'s own null-while-unknown rule by only
    // stamping a receive time when there is data to receive it for.
    receivedAtMs: ok && query.dataUpdatedAt > 0 ? query.dataUpdatedAt : null,
    refetch: () => void refetch(),
  };
}
