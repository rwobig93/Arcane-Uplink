import { PillarRequestError, pillarClient } from "../../app/ipc/pillars";
import type { generated } from "../../app/ipc/pillars";

type Command = generated.agent.Command;
type Response = generated.agent.Response;
type LocalApiConfig = generated.agent.LocalApiConfig;
type LocalApiView = generated.agent.LocalApiView;

/**
 * Mirrors `uplink_proto::agent::DEFAULT_LOCAL_API_PORT`. Only used before the
 * agent's own view has loaded - once it has, its `config.port` wins.
 */
export const DEFAULT_LOCAL_API_PORT = 9713;

/**
 * Typed command builders for the `agent` pillar's local REST API surface,
 * kept separate from the components that call them - mirrors
 * `ui/src/features/alerts/api/alertsClient.ts`.
 */
export const agentCommands = {
  localApi: (): Command => ({ Read: "LocalApi" }),
  setLocalApi: (config: LocalApiConfig): Command => ({ Configure: { SetLocalApi: config } }),
  rotateLocalApiToken: (): Command => ({ Configure: "RotateLocalApiToken" }),
};

/**
 * The local REST API's control surface.
 *
 * Both mutating calls are `Configure`-tier *and* consent-gated in the agent
 * (enabling the API opens a listening socket in a privileged process, and
 * rotating mints the only credential guarding it - review finding F4), so
 * rejections are rethrown in the tagged shape `useConfigureCommand` already
 * translates into elevation guidance, exactly as `runAlertsConfigure` does.
 *
 * There is deliberately no `getToken`: the agent has no command that returns
 * a stored token, so this class has nothing to expose even if a caller asked.
 * [`rotateToken`] is the single moment a token value exists on this side.
 */
export class LocalApiClient {
  /** Enables/disables the API or changes its port; answers the new state. */
  async setConfig(config: LocalApiConfig): Promise<LocalApiView> {
    const response = await this.request(agentCommands.setLocalApi(config));
    const view = pickLocalApiView(response);
    if (!view) {
      // Never report success off an unexpected reply - the caller would show
      // "Applied" for a change that may not have happened.
      throw { kind: "failed", message: "The agent did not report the local API state." };
    }
    return view;
  }

  /**
   * Mints a fresh token and returns it **exactly once**. Any previous token
   * stops working. Callers must not persist the value - show it, let the user
   * copy it, then drop it.
   */
  async rotateToken(): Promise<string> {
    const response = await this.request(agentCommands.rotateLocalApiToken());
    if (typeof response === "object" && "LocalApiToken" in response) {
      return response.LocalApiToken;
    }
    throw { kind: "failed", message: "The agent did not return a new token." };
  }

  private async request(command: Command): Promise<Response> {
    let reply;
    try {
      reply = await pillarClient.request("agent", command);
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

export const localApiClient = new LocalApiClient();

/** Narrows an `agent` response to its `LocalApi` view, or `null`. */
export function pickLocalApiView(response: Response | null): LocalApiView | null {
  if (!response || typeof response !== "object" || !("LocalApi" in response)) return null;
  return response.LocalApi;
}

/**
 * A copy-pasteable example call. The token is **never** substituted in: the
 * agent cannot return a stored token, and this string is rendered whether or
 * not one was just minted, so it always carries a placeholder.
 */
export function exampleRequest(port: number): string {
  return `curl -H "Authorization: Bearer <your token>" http://127.0.0.1:${port}/v1/reachability`;
}
