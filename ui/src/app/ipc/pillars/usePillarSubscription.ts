import { useEffect, useState } from "react";

import { pillarClient, toPillarError, type PillarSubscription } from "./PillarClient";
import { IDLE_STATE, LOADING_STATE, stateFromMessage } from "./pillarState";
import type { PillarName, PillarState, PillarTypes } from "./types";

export interface UsePillarSubscriptionOptions {
  enabled?: boolean;
}

/**
 * Subscribes to a pillar topic while mounted. The bridge re-routes across
 * agent connect/disconnect, so the latest message decides `source`,
 * `degraded` and `data` (`null` while unknown).
 */
export function usePillarSubscription<P extends PillarName>(
  pillar: P,
  topic: PillarTypes[P]["topic"],
  { enabled = true }: UsePillarSubscriptionOptions = {},
): PillarState<PillarTypes[P]["event"]> {
  type EventData = PillarTypes[P]["event"];
  const topicJson = JSON.stringify(topic);
  const key = enabled ? `${pillar}:${topicJson}` : null;
  const [current, setCurrent] = useState<{ key: string | null; state: PillarState<EventData> }>({
    key: null,
    state: IDLE_STATE,
  });

  useEffect(() => {
    if (key === null) return;
    let active = true;
    let subscription: PillarSubscription | undefined;
    const update = (state: PillarState<EventData>) => {
      if (active) setCurrent({ key, state });
    };
    pillarClient
      .subscribe(pillar, JSON.parse(topicJson) as PillarTypes[P]["topic"], (message) =>
        update(stateFromMessage(message)),
      )
      .then((opened) => {
        if (active) subscription = opened;
        else void opened.unsubscribe().catch(() => undefined);
      })
      .catch((error: unknown) => update({ ...IDLE_STATE, error: toPillarError(error) }));
    return () => {
      active = false;
      void subscription?.unsubscribe().catch(() => undefined);
    };
  }, [key, pillar, topicJson]);

  if (key === null) return IDLE_STATE;
  return current.key === key ? current.state : LOADING_STATE;
}
