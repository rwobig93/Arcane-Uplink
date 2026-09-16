import { Channel, invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

import type {
  PillarError,
  PillarMessage,
  PillarName,
  PillarReply,
  PillarTypes,
  RouteMode,
} from "./types";

export const EVENT_PILLAR_MODE = "pillar://mode";

/** Rejection thrown by [`PillarClient`]; `error` is the typed bridge error. */
export class PillarRequestError extends Error {
  readonly error: PillarError;

  constructor(error: PillarError) {
    super("message" in error ? error.message : error.kind);
    this.name = "PillarRequestError";
    this.error = error;
  }
}

/** Normalises anything the bridge rejects with into a [`PillarError`]. */
export function toPillarError(error: unknown): PillarError {
  if (error instanceof PillarRequestError) {
    return error.error;
  }
  if (
    typeof error === "object" &&
    error !== null &&
    "kind" in error &&
    typeof error.kind === "string"
  ) {
    return error as PillarError;
  }
  return { kind: "failed", message: error instanceof Error ? error.message : String(error) };
}

export interface PillarSubscription {
  readonly id: number;
  unsubscribe(): Promise<void>;
}

/** Typed access to every pillar through the Tauri bridge, agent or fallback. */
export class PillarClient {
  async request<P extends PillarName>(
    pillar: P,
    command: PillarTypes[P]["command"],
  ): Promise<PillarReply<PillarTypes[P]["response"]>> {
    try {
      return await invoke<PillarReply<PillarTypes[P]["response"]>>("pillar_request", {
        pillar,
        command,
      });
    } catch (error) {
      throw new PillarRequestError(toPillarError(error));
    }
  }

  async subscribe<P extends PillarName>(
    pillar: P,
    topic: PillarTypes[P]["topic"],
    onMessage: (message: PillarMessage<PillarTypes[P]["event"]>) => void,
  ): Promise<PillarSubscription> {
    const onEvent = new Channel<PillarMessage<PillarTypes[P]["event"]>>(onMessage);
    try {
      const id = await invoke<number>("pillar_subscribe", { pillar, topic, onEvent });
      return {
        id,
        unsubscribe: async () => {
          await invoke<boolean>("pillar_unsubscribe", { id });
        },
      };
    } catch (error) {
      throw new PillarRequestError(toPillarError(error));
    }
  }

  mode(): Promise<RouteMode> {
    return invoke<RouteMode>("pillar_mode");
  }

  onModeChange(handler: (mode: RouteMode) => void): Promise<UnlistenFn> {
    return listen<RouteMode>(EVENT_PILLAR_MODE, (event) => handler(event.payload));
  }
}

export const pillarClient = new PillarClient();
