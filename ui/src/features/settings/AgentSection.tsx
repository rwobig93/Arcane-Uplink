import { useEffect, useState } from "react";

import { Badge, EmptyState, Panel, StatusGlyph } from "../../design";
import { agentInstallGuidance, deriveDegradedMode } from "../../app/degradedMode";
import { agentSetLogLevel, currentPlatform } from "../../app/ipc/client";
import type { CollectorHealth, LogLevel, Platform } from "../../app/ipc/types";
import { useConfigureCommand } from "../../app/ipc/useConfigureCommand";
import { useAgentStatus } from "../../app/store/agentStatus";
import { useConnectionStatus } from "../../app/store/connectionStatus";

const LOG_LEVELS: LogLevel[] = ["Error", "Warn", "Info", "Debug", "Trace"];

function healthTone(health: CollectorHealth): "success" | "warning" | "danger" | "info" {
  if (health === "Healthy") return "success";
  if (health === "Starting") return "info";
  if (typeof health === "object" && "Degraded" in health) return "warning";
  return "danger";
}

function healthLabel(health: CollectorHealth): string {
  if (health === "Healthy") return "Healthy";
  if (health === "Starting") return "Starting...";
  if (typeof health === "object" && "Degraded" in health)
    return `Degraded: ${health.Degraded.reason}`;
  if (typeof health === "object" && "Unavailable" in health)
    return `Unavailable: ${health.Unavailable.reason}`;
  return "Unknown";
}

/**
 * Agent status + degraded-mode install/start guidance, and a real
 * `Configure`-tier control (agent log level) demonstrating the
 * elevation/`PermissionDenied` guidance flow end to end - see
 * `useConfigureCommand`. Retention/sampling/notifier config aren't wired
 * here since their pillar IPC commands don't exist yet (see
 * `RetentionSamplingSection.tsx`).
 */
export function AgentSection() {
  const { data: connectionStatus } = useConnectionStatus();
  const { data: agentStatus } = useAgentStatus();
  const [platform, setPlatform] = useState<Platform>("unknown");
  const [logLevel, setLogLevel] = useState<LogLevel>("Info");
  const { state: saveState, run: saveLogLevel } = useConfigureCommand(agentSetLogLevel);

  useEffect(() => {
    currentPlatform()
      .then(setPlatform)
      .catch(() => setPlatform("unknown"));
  }, []);

  const degraded = connectionStatus ? deriveDegradedMode(connectionStatus) : null;

  return (
    <Panel title="Agent">
      {!degraded || !degraded.degraded ? (
        <>
          <div className="au-settings-field au-settings-field--row">
            <Badge tone="success">Connected</Badge>
            {agentStatus && (
              <span>
                v{agentStatus.agent_version} - {agentStatus.privilege_mode} - uptime{" "}
                {Math.floor(agentStatus.uptime_secs / 60)}m
              </span>
            )}
          </div>
          {agentStatus && agentStatus.collectors.length > 0 && (
            <ul className="au-settings-collector-list">
              {agentStatus.collectors.map((c) => (
                <li key={c.name}>
                  <StatusGlyph
                    tone={healthTone(c.health)}
                    label={`${c.name}: ${healthLabel(c.health)}`}
                    pulse={c.health === "Starting"}
                  />
                </li>
              ))}
            </ul>
          )}

          <div className="au-settings-field">
            <label htmlFor="log-level-select">Agent log level</label>
            <div className="au-settings-field--row">
              <select
                id="log-level-select"
                value={logLevel}
                onChange={(e) => setLogLevel(e.target.value as LogLevel)}
              >
                {LOG_LEVELS.map((level) => (
                  <option key={level} value={level}>
                    {level}
                  </option>
                ))}
              </select>
              <button
                type="button"
                disabled={saveState.status === "pending"}
                onClick={() => void saveLogLevel(logLevel)}
              >
                {saveState.status === "pending" ? "Applying..." : "Apply"}
              </button>
            </div>
            {saveState.status === "success" && <Badge tone="success">Applied</Badge>}
            {saveState.status === "error" && (
              <div className="au-settings-error">
                <Badge tone="danger">Failed</Badge>
                <p>{saveState.message}</p>
                {saveState.elevationGuidance && <p>{saveState.elevationGuidance}</p>}
              </div>
            )}
          </div>
        </>
      ) : (
        <EmptyState
          title={
            degraded.reason === "connecting" ? "Connecting to the agent..." : "Agent not connected"
          }
          description={
            degraded.reason === "connecting"
              ? "Agent status and Configure-tier settings become available once connected."
              : agentInstallGuidance(platform)
          }
        />
      )}
    </Panel>
  );
}
