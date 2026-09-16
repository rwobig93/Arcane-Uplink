import { useEffect, useRef, useState } from "react";

import { usePillarSubscription, type generated } from "../../../app/ipc/pillars";
import { networkTopics } from "../api/networkClient";

type ActivityEvent = generated.network.ActivityEvent;

export interface NewAppConnectionEntry {
  key: string;
  event: Extract<ActivityEvent, { NewAppConnection: unknown }>["NewAppConnection"];
}

export interface UseNewAppFeedResult {
  entries: NewAppConnectionEntry[];
  /** Present (per the plan's Corrections: "The first-seen feed... is
   * agent-only") whenever the fallback is active and cannot serve this feed. */
  degradedReason: string | null;
  loading: boolean;
}

const MAX_FEED_ENTRIES = 100;

/**
 * "New app first seen" feed (plan step 8): a chronological list of
 * `ActivityEvent::NewAppConnection` events. Agent-only per the plan's
 * Corrections; the fallback route reports `degraded` for this topic, which
 * is surfaced as `degradedReason` rather than silently showing an empty list.
 */
export function useNewAppFeed(): UseNewAppFeedResult {
  const state = usePillarSubscription("network", networkTopics.activity());
  const [entries, setEntries] = useState<NewAppConnectionEntry[]>([]);
  const seenKeys = useRef(new Set<string>());

  useEffect(() => {
    const message = state.data;
    if (!message || !("Activity" in message)) return;
    const activity = message.Activity;
    if (!("NewAppConnection" in activity)) return;
    const payload = activity.NewAppConnection;
    const key = `${payload.app.app_identity_id}:${payload.remote.ip}:${payload.remote.port}:${payload.ts_unix_ms}`;
    if (seenKeys.current.has(key)) return;
    seenKeys.current.add(key);
    setEntries((prev) => [{ key, event: payload }, ...prev].slice(0, MAX_FEED_ENTRIES));
  }, [state.data]);

  return {
    entries,
    degradedReason: state.degraded?.reason ?? null,
    loading: state.loading,
  };
}
