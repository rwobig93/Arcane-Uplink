import { Panel } from "../../design";
import { useUiStore } from "../../app/store/uiStore";
import type { NetworkRateUnit } from "../../app/store/uiStore";

const UNIT_LABELS: Record<NetworkRateUnit, string> = {
  bits: "Bits per second (Kbps / Mbps / Gbps)",
  bytes: "Bytes per second (KB/s / MB/s / GB/s)",
};

const UNIT_IDS: NetworkRateUnit[] = ["bits", "bytes"];

/**
 * Network throughput display unit (item 20-5): a UI-only preference read straight out of
 * `uiStore`, unlike most settings on this page - it has no agent round-trip, since it only
 * changes how an already-received rate is FORMATTED (the Network In/Out tiles, the live table,
 * endpoints, host view, and the Network history charts), never what the agent measures or stores.
 * Bits/Mbps is the default - the common unit for link speed; bytes matches the byte totals shown
 * alongside these rates. Widget windows pick up a change made here without restart via
 * `useSharedUiStore`'s `storage` rehydrate.
 */
export function NetworkRateUnitSection() {
  const unit = useUiStore((s) => s.networkRateUnit);
  const setUnit = useUiStore((s) => s.setNetworkRateUnit);

  return (
    <Panel title="Network rate unit">
      <div className="au-settings-field">
        <label htmlFor="network-rate-unit-select">Throughput display</label>
        <select
          id="network-rate-unit-select"
          value={unit}
          onChange={(e) => setUnit(e.target.value as NetworkRateUnit)}
        >
          {UNIT_IDS.map((id) => (
            <option key={id} value={id}>
              {UNIT_LABELS[id]}
            </option>
          ))}
        </select>
        <p className="au-settings-hint">
          Applies to network throughput only (Network In/Out, the live view, endpoints, host view
          and history charts) - byte totals and disk readings are unaffected.
        </p>
      </div>
    </Panel>
  );
}
