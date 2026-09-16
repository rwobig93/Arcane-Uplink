import { useState } from "react";

import { Badge, Panel } from "../../design";
import { validateRetentionDays, validateSamplingIntervalMs } from "./validation";

/**
 * Retention window + sampling interval. **Not yet wired to an IPC command**:
 * `crates/uplink-store` (item 1-2) owns retention policy and no pillar
 * exposes a `Configure` command for it yet (see
 * `docs/architecture/contracts.md`'s per-pillar contract table) - per the
 * plan's "Out of scope: Actual collector data pipelines" and "keep
 * placeholder content honest about what's wired vs stubbed", this is a
 * local preference only, with the same validation the future Configure
 * command will enforce, until a pillar exposes the real setting.
 */
export function RetentionSamplingSection() {
  const [retentionDays, setRetentionDays] = useState(30);
  const [samplingIntervalMs, setSamplingIntervalMs] = useState(1000);

  const retention = validateRetentionDays(retentionDays);
  const sampling = validateSamplingIntervalMs(samplingIntervalMs);

  return (
    <Panel title="Data retention & sampling">
      <Badge tone="info">Preview - not yet persisted to the agent</Badge>

      <div className="au-settings-field">
        <label htmlFor="retention-days">Retention window (days)</label>
        <input
          id="retention-days"
          type="number"
          value={retentionDays}
          onChange={(e) => setRetentionDays(Number(e.target.value))}
        />
        {!retention.valid && <p className="au-settings-error">{retention.error}</p>}
      </div>

      <div className="au-settings-field">
        <label htmlFor="sampling-interval">Sampling interval (ms)</label>
        <input
          id="sampling-interval"
          type="number"
          value={samplingIntervalMs}
          onChange={(e) => setSamplingIntervalMs(Number(e.target.value))}
        />
        {!sampling.valid && <p className="au-settings-error">{sampling.error}</p>}
      </div>

      <p className="au-settings-hint">
        These values will apply once a pillar exposes a Configure-tier retention/sampling command;
        saving here is disabled in the meantime.
      </p>
    </Panel>
  );
}
