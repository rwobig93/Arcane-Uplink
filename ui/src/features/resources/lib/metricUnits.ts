/**
 * Resources-local byte-unit scaling for the history charts (item 17-4). `SeriesDescriptor.unit`,
 * wired from the agent's `ResourceMetric::unit()` (`crates/uplink-proto/src/resources.rs`), is
 * frozen wire text - `"bytes"`/`"bytes/s"` for memory/swap/disk/GPU-memory series and disk/network
 * throughput, everything else (`"%"`, `"mhz"`, `"celsius"`, `"load"`, ...) already reads fine as
 * plotted. `TimeSeries` is shared with network, reachability and installs (see
 * `ui/src/design/components/TimeSeries/TimeSeries.tsx`'s own `formatSeriesValue`) and must not
 * learn about bytes, so this feature-local helper converts before the data ever reaches it.
 *
 * Binary maths (1024), binary names (MiB, MiB/s) - per phase 17's decision. The repo already
 * divides by 1024 in several places but labels the result "MB"/"GB"
 * (`installs/lib/formatSize.ts`, `network/components/{EndpointsTable,LiveAppTable,
 * HostAggregateView}.tsx`, `resources/components/ProcessTable.tsx`); that mislabelling is a
 * pre-existing inconsistency this item does not own and does not rename - see `BACKLOG.md`.
 *
 * Item 17-10: `scaleMetricUnit` used to clamp any non-zero scaled value up to a 0.01 MiB floor, so
 * it would still read as non-zero through `TimeSeries`'s frozen 2-decimal legend formatting. That
 * clamp changed the DATA, not just its display - a 500-byte sample plotted at 0.01 MiB, ~20x its
 * true magnitude, which is dishonest in a monitoring product. `scaleMetricUnit` is now a pure unit
 * conversion (divide by 1024^2, nothing else); `formatResourceHistoryValue` below fixes the real
 * cause by giving `TimeSeries`'s new optional `formatValue` prop enough precision to keep a small
 * reading visibly non-zero WITHOUT touching the plotted value.
 */

import type { generated } from "../../../app/ipc/pillars";
import { currentNetworkRateUnit, scaleNetworkRateSeries } from "../../../lib/networkRate";
import { isNetworkRateMetric } from "./seriesGroups";

type ResourceMetric = generated.resources.ResourceMetric;

const BYTES_PER_MIB = 1024 * 1024;

const BINARY_UNIT_SCALERS: Record<string, { factor: number; label: string }> = {
  bytes: { factor: BYTES_PER_MIB, label: "MiB" },
  "bytes/s": { factor: BYTES_PER_MIB, label: "MiB/s" },
};

export interface ScaledMetricUnit {
  values: number[];
  unit: string | undefined;
}

/**
 * Scales one history series for display. `"bytes"` -> MiB and `"bytes/s"` -> MiB/s, both divided
 * by 1024^2; every other unit - including `undefined` (no descriptor yet) and anything not in the
 * map (`"%"`, `"mhz"`, `"celsius"`, `"load"`) - passes both the values and the unit through
 * unchanged. A pure unit conversion: the exact-zero case stays exact, and no other value is
 * altered from its true converted magnitude (see the 17-10 note above for why that matters).
 *
 * Item 20-5: `metric`, when passed, lets the Network group's two rate series (`NetRxBps`/
 * `NetTxBps`) opt into the network rate unit preference (Mbps by default, auto-scaling; or MiB/s
 * to match the disk series next to them) instead of this function's own fixed MiB/s scaling -
 * `isNetworkRateMetric` is how disk throughput, sharing the same `"bytes/s"` wire unit, is told
 * apart from network throughput. Every other metric (including disk) ignores `metric` and keeps
 * today's behaviour exactly, so every existing 2-arg call site is unaffected.
 */
export function scaleMetricUnit(
  unit: string | undefined,
  values: number[],
  metric?: ResourceMetric,
): ScaledMetricUnit {
  if (metric && isNetworkRateMetric(metric)) {
    return scaleNetworkRateSeries(currentNetworkRateUnit(), values);
  }
  const scaler = unit ? BINARY_UNIT_SCALERS[unit] : undefined;
  if (!scaler) return { values, unit };
  return {
    values: values.map((value) => value / scaler.factor),
    unit: scaler.label,
  };
}

/**
 * History panel title: base title, plus the (already-scaled) unit in parentheses when present.
 * Kept as one function alongside `scaleMetricUnit` so the number and the label it sits under can
 * never disagree - a "(bytes)" title over MiB-scaled numbers would be worse than the unscaled
 * original.
 */
export function metricPanelTitle(title: string, unit: string | undefined): string {
  return unit ? `${title} (${unit})` : title;
}

/**
 * `TimeSeries`'s `formatValue` for the resources history legend/hover footer (item 17-10).
 *
 * Precision rule (deliberate, pinned by tests): an exact zero renders as the bare `"0"` - an
 * unambiguous "truly idle". A non-zero value at or above 0.01 in magnitude keeps the original
 * compact style (`toFixed(2)`, or the bare integer for a whole number) - this is the common case
 * for resources charts (memory/disk/GPU MiB readings routinely run from single digits into the
 * thousands) and must stay compact. A non-zero value BELOW 0.01 in magnitude - the case 17-4's
 * clamp used to paper over - switches to `toPrecision(2)`: 2 significant figures, in fixed-point
 * notation for anything down to ~1e-6 (`0.005 bytes/s` scaled reads as `"0.0050"`, 500 bytes as
 * `"0.00048"`) and falling back to exponential only for magnitudes smaller than that (a single
 * byte, ~9.5e-7 MiB, reads as `"9.5e-7"`). This is purely a display transform - the number handed
 * to the chart, and to this function, is never altered, so the plotted line stays at its true
 * magnitude while the legend still visibly distinguishes "tiny but real" from "exactly zero".
 */
export function formatResourceHistoryValue(value: number): string {
  if (value === 0) return "0";
  const magnitude = Math.abs(value);
  if (magnitude < 0.01) return value.toPrecision(2);
  return Number.isInteger(value) ? String(value) : value.toFixed(2);
}
