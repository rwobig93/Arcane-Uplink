import type { PillarMessage, PillarState } from "./types";

export const IDLE_STATE: PillarState<never> = {
  loading: false,
  error: null,
  degraded: null,
  data: null,
  source: null,
};

export const LOADING_STATE: PillarState<never> = { ...IDLE_STATE, loading: true };

/** State after a bridge message; degraded and error states never keep stale data. */
export function stateFromMessage<Data>(message: PillarMessage<Data>): PillarState<Data> {
  switch (message.kind) {
    case "event":
      return { ...IDLE_STATE, data: message.data, source: message.source };
    case "degraded":
      return { ...IDLE_STATE, degraded: { reason: message.reason } };
    case "error":
      return { ...IDLE_STATE, error: message.error };
  }
}
