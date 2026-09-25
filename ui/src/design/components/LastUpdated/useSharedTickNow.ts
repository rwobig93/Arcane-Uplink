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

function subscribe(callback: () => void): () => void {
  listeners.add(callback);
  if (intervalId === null) {
    intervalId = setInterval(() => {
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
  return Date.now();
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
