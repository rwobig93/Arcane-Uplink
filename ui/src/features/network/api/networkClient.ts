import { PillarRequestError, pillarClient } from "../../../app/ipc/pillars";
import type { generated } from "../../../app/ipc/pillars";

type Command = generated.network.Command;
type NetworkSettings = generated.network.NetworkSettings;
type Topic = generated.network.Topic;
type TimeRange = generated.query.TimeRange;

/**
 * Typed command/topic builders for the `network` pillar, kept separate from
 * the hooks that call them (`hooks/`) so the wire shape is defined once and
 * is trivially unit-testable. Mirrors `ui/src-tauri/src/ipc/pillars/mod.rs`
 * via `ui/src/app/ipc/pillars/generated/network`. Every command is
 * `Read`-tier except `setSettings` (Configure), used only by the Settings
 * page's live idle-threshold control (item 6-1).
 */
export const networkCommands = {
  live: (): Command => ({ Read: "Live" }),
  capabilities: (): Command => ({ Read: "Capabilities" }),
  settings: (): Command => ({ Read: "Settings" }),
  setSettings: (settings: NetworkSettings): Command => ({ Configure: { SetSettings: settings } }),
  flows: (appIdentityId: string | null, range: TimeRange, limit: number): Command => ({
    Read: { Flows: { query: { range, limit }, app_identity_id: appIdentityId } },
  }),
  trafficHistory: (appIdentityId: string | null, range: TimeRange, maxPoints: number): Command => ({
    Read: {
      TrafficHistory: { app_identity_id: appIdentityId, query: { range, max_points: maxPoints } },
    },
  }),
};

export const networkTopics = {
  live: (intervalMs: number): Topic => ({ Live: { interval_ms: intervalMs } }),
  activity: (): Topic => "Activity",
};

/** Default 1s live cadence per the plan step 2. */
export const LIVE_INTERVAL_MS = 1000;

type Response = generated.network.Response;
type ResponseKey = "Live" | "Flows" | "TrafficHistory" | "Capabilities" | "Settings";

/**
 * Narrows a `network` pillar `Response` (which includes the bare string
 * `"Ack"`) down to one tagged variant's payload, or `null` when the reply
 * is absent/a different variant - used by every read hook so `usePillarQuery`
 * results stay `Data | null` (never a stale/mismatched variant).
 */
export function pickResponse<V>(data: Response | null, key: ResponseKey): V | null {
  if (!data || typeof data !== "object" || !(key in data)) return null;
  return (data as Record<ResponseKey, V>)[key];
}

/**
 * The network pillar's settings surface. `SetSettings` replaces the whole
 * settings object, so callers change one field on the agent's current value
 * rather than sending a partial one. Rejections are rethrown in the tagged
 * shape `useConfigureCommand` turns into elevation guidance.
 */
export class NetworkSettingsClient {
  async save(settings: NetworkSettings): Promise<void> {
    let reply;
    try {
      reply = await pillarClient.request("network", networkCommands.setSettings(settings));
    } catch (error) {
      if (error instanceof PillarRequestError) throw error.error;
      throw error;
    }
    if (reply.status === "degraded") throw { kind: "failed", message: reply.reason };
    if (reply.data !== "Ack") {
      throw { kind: "failed", message: "The agent did not confirm the network settings." };
    }
  }
}

export const networkSettingsClient = new NetworkSettingsClient();
