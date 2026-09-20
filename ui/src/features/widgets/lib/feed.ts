import type { WidgetFeedMessage, WidgetFeedState } from "./types";

export const EMPTY_FEED: WidgetFeedState = {
  snapshot: null,
  source: null,
  problem: null,
  seed: null,
};

/** Folds one broadcast message into the state; degraded/error keep the last snapshot. */
export function reduceFeed(state: WidgetFeedState, message: WidgetFeedMessage): WidgetFeedState {
  switch (message.kind) {
    case "snapshot":
      return { ...state, snapshot: message.snapshot, source: message.source, problem: null };
    case "seed":
      return { ...state, seed: message.series };
    case "degraded":
      return { ...state, problem: message.reason };
    case "error":
      return { ...state, problem: message.message };
  }
}

/**
 * Folds one *replayed* message (what a just-opened widget missed, from
 * `widgets_feed_latest`) into the state. Replay races the live broadcast, so
 * anything the live feed has already delivered wins: a replayed snapshot is
 * older than a live one, and the seed is sent once either way.
 */
export function reduceReplay(state: WidgetFeedState, message: WidgetFeedMessage): WidgetFeedState {
  switch (message.kind) {
    case "snapshot":
      return state.snapshot === null ? reduceFeed(state, message) : state;
    case "seed":
      return state.seed === null ? reduceFeed(state, message) : state;
    default:
      return state.problem === null ? reduceFeed(state, message) : state;
  }
}
