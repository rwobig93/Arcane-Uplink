import { invoke } from "@tauri-apps/api/core";

import type { Platform } from "./types";

/**
 * Guidance shown when a `Configure`-tier IPC command comes back
 * `PermissionDenied`, per `docs/architecture/contracts.md` "Configure
 * operations ... must prompt for elevation/polkit authorization where the
 * platform requires it".
 *
 * Windows: the agent enforces this by impersonating the CONNECTING CLIENT
 * over the named pipe (`query_pipe_client` in
 * `crates/uplink-proto/src/transport/windows.rs`) and checking whether that
 * impersonated token is an administrator (`ConsentGate::check` in
 * `crates/uplink-collectors/src/reachability/consent.rs`, shared by every
 * pillar's `Egress`-classified `Configure` command). That token belongs to
 * whatever process opened the pipe - this app - never to the agent. Running
 * the agent elevated, or installing/starting it as a service, changes
 * nothing here: the agent already runs elevated (as `LocalSystem`) and the
 * check still fails, because it was never the agent's token being asked.
 */
const WINDOWS_WHY =
  "This requires Arcane Uplink itself - the app you're using right now - " +
  "to be running as an administrator, not the agent. Running the agent " +
  "elevated, or installing/starting it as a Windows service, has no effect " +
  "here: the check inspects this app's own token, not the agent's. It is " +
  "deliberate - this action makes the agent send or probe on your behalf, " +
  "so Windows requires the app that asked for it to be elevated too. ";

/** Windows, with no in-app consent path for this action (item 19-5's copy). */
const WINDOWS_RELAUNCH =
  'Close Arcane Uplink, relaunch it with "Run as administrator", and try again.';

/**
 * Windows, where this action *does* have an in-app consent path (item 19-8).
 * The relaunch route still works and is still named, because approving one
 * prompt per action is the wrong trade for someone about to add ten targets.
 */
const WINDOWS_INLINE =
  "You can approve just this one action now: Windows will ask for your " +
  "confirmation, and nothing else changes. If you have several changes to " +
  'make, close Arcane Uplink and relaunch it with "Run as administrator" ' +
  "instead so you are only asked once.";

export interface ElevationGuidanceOptions {
  /**
   * Whether the caller is also offering the in-the-moment consent button
   * (item 19-8). Only ever true on Windows, and only for an action on the
   * elevated helper's allow-list - the rest of the app still gets the
   * relaunch instruction, which is the only route available to it.
   */
  inlineConsentAvailable?: boolean;
}

export function elevationGuidance(
  platform: Platform,
  options: ElevationGuidanceOptions = {},
): string {
  switch (platform) {
    case "windows":
      return WINDOWS_WHY + (options.inlineConsentAvailable ? WINDOWS_INLINE : WINDOWS_RELAUNCH);
    case "linux":
      return (
        "This change requires authorization via polkit (action " +
        "'dev.arcaneuplink.configure'). If no authentication dialog appeared, " +
        "make sure a polkit authentication agent is running (e.g. " +
        "polkit-gnome-authentication-agent-1 or the KDE equivalent) and that " +
        "the agent service/policy files are installed, then try again."
      );
    case "macos":
      return "This change requires elevated privileges. Restart the agent with sufficient privileges and try again.";
    default:
      return "This change requires elevated privileges that were not granted. Check the agent's authorization configuration and try again.";
  }
}

/**
 * Whether this platform has an in-the-moment consent flow at all (item 19-8).
 *
 * **Windows only, by design.** On Linux the `Configure` tier already costs a
 * polkit `auth_admin` check evaluated per request, and `ConsentGate::check`
 * deliberately always allows a Unix peer - so there is nothing to add, and a
 * second, Windows-shaped prompt would re-introduce the asymmetry review
 * finding F4 closed, in the other direction. Linux users must never see this
 * affordance.
 */
export function supportsInlineElevation(platform: Platform): boolean {
  return platform === "windows";
}

/**
 * The outcome of one in-the-moment elevation attempt. Mirrors
 * `ElevationOutcome` in `ui/src-tauri/src/elevation/mod.rs`
 * (`#[serde(tag = "outcome", rename_all = "camelCase")]`).
 *
 * Every case is distinct because the UI must report each honestly: a
 * cancelled prompt is not a failure and must leave the user exactly where
 * they were, `agentRejected` means the elevation *worked* - retrying it
 * would only prompt again for the same refusal - and `expired` means the
 * approval simply came too late, which is worth retrying and must not be
 * dressed up as a security refusal.
 */
export type ElevationOutcome =
  | { outcome: "completed" }
  | { outcome: "cancelled" }
  | { outcome: "unsupported"; reason: string }
  | { outcome: "refused"; reason: string }
  | { outcome: "expired"; reason: string }
  | { outcome: "agentRejected"; reason: string }
  | { outcome: "failed"; reason: string };

/**
 * Asks the host to perform one `Configure` command behind a fresh Windows
 * consent prompt (item 19-8).
 *
 * One prompt performs one action: nothing is cached and nothing is reused,
 * so calling this twice asks twice. The host refuses any command outside the
 * allow-list it mirrors from the elevated helper, and the elevated helper
 * itself - which is the actual security boundary - re-checks everything from
 * the decoded payload.
 *
 * Main-window only: `capabilities/default.json` grants this command to
 * `main` alone and `scope::require_main` refuses a widget label again at
 * runtime (`ui/src-tauri/tests/command_acl.rs`).
 */
export function elevatedPillarRequest(pillar: string, command: unknown): Promise<ElevationOutcome> {
  return invoke<ElevationOutcome>("elevated_pillar_request", { pillar, command });
}
