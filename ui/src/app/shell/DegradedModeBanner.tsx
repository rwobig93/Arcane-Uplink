import { useEffect, useState } from "react";
import { Link } from "react-router";

import { Badge } from "../../design";
import { agentInstallGuidance, deriveDegradedMode } from "../degradedMode";
import { currentPlatform } from "../ipc/client";
import type { Platform } from "../ipc/types";
import { useConnectionStatus } from "../store/connectionStatus";
import "./degradedModeBanner.css";

/**
 * Persistent banner shown whenever there's no live agent connection (plan
 * step 5). Every route keeps rendering its own content/empty-state
 * regardless - this never blocks or replaces the page, it just sits above
 * it, and links to Settings' Agent section for full install/start guidance
 * instead of duplicating it here.
 */
export function DegradedModeBanner() {
  const { data: status } = useConnectionStatus();
  const [platform, setPlatform] = useState<Platform>("unknown");

  useEffect(() => {
    currentPlatform()
      .then(setPlatform)
      .catch(() => setPlatform("unknown"));
  }, []);

  if (!status) return null;
  const info = deriveDegradedMode(status);
  if (!info.degraded) return null;

  const headline =
    info.reason === "connecting"
      ? "Connecting to the Arcane Uplink agent..."
      : "Agent not connected";

  return (
    <div className="au-degraded-banner" role="status">
      <Badge tone={info.reason === "connecting" ? "info" : "warning"}>
        {info.reason === "connecting" ? "Connecting" : "Degraded mode"}
      </Badge>
      <div className="au-degraded-banner__text">
        <strong>{headline}</strong>
        <span>
          {info.reason === "connecting"
            ? "Showing unprivileged data only until the connection is established."
            : `Showing unprivileged, best-effort data only. ${agentInstallGuidance(platform)}`}
        </span>
        {info.lastError && (
          <span className="au-degraded-banner__error">Last error: {info.lastError}</span>
        )}
      </div>
      {info.reason !== "connecting" && (
        <Link to="/settings" className="au-degraded-banner__action">
          Agent setup guidance
        </Link>
      )}
    </div>
  );
}
