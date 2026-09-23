import type { generated } from "../../../app/ipc/pillars";
import { useInstallUpdate } from "../hooks/useUpdatesActions";
import { useUpdateStatus } from "../hooks/useUpdateStatus";

type InstallState = generated.updates.InstallState;

/**
 * Sidebar footer row (item 12-5): "Update to vX.Y.Z" once the agent's
 * `UpdateStatus` (item 12-1) reports a newer release, then tracks the
 * agent-driven install state machine (`Downloading` -> `Installing` ->
 * `Failed`/idle-again). Renders nothing while unknown, equal, older, or
 * degraded (no fabricated "up to date" state) - `latest.update_available`
 * is the agent's own newer-than-`current` comparison, so this never
 * duplicates that logic client-side.
 *
 * `Install` is `Configure`-tier (item 12-7), so the unelevated desktop user
 * can click it; a refusal (a declined polkit prompt on Linux, a
 * non-interactive Windows token) comes back `PermissionDenied` and is
 * surfaced as the same guidance every other privileged control in the app
 * shows (`useConfigureCommand`), not a silent failure.
 */
export function SidebarUpdateFooter() {
  const { data: status } = useUpdateStatus();
  const { state: installState, run: install } = useInstallUpdate();

  const latest = status?.latest ?? null;
  if (!latest || !latest.update_available) return null;

  const version = latest.version;
  const agentInstall: InstallState = status?.install ?? "Idle";

  if (typeof agentInstall === "object" && "Downloading" in agentInstall) {
    return (
      <div className="au-sidebar__update" aria-live="polite">
        <p className="au-sidebar__update-label">
          Downloading v{agentInstall.Downloading.version}...
        </p>
        <progress className="au-sidebar__update-progress" aria-label="Downloading update" />
      </div>
    );
  }

  if (typeof agentInstall === "object" && "Installing" in agentInstall) {
    return (
      <div className="au-sidebar__update" aria-live="polite">
        <p className="au-sidebar__update-label">Installing v{agentInstall.Installing.version}...</p>
      </div>
    );
  }

  if (typeof agentInstall === "object" && "Failed" in agentInstall) {
    return (
      <div className="au-sidebar__update" aria-live="polite">
        <p className="au-sidebar__update-label">
          Update to v{agentInstall.Failed.version} failed: {agentInstall.Failed.reason}
        </p>
        <button type="button" onClick={() => void install(agentInstall.Failed.version)}>
          Retry
        </button>
      </div>
    );
  }

  return (
    <div className="au-sidebar__update" aria-live="polite">
      <button
        type="button"
        disabled={installState.status === "pending"}
        onClick={() => void install(version)}
      >
        {installState.status === "pending" ? "Starting..." : `Update to v${version}`}
      </button>
      {installState.status === "error" && (
        <p className="au-sidebar__update-error">
          {installState.message}
          {installState.elevationGuidance ? ` ${installState.elevationGuidance}` : ""}
        </p>
      )}
    </div>
  );
}
