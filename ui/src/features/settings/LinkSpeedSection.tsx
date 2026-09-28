import { useState } from "react";
import { useQueryClient } from "@tanstack/react-query";

import { Badge, Panel } from "../../design";
import { usePillarQuery, type generated } from "../../app/ipc/pillars";
import { useConfigureCommand } from "../../app/ipc/useConfigureCommand";
import {
  pickResourcesResponse,
  resourcesCommands,
  resourcesSettingsClient,
} from "./resourcesClient";

type InterfaceStats = generated.resources.InterfaceStats;
type LinkSpeedSource = generated.resources.LinkSpeedSource;
type ResourceSettings = generated.resources.ResourceSettings;
type ResourceSnapshot = generated.resources.ResourceSnapshot;

const BPS_PER_MBPS = 1_000_000;

function formatMbps(bps: number): string {
  return `${(bps / BPS_PER_MBPS).toLocaleString(undefined, { maximumFractionDigits: 3 })} Mbps`;
}

const SOURCE_LABELS: Record<LinkSpeedSource, string> = {
  Override: "override",
  Reported: "reported",
  Default: "default",
};

function validateOverrideMbps(
  value: string,
): { valid: true; mbps: number } | { valid: false; error: string } {
  if (value.trim() === "") return { valid: false, error: "Enter a speed in Mbps." };
  const mbps = Number(value);
  if (!Number.isFinite(mbps) || mbps <= 0) {
    return { valid: false, error: "Must be a positive number of Mbps." };
  }
  return { valid: true, mbps };
}

interface LinkSpeedRowProps {
  iface: InterfaceStats;
  settings: ResourceSettings;
  onSaved: () => void;
}

/**
 * One interface's row: reported speed, an Mbps override input pre-filled
 * with the current override (if any), and the effective speed the agent is
 * actually using. `SetSettings` replaces the whole `ResourceSettings`, so
 * saving spreads the settings this row was rendered with and only touches
 * this interface's entry in `link_speed_overrides` (keyed by
 * `InterfaceStats.name`, per item 20-1's Outcome).
 */
function LinkSpeedRow({ iface, settings, onSaved }: LinkSpeedRowProps) {
  const overrideBps = settings.link_speed_overrides?.[iface.name] ?? null;
  const savedValue = overrideBps !== null ? String(overrideBps / BPS_PER_MBPS) : "";

  // `null` means "not edited yet - follow the agent's saved override".
  const [input, setInput] = useState<string | null>(null);
  const value = input ?? savedValue;
  const check = validateOverrideMbps(value);

  const { state, run: save } = useConfigureCommand(async (mbps: number | null) => {
    const overrides = { ...(settings.link_speed_overrides ?? {}) };
    if (mbps === null) {
      delete overrides[iface.name];
    } else {
      overrides[iface.name] = Math.round(mbps * BPS_PER_MBPS);
    }
    await resourcesSettingsClient.save({ ...settings, link_speed_overrides: overrides });
    setInput(null);
    onSaved();
  });

  const effective = iface.effective_link_speed;
  const pending = state.status === "pending";

  return (
    <tr>
      <td>
        {iface.name}
        {iface.is_primary && (
          <>
            {" "}
            <Badge tone="info">Primary</Badge>
          </>
        )}
      </td>
      <td>{iface.link_speed_bps != null ? formatMbps(iface.link_speed_bps) : "not reported"}</td>
      <td>
        <div className="au-settings-field--row">
          <input
            aria-label={`${iface.name} link speed override (Mbps)`}
            type="number"
            min={0}
            step="any"
            value={value}
            onChange={(e) => setInput(e.target.value)}
          />
          <button
            type="button"
            disabled={!check.valid || pending}
            onClick={() => void save(check.valid ? check.mbps : 0)}
          >
            {pending ? "Applying..." : "Apply"}
          </button>
          {overrideBps !== null && (
            <button type="button" disabled={pending} onClick={() => void save(null)}>
              Clear
            </button>
          )}
        </div>
        {!check.valid && value !== "" && <p className="au-settings-error">{check.error}</p>}
      </td>
      <td>
        {effective
          ? `${formatMbps(effective.bps)} (${SOURCE_LABELS[effective.source]})`
          : "unknown"}
      </td>
      <td>
        {state.status === "success" && <Badge tone="success">Saved</Badge>}
        {state.status === "error" && (
          <div className="au-settings-error">
            <Badge tone="danger">Failed</Badge>
            <p>{state.message}</p>
          </div>
        )}
      </td>
    </tr>
  );
}

/**
 * Per-interface link speed overrides (item 20-18). Interfaces with no
 * reported link speed default to 1 Gbps agent-side (item 20-1); this lets
 * that default - or any reported speed - be overridden per interface, which
 * is what the Overview network ring's utilisation is measured against.
 * Saves through the `resources` pillar's `link_speed_overrides` setting
 * (Configure tier, no elevation, agent-validated - see `resourcesClient.ts`).
 */
export function LinkSpeedSection() {
  const queryClient = useQueryClient();
  const snapshotQuery = usePillarQuery("resources", resourcesCommands.snapshot());
  const settingsQuery = usePillarQuery("resources", resourcesCommands.settings());
  const snapshot = pickResourcesResponse<ResourceSnapshot>(snapshotQuery.data, "Snapshot");
  const settings = pickResourcesResponse<ResourceSettings>(settingsQuery.data, "Settings");
  const degraded = snapshotQuery.degraded || settingsQuery.degraded;

  const onSaved = () => {
    void queryClient.invalidateQueries({
      queryKey: ["pillar", "resources", resourcesCommands.settings()],
    });
  };

  return (
    <Panel title="Link speed">
      <p className="au-settings-hint">
        Overrides the link speed the Overview network ring and history measure utilisation against.
        Clearing an override reverts to the reported speed, then the 1 Gbps default.
      </p>
      {degraded ? (
        <p className="au-settings-hint">Connect to the agent to change link speed overrides.</p>
      ) : !snapshot || !settings ? (
        <p className="au-settings-hint">Loading...</p>
      ) : snapshot.interfaces.length === 0 ? (
        <p className="au-settings-hint">No network interfaces reported.</p>
      ) : (
        <table className="au-settings-link-speed">
          <thead>
            <tr>
              <th>Interface</th>
              <th>Reported</th>
              <th>Override (Mbps)</th>
              <th>Effective</th>
              <th />
            </tr>
          </thead>
          <tbody>
            {snapshot.interfaces.map((iface) => (
              <LinkSpeedRow key={iface.name} iface={iface} settings={settings} onSaved={onSaved} />
            ))}
          </tbody>
        </table>
      )}
    </Panel>
  );
}
