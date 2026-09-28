import { useState } from "react";

import type { PillarMessage, PillarState, RouteMode } from "./types";

export const IDLE_STATE: PillarState<never> = {
  loading: false,
  error: null,
  degraded: null,
  data: null,
  source: null,
  receivedAtMs: null,
};

export const LOADING_STATE: PillarState<never> = { ...IDLE_STATE, loading: true };

/**
 * State after a bridge message; degraded and error states never keep stale
 * data, and never stamp a receive time - `receivedAtMs` is `Date.now()`
 * exactly when real data arrived (the `"event"` branch), matching `data`'s
 * own null-while-unknown rule. This is the single place a subscription-path
 * receive time is stamped (see `usePillarSubscription`'s `update` closure,
 * which just forwards this result).
 */
export function stateFromMessage<Data>(message: PillarMessage<Data>): PillarState<Data> {
  switch (message.kind) {
    case "event":
      return {
        ...IDLE_STATE,
        data: message.data,
        source: message.source,
        receivedAtMs: Date.now(),
      };
    case "degraded":
      return { ...IDLE_STATE, degraded: { reason: message.reason } };
    case "error":
      return { ...IDLE_STATE, error: message.error };
  }
}

/**
 * A pillar state that may carry the last good value through a hiccup.
 * `stale` is `true` exactly when `data` is that retained value rather than
 * something the current route just served; `degraded`/`error` then say why.
 */
export interface RetainedPillarState<Data> extends PillarState<Data> {
  stale: boolean;
}

/** The last value a route served, kept for {@link retainLastGood}. */
export interface LastGood<Data> {
  data: Data;
  source: RouteMode | null;
  receivedAtMs: number | null;
}

/**
 * Opt-in "stale while degraded" for views where a brief degraded or error
 * message must not blank the screen (the network live view, item 6-1).
 * Fresh data always wins; a degraded, error or loading (resubscribe) state
 * with no data keeps `previous` and is marked stale (item 20-4). Idle - the
 * subscription is disabled - keeps nothing.
 *
 * Deliberately not applied inside {@link stateFromMessage}: other pillars
 * promise "`data` is `null` while degraded, never a stale value".
 */
export function retainLastGood<Data>(
  previous: LastGood<Data> | null,
  next: PillarState<Data>,
): RetainedPillarState<Data> {
  if (next.data !== null) return { ...next, stale: false };
  if (previous !== null && (next.degraded !== null || next.error !== null || next.loading)) {
    return {
      ...next,
      data: previous.data,
      source: previous.source,
      receivedAtMs: previous.receivedAtMs,
      stale: true,
    };
  }
  return { ...next, stale: false };
}

/**
 * Hook form of {@link retainLastGood}. The retained value is dropped when
 * `resetKey` changes - pass the topic (or anything else that makes old data
 * meaningless) so a topic change or an explicit reset clears it.
 */
export function useRetainedPillarState<Data>(
  state: PillarState<Data>,
  resetKey: string,
): RetainedPillarState<Data> {
  const [kept, setKept] = useState<(LastGood<Data> & { key: string }) | null>(null);
  if (
    state.data !== null &&
    (kept === null ||
      kept.key !== resetKey ||
      kept.data !== state.data ||
      kept.source !== state.source)
  ) {
    // Adjusting state while rendering (React's "storing information from
    // previous renders" pattern): the retained value tracks every fresh one.
    setKept({
      key: resetKey,
      data: state.data,
      source: state.source,
      receivedAtMs: state.receivedAtMs,
    });
  }
  return retainLastGood(kept !== null && kept.key === resetKey ? kept : null, state);
}
