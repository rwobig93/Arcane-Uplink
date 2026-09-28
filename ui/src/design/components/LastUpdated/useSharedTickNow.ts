import { useSyncExternalStore } from "react";

/** How often mounted `LastUpdated` instances re-render their relative age. */
const TICK_MS = 1000;

/**
 * Module-level ticker (Decision 6): every mounted `LastUpdated` subscribes
 * here instead of starting its own `setInterval`, so N instances cost
 * exactly one interval, not N - this matters because the network page
 * (item 6-1) already pushes pillar updates every second, and a naive
 * per-instance timer would multiply that by however many `LastUpdated`s are
 * on screen. The interval itself only exists while at least one component
 * is subscribed, and is torn down the moment the last one unmounts.
 */
const listeners = new Set<() => void>();
let intervalId: ReturnType<typeof setInterval> | null = null;

/**
 * The value `getSnapshot` returns. `useSyncExternalStore` requires `getSnapshot`
 * to return the exact same (`Object.is`-equal) value between store
 * notifications - calling `Date.now()` fresh on every invocation violates that
 * (React calls `getSnapshot` more than once per render to check for tearing),
 * and once mounted rendering takes long enough for real wall-clock time to
 * cross a millisecond boundary between those calls, React treats the store as
 * perpetually "changed", forcing an unbroken chain of synchronous re-renders
 * until it hits the nested-update limit ("Maximum update depth exceeded").
 * Snapshotting `Date.now()` only here, once per tick, keeps `getSnapshot`
 * itself pure between ticks.
 */
let cachedNow = Date.now();

function subscribe(callback: () => void): () => void {
  listeners.add(callback);
  if (intervalId === null) {
    // Refresh immediately: `cachedNow` may be stale by however long it's
    // been since module import (or since the last listener unsubscribed),
    // not just since the last tick.
    cachedNow = Date.now();
    intervalId = setInterval(() => {
      cachedNow = Date.now();
      for (const listener of listeners) listener();
    }, TICK_MS);
  }
  return () => {
    listeners.delete(callback);
    if (listeners.size === 0 && intervalId !== null) {
      clearInterval(intervalId);
      intervalId = null;
    }
  };
}

function getSnapshot(): number {
  return cachedNow;
}

function getServerSnapshot(): number {
  return 0;
}

/**
 * Live "now" (ms), ticking once a second off the single shared interval
 * above. `useSyncExternalStore` scopes the resulting re-render to whichever
 * component calls this hook (i.e. `LastUpdated` itself), not the page
 * around it - mounting several `LastUpdated`s never re-renders anything
 * beyond each of those small components on every tick.
 */
export function useSharedTickNow(): number {
  return useSyncExternalStore(subscribe, getSnapshot, getServerSnapshot);
}
