import { PillarRequestError, pillarClient } from "../../app/ipc/pillars";
import type { generated } from "../../app/ipc/pillars";

type Command = generated.resources.Command;
type ResourceSettings = generated.resources.ResourceSettings;
type Response = generated.resources.Response;
type ResponseKey = "Snapshot" | "Series" | "History" | "Processes" | "Settings";

/**
 * Typed command builders for the `resources` pillar settings surface used by
 * Settings > Resources (`ResourcesSection.tsx`) and Settings > Network's
 * link speed section (`LinkSpeedSection.tsx`, item 20-18). Mirrors
 * `ui/src/features/network/api/networkClient.ts`'s pattern; kept here rather
 * than under `ui/src/features/resources/` since these two sections are the
 * only Settings consumers and that feature directory is owned by a
 * concurrent item (20-2).
 */
export const resourcesCommands = {
  snapshot: (): Command => ({ Read: "Snapshot" }),
  settings: (): Command => ({ Read: "Settings" }),
  setSettings: (settings: ResourceSettings): Command => ({ Configure: { SetSettings: settings } }),
};

/**
 * Narrows a `resources` pillar `Response` (which includes the bare string
 * `"Ack"`) down to one tagged variant's payload, or `null` when the reply is
 * absent/a different variant.
 */
export function pickResourcesResponse<V>(data: Response | null, key: ResponseKey): V | null {
  if (!data || typeof data !== "object" || !(key in data)) return null;
  return (data as Record<ResponseKey, V>)[key];
}

/**
 * The resources pillar's settings surface. `SetSettings` replaces the whole
 * settings object (Configure tier, not consent-gated - see item 20-1's
 * Outcome), so callers change one field on the agent's current value rather
 * than sending a partial one. Rejections (e.g. an invalid
 * `link_speed_overrides` entry, returned as `BadRequest`) are rethrown in
 * the tagged shape `useConfigureCommand` turns into an inline error.
 */
export class ResourcesSettingsClient {
  async save(settings: ResourceSettings): Promise<void> {
    let reply;
    try {
      reply = await pillarClient.request("resources", resourcesCommands.setSettings(settings));
    } catch (error) {
      if (error instanceof PillarRequestError) throw error.error;
      throw error;
    }
    if (reply.status === "degraded") throw { kind: "failed", message: reply.reason };
    if (reply.data !== "Ack") {
      throw { kind: "failed", message: "The agent did not confirm the resources settings." };
    }
  }
}

export const resourcesSettingsClient = new ResourcesSettingsClient();
