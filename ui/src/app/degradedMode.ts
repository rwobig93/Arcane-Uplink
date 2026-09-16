import type { ConnectionStatus, Platform } from "./ipc/types";

/**
 * Degraded-mode derivation, kept as a pure function of the connection
 * status so it's unit-testable without mounting the app (plan step 5 /
 * `temp/todo/1-5-app-shell-tray-settings.md` "Tests: vitest for
 * degraded-mode state machine"). The UI is degraded exactly when there is
 * no live agent connection - `connecting` counts as degraded too, since the
 * banner and every route's empty-state guidance should already be showing
 * before the first successful connect, not just after a drop.
 */
export interface DegradedModeInfo {
  degraded: boolean;
  /** `null` while connected - nothing to explain. */
  reason: "connecting" | "disconnected" | null;
  /** Present only for `disconnected`, when the agent reported why it dropped. */
  lastError: string | null;
}

export function deriveDegradedMode(status: ConnectionStatus): DegradedModeInfo {
  switch (status.state) {
    case "connected":
      return { degraded: false, reason: null, lastError: null };
    case "connecting":
      return { degraded: true, reason: "connecting", lastError: null };
    case "disconnected":
      return { degraded: true, reason: "disconnected", lastError: status.lastError };
  }
}

/** OS-specific "install/start the agent" guidance for the degraded banner and Settings. */
export function agentInstallGuidance(platform: Platform): string {
  switch (platform) {
    case "windows":
      return (
        "Install Arcane Uplink's agent as a Windows service (see the installer or " +
        "run the agent's service-install command), then start the 'Arcane Uplink Agent' " +
        "service from services.msc or `Start-Service`."
      );
    case "linux":
      return (
        "Install the agent's systemd unit and polkit policy (see " +
        "crates/uplink-agent/dist/linux), then run " +
        "`sudo systemctl enable --now uplink-agent`."
      );
    case "macos":
      return "Install and start the Arcane Uplink agent for your platform, then reopen this app.";
    default:
      return "Install and start the Arcane Uplink agent, then reopen this app.";
  }
}
