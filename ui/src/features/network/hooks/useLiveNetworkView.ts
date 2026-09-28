import { useState } from "react";

import { usePillarSubscription, type generated, type RouteMode } from "../../../app/ipc/pillars";
import {
  useRetainedPillarState,
  type LastGood,
  type RetainedPillarState,
} from "../../../app/ipc/pillars/pillarState";
import { networkTopics, LIVE_INTERVAL_MS } from "../api/networkClient";

type LiveView = generated.network.LiveView;

/**
 * How many empty live frames a newly switched-to source may publish before
 * its empty view is believed (item 20-4). A fresh fallback collector's first
 * tick is a valid but empty `LiveView`; two ticks is long enough for it to
 * see real traffic and short enough that a genuinely idle machine still
 * shows empty within a couple of seconds.
 */
export const SOURCE_FLIP_GRACE_TICKS = 2;

/** State carried between renders by {@link holdAcrossSourceFlip}. */
export interface SourceFlipHold {
  /** Hold is dropped when this changes (same key as the retained state). */
  key: string;
  /** The last fresh view actually shown. */
  settled: LastGood<LiveView>;
  /** Empty frames seen from a source other than `settled.source`. */
  pending: { source: RouteMode | null; frames: number; lastData: LiveView } | null;
}

function isEmptyView(view: LiveView): boolean {
  return view.apps.length === 0 && view.flows.length === 0;
}

function showSettled(
  next: RetainedPillarState<LiveView>,
  settled: LastGood<LiveView>,
): RetainedPillarState<LiveView> {
  return {
    ...next,
    data: settled.data,
    source: settled.source,
    receivedAtMs: settled.receivedAtMs,
    stale: true,
  };
}

/**
 * One render step of the source-flip hold. On an agent <-> fallback flip the
 * new source's empty frames are replaced by the last shown view (marked
 * stale) until it publishes a non-empty view or {@link SOURCE_FLIP_GRACE_TICKS}
 * empty frames have passed. Returns `hold` itself when nothing changed, so a
 * caller storing it in state does not loop.
 */
export function holdAcrossSourceFlip(
  hold: SourceFlipHold | null,
  next: RetainedPillarState<LiveView>,
  key: string,
): { hold: SourceFlipHold | null; view: RetainedPillarState<LiveView> } {
  const current = hold !== null && hold.key === key ? hold : null;
  if (next.data === null) return { hold: current, view: next };
  if (next.stale)
    return { hold: current, view: current ? showSettled(next, current.settled) : next };

  const data = next.data;
  const settle = (): SourceFlipHold =>
    current !== null && current.pending === null && current.settled.data === data
      ? current
      : {
          key,
          settled: { data, source: next.source, receivedAtMs: next.receivedAtMs },
          pending: null,
        };

  if (
    current === null ||
    next.source === current.settled.source ||
    !isEmptyView(data) ||
    isEmptyView(current.settled.data)
  ) {
    return { hold: settle(), view: next };
  }

  const pending = current.pending;
  const sameSource = pending !== null && pending.source === next.source;
  const sameFrame = sameSource && pending.lastData === data;
  const frames = sameSource ? pending.frames + (sameFrame ? 0 : 1) : 1;
  if (frames > SOURCE_FLIP_GRACE_TICKS) return { hold: settle(), view: next };
  return {
    hold: sameFrame
      ? current
      : { ...current, pending: { source: next.source, frames, lastData: data } },
    view: showSettled(next, current.settled),
  };
}

/**
 * 1s live per-app bandwidth summary + in-flight flows (plan step 2/3).
 * A degraded, error or resubscribe message keeps the last live view, marked
 * `stale`, instead of blanking the page (items 6-1, 20-4); an agent <->
 * fallback flip whose first frames are empty keeps it too, for up to
 * {@link SOURCE_FLIP_GRACE_TICKS} frames. Both are cleared when the topic
 * (interval) changes. `data` is `null` only while nothing has arrived yet -
 * callers must not zero-fill in that case (see `lib/degradedLabels.ts`).
 */
export function useLiveNetworkView(
  intervalMs: number = LIVE_INTERVAL_MS,
): RetainedPillarState<LiveView> {
  const key = `live:${intervalMs}`;
  const state = usePillarSubscription("network", networkTopics.live(intervalMs));
  const live = {
    ...state,
    data: state.data && "Live" in state.data ? state.data.Live : null,
  };
  const retained = useRetainedPillarState(live, key);
  const [hold, setHold] = useState<SourceFlipHold | null>(null);
  const step = holdAcrossSourceFlip(hold, retained, key);
  // Adjusting state while rendering, as `useRetainedPillarState` does; the
  // step returns `hold` unchanged once it has caught up, so this settles.
  if (step.hold !== hold) setHold(step.hold);
  return step.view;
}
