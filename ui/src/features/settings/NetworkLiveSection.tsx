import { useState } from "react";
import { useQueryClient } from "@tanstack/react-query";

import { Badge, Panel } from "../../design";
import { usePillarQuery, type generated } from "../../app/ipc/pillars";
import { useConfigureCommand } from "../../app/ipc/useConfigureCommand";
import { networkCommands, networkSettingsClient, pickResponse } from "../network/api/networkClient";
import {
  DEFAULT_LIVE_IDLE_PRUNE_SECS,
  MAX_LIVE_IDLE_PRUNE_SECS,
  MIN_LIVE_IDLE_PRUNE_SECS,
  validateIdlePruneSecs,
} from "../network/lib/liveActivity";

type NetworkSettings = generated.network.NetworkSettings;

/**
 * Network live view idle threshold (item 6-1): an open connection that moves
 * nothing stays listed as "idle Ns" until it has been idle this long, then
 * leaves the live view. `SetSettings` replaces every network setting, so the
 * agent's current settings are loaded first and only this field changes.
 */
export function NetworkLiveSection() {
  const queryClient = useQueryClient();
  const { data, loading, degraded } = usePillarQuery("network", networkCommands.settings());
  const settings = pickResponse<NetworkSettings>(data, "Settings");

  // `null` means "not edited yet - follow the agent's value".
  const [input, setInput] = useState<string | null>(null);
  const saved = settings?.live_idle_prune_secs ?? DEFAULT_LIVE_IDLE_PRUNE_SECS;
  const value = input ?? String(saved);
  const check = validateIdlePruneSecs(Number(value));

  const { state, run: save } = useConfigureCommand(async () => {
    if (!settings) throw { kind: "failed", message: "Network settings have not loaded yet." };
    await networkSettingsClient.save({ ...settings, live_idle_prune_secs: Number(value) });
    setInput(null);
    void queryClient.invalidateQueries({
      queryKey: ["pillar", "network", networkCommands.settings()],
    });
  });

  return (
    <Panel title="Network live view">
      <p className="au-settings-hint">
        Open connections that stop moving data stay listed on the Network page with how long they
        have been idle. Once idle for longer than this, they are removed from the live view.
      </p>
      {degraded ? (
        <p className="au-settings-hint">Connect to the agent to change this setting.</p>
      ) : (
        <div className="au-settings-field">
          <label htmlFor="network-idle-prune">Remove idle connections after (seconds)</label>
          <div className="au-settings-field--row">
            <input
              id="network-idle-prune"
              type="number"
              min={MIN_LIVE_IDLE_PRUNE_SECS}
              max={MAX_LIVE_IDLE_PRUNE_SECS}
              value={value}
              onChange={(e) => setInput(e.target.value)}
            />
            <button
              type="button"
              disabled={!check.valid || !settings || state.status === "pending"}
              onClick={() => void save()}
            >
              {state.status === "pending" ? "Applying..." : "Apply"}
            </button>
            {loading && <span>Loading...</span>}
          </div>
          {!check.valid && <p className="au-settings-error">{check.error}</p>}
          {state.status === "success" && <Badge tone="success">Applied</Badge>}
          {state.status === "error" && (
            <div className="au-settings-error">
              <Badge tone="danger">Failed</Badge>
              <p>{state.message}</p>
              {state.elevationGuidance && <p>{state.elevationGuidance}</p>}
            </div>
          )}
        </div>
      )}
    </Panel>
  );
}
