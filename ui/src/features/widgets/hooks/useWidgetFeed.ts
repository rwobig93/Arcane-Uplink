import { useEffect, useState } from "react";

import { EMPTY_FEED, reduceFeed, reduceReplay } from "../lib/feed";
import type { WidgetFeedState } from "../lib/types";
import { WidgetsClient } from "../lib/widgetsClient";

/**
 * The shared resources broadcast (`widgets://feed`), seeded with what a
 * just-opened widget missed - the host's sparkline history seed and the last
 * snapshot - so it renders a full window at once. Never opens its own
 * subscription, and never calls the agent: the host does both.
 */
export function useWidgetFeed(): WidgetFeedState {
  const [feed, setFeed] = useState<WidgetFeedState>(EMPTY_FEED);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    WidgetsClient.onFeed((message) => {
      setFeed((state) => reduceFeed(state, message));
    }).then((fn) => {
      if (cancelled) fn();
      else unlisten = fn;
    });
    WidgetsClient.replayFeed()
      .then((messages) => {
        // Replayed messages lose to anything the live feed already delivered
        // while this call was in flight - see `reduceReplay`.
        if (!cancelled) setFeed((state) => messages.reduce(reduceReplay, state));
      })
      .catch(() => {});
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  return feed;
}
