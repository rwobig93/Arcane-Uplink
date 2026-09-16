import type { Platform } from "./types";

/**
 * Guidance shown when a `Configure`-tier IPC command comes back
 * `PermissionDenied`, per `docs/architecture/contracts.md` "Configure
 * operations ... must prompt for elevation/polkit authorization where the
 * platform requires it". The UI never triggers UAC/polkit itself - that
 * happens agent-side (Windows: Administrators-group check surfaced by the
 * agent; Linux: the polkit action `dev.arcaneuplink.configure`) - this only
 * explains, after the fact, what the user needs to do next.
 */
export function elevationGuidance(platform: Platform): string {
  switch (platform) {
    case "windows":
      return (
        "This change requires administrator privileges. Run Arcane Uplink's " +
        "agent as an administrator (or install/start it as a Windows service, " +
        "which already runs elevated), then try again."
      );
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
