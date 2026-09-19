import { useEffect, useState } from "react";

import { EMPTY_FEED, reduceFeed } from "../lib/feed";
import type { WidgetFeedState } from "../lib/types";
import { WidgetsClient } from "../lib/widgetsClient";

/**
 * The shared resources broadcast (`widgets://feed`), seeded with the last
 * message so a new widget renders at once. Never opens its own subscription.
 */
export function useWidgetFeed(): WidgetFeedState {
  const [feed, setFeed] = useState<WidgetFeedState>(EMPTY_FEED);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    let live = false;
    WidgetsClient.onFeed((message) => {
      live = true;
      setFeed((state) => reduceFeed(state, message));
    }).then((fn) => {
      if (cancelled) fn();
      else unlisten = fn;
    });
    WidgetsClient.latestFeed()
      .then((message) => {
        if (!cancelled && !live && message) setFeed((state) => reduceFeed(state, message));
      })
      .catch(() => {});
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  return feed;
}
