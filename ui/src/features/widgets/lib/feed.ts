import type { WidgetFeedMessage, WidgetFeedState } from "./types";

export const EMPTY_FEED: WidgetFeedState = { snapshot: null, source: null, problem: null };

/** Folds one broadcast message into the state; degraded/error keep the last snapshot. */
export function reduceFeed(state: WidgetFeedState, message: WidgetFeedMessage): WidgetFeedState {
  switch (message.kind) {
    case "snapshot":
      return { snapshot: message.snapshot, source: message.source, problem: null };
    case "degraded":
      return { ...state, problem: message.reason };
    case "error":
      return { ...state, problem: message.message };
  }
}
