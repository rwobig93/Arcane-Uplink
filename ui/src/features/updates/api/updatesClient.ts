import { PillarRequestError, pillarClient } from "../../../app/ipc/pillars";
import type { generated } from "../../../app/ipc/pillars";

type Command = generated.updates.Command;
type Response = generated.updates.Response;
type Topic = generated.updates.Topic;
type UpdateSettings = generated.updates.UpdateSettings;
type UpdateStatus = generated.updates.UpdateStatus;

/**
 * Typed command builders for the `updates` pillar, kept separate from the
 * hooks that call them - mirrors `ui/src/features/alerts/api/alertsClient.ts`
 * and `ui/src/features/settings/localApiClient.ts`.
 */
export const updatesCommands = {
  status: (): Command => ({ Read: "Status" }),
  settings: (): Command => ({ Read: "Settings" }),
  checkNow: (): Command => ({ Configure: "CheckNow" }),
  setSettings: (settings: UpdateSettings): Command => ({ Configure: { SetSettings: settings } }),
  install: (version: string): Command => ({ Configure: { Install: { version } } }),
};

export const updatesTopics = {
  status: (): Topic => "Status",
};

type ResponseKey = "Status" | "Settings";

/**
 * Narrows an `updates` pillar `Response` down to one tagged variant's
 * payload, or `null` when the reply is absent/a different variant - mirrors
 * `pickAlertsResponse`/`pickLocalApiView`.
 */
export function pickUpdatesResponse<V>(data: Response | null, key: ResponseKey): V | null {
  if (!data || typeof data !== "object" || !(key in data)) return null;
  return (data as Record<ResponseKey, V>)[key];
}

/**
 * The `updates` pillar's `Configure` control surface. Every mutating call
 * rethrows `PillarError` in the tagged shape `useConfigureCommand` already
 * translates into elevation guidance - `CheckNow`, `Install` (item 12-7: the
 * agent only installs the latest newer signed release) and a `SetSettings`
 * with `auto_update` off need no elevation on Windows, but enabling
 * `auto_update` does (item 12-2), and Linux prompts via polkit for any of
 * them, so the UI must surface a refusal rather than fail silently.
 */
export class UpdatesClient {
  /** Runs an immediate check and answers the resulting status. */
  async checkNow(): Promise<UpdateStatus> {
    const response = await this.request(updatesCommands.checkNow());
    const status = pickUpdatesResponse<UpdateStatus>(response, "Status");
    if (!status) throw { kind: "failed", message: "The agent did not report update status." };
    return status;
  }

  /** Persists update settings and answers the stored (defaulted) value. */
  async setSettings(settings: UpdateSettings): Promise<UpdateSettings> {
    const response = await this.request(updatesCommands.setSettings(settings));
    const stored = pickUpdatesResponse<UpdateSettings>(response, "Settings");
    if (!stored) throw { kind: "failed", message: "The agent did not report the update settings." };
    return stored;
  }

  /** Installs a checked release; answers the resulting status. */
  async install(version: string): Promise<UpdateStatus> {
    const response = await this.request(updatesCommands.install(version));
    const status = pickUpdatesResponse<UpdateStatus>(response, "Status");
    if (!status) throw { kind: "failed", message: "The agent did not report update status." };
    return status;
  }

  private async request(command: Command): Promise<Response> {
    let reply;
    try {
      reply = await pillarClient.request("updates", command);
    } catch (error) {
      // `PillarError` and `IpcCommandError` share the tagged shape
      // `useConfigureCommand` understands, so unwrapping keeps the shared
      // PermissionDenied/elevation flow instead of a bespoke error path.
      if (error instanceof PillarRequestError) throw error.error;
      throw error;
    }
    if (reply.status === "degraded") {
      throw { kind: "failed", message: reply.reason };
    }
    return reply.data;
  }
}

export const updatesClient = new UpdatesClient();
