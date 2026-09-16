import type { generated } from "../../../app/ipc/pillars";

type Command = generated.network.Command;
type Topic = generated.network.Topic;
type TimeRange = generated.query.TimeRange;

/**
 * Typed command/topic builders for the `network` pillar, kept separate from
 * the hooks that call them (`hooks/`) so the wire shape is defined once and
 * is trivially unit-testable. Mirrors `ui/src-tauri/src/ipc/pillars/mod.rs`
 * via `ui/src/app/ipc/pillars/generated/network`. Every command is
 * `Read`-tier (this feature is monitoring-only, per the plan's out-of-scope
 * note - no `Configure`/`Act` commands are issued).
 */
export const networkCommands = {
  live: (): Command => ({ Read: "Live" }),
  capabilities: (): Command => ({ Read: "Capabilities" }),
  settings: (): Command => ({ Read: "Settings" }),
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
