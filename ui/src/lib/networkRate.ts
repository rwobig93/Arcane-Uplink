import { useUiStore } from "../app/store/uiStore";
import type { NetworkRateUnit } from "../app/store/uiStore";

/** The unit type lives on `uiStore` (it's persisted state), re-exported here so every consumer of
 * this shared formatter can import it from one place. */
export type { NetworkRateUnit };

export const DEFAULT_NETWORK_RATE_UNIT: NetworkRateUnit = "bits";

const UNKNOWN = "unknown";

/**
 * Binary (1024-based) B/s -> KB/s -> MB/s -> GB/s - the byte-mode behaviour every one of the four
 * formatters this item replaces already had (three of the four topped out at MB/s; GB/s is added
 * here so a rate at that scale, unrealistic today but not impossible, never mis-renders as a
 * four/five-digit MB/s figure).
 */
function formatBytesPerSec(bytesPerSec: number): string {
  const value = Math.max(bytesPerSec, 0);
  if (value < 1024) return `${value.toFixed(0)} B/s`;
  if (value < 1024 ** 2) return `${(value / 1024).toFixed(1)} KB/s`;
  if (value < 1024 ** 3) return `${(value / 1024 ** 2).toFixed(1)} MB/s`;
  return `${(value / 1024 ** 3).toFixed(1)} GB/s`;
}

const BITS_PER_BYTE = 8;
const KBPS = 1_000;
const MBPS = 1_000_000;
const GBPS = 1_000_000_000;

/**
 * Decimal (1000-based) bits/s, Mbps as the home unit (confirmed 2026-09-28). A true-zero rate,
 * and nothing else, reads as the home unit at rest ("0.0 Mbps"); anything below 1 Mbps scales
 * down to Kbps rather than reading as "0.5 Mbps", and anything at/above 1000 Mbps scales up to
 * Gbps.
 */
function formatBitsPerSec(bytesPerSec: number): string {
  const bits = Math.max(bytesPerSec, 0) * BITS_PER_BYTE;
  if (bits === 0) return "0.0 Mbps";
  if (bits >= GBPS) return `${(bits / GBPS).toFixed(1)} Gbps`;
  if (bits >= MBPS) return `${(bits / MBPS).toFixed(1)} Mbps`;
  return `${(bits / KBPS).toFixed(1)} Kbps`;
}

/**
 * One throughput reading -> its display string for `unit`. `null`/non-finite is unknown, never a
 * fabricated `0` - matches every formatter this replaces (`formatRate`/`bytesPerSec` in
 * `network/lib/liveActivity.ts`, `overview/lib/tiles.ts` and `widgets/lib/tiles.ts`).
 */
export function formatNetworkRate(bytesPerSec: number | null, unit: NetworkRateUnit): string {
  if (bytesPerSec === null || !Number.isFinite(bytesPerSec)) return UNKNOWN;
  return unit === "bits" ? formatBitsPerSec(bytesPerSec) : formatBytesPerSec(bytesPerSec);
}

/**
 * Small reusable wrapper around `formatNetworkRate` for a call site formatting several readings
 * against the same fixed unit, rather than threading the unit through every call.
 */
export class NetworkRateFormatter {
  public constructor(private readonly unit: NetworkRateUnit) {}

  public format(bytesPerSec: number | null): string {
    return formatNetworkRate(bytesPerSec, this.unit);
  }
}

/**
 * The scale a whole history-chart series is converted to - ONE fixed unit per chart (never a
 * per-point auto-scale like `formatNetworkRate`, since every point on one y-axis must share a
 * unit). `scaleMetricUnit`'s network branch (`ui/src/features/resources/lib/metricUnits.ts`) uses
 * this for the Network group's Rx/Tx series; disk stays on the existing MiB/s conversion
 * regardless of this preference (item 20-5: "disk stays bytes").
 */
export function scaleNetworkRateSeries(
  unit: NetworkRateUnit,
  values: number[],
): { values: number[]; unit: string } {
  if (unit === "bits") {
    return { values: values.map((value) => (value * BITS_PER_BYTE) / MBPS), unit: "Mbps" };
  }
  return { values: values.map((value) => value / 1024 ** 2), unit: "MiB/s" };
}

/**
 * React hook: the live preference, re-rendering the caller when it changes. Widget windows pick
 * up a change made in the main window without restart via `useSharedUiStore`'s `storage`
 * rehydrate (`ui/src/features/widgets/hooks/useSharedUiStore.ts`).
 */
export function useNetworkRateUnit(): NetworkRateUnit {
  return useUiStore((s) => s.networkRateUnit);
}

/**
 * Non-hook read of the same preference, for the plain formatter modules this item touches
 * (`liveActivity.ts`, `overview/lib/tiles.ts`, `widgets/lib/tiles.ts`, `metricUnits.ts`) whose own
 * callers are out of this item's scope to convert into store subscribers. Each of those call
 * sites already recomputes on every live data tick, so reading the store directly here still
 * reflects a changed setting within about one tick.
 */
export function currentNetworkRateUnit(): NetworkRateUnit {
  return useUiStore.getState().networkRateUnit;
}
