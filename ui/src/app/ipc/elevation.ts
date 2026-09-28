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
 * `crates/uplink-collectors/src/reachability/consent.rs`). That token belongs
 * to whatever process opened the pipe - this app - never to the agent.
 * Running the agent elevated, or installing/starting it as a service, changes
 * nothing here: the agent already runs elevated (as `LocalSystem`) and the
 * check still fails, because it was never the agent's token being asked.
 *
 * Since item 20-13 only `Privileged` commands need this on Windows - the local
 * REST API, its token, and enabling automatic updates. Reachability targets
 * and alert channels are admitted for any signed-in user, so they never show
 * it.
 */
const WINDOWS_WHY =
  "This requires Arcane Uplink itself - the app you're using right now - " +
  "to be running as an administrator, not the agent. Running the agent " +
  "elevated, or installing/starting it as a Windows service, has no effect " +
  "here: the check inspects this app's own token, not the agent's. It is " +
  "deliberate - this changes a machine-wide setting of the privileged agent, " +
  "so Windows requires the app that asked for it to be elevated too. ";

const WINDOWS_RELAUNCH =
  'Close Arcane Uplink, relaunch it with "Run as administrator", and try again.';

export function elevationGuidance(platform: Platform): string {
  switch (platform) {
    case "windows":
      return WINDOWS_WHY + WINDOWS_RELAUNCH;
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
