import type { generated } from "../../../app/ipc/pillars";

type NetworkCapabilities = generated.network.NetworkCapabilities;

/**
 * Byte-count/visibility messaging derived from `NetworkCapabilities`, per
 * the plan's Corrections (2026-09-15): "Byte-count and visibility messaging
 * keys off `NetworkCapabilities.byte_counts_available`/`all_processes_visible`".
 * Pure function so degraded-mode label derivation is unit-testable without
 * mounting any component - see `degradedLabels.test.ts`.
 */
export interface NetworkDataAvailability {
  /** `true` when up/down rate + byte totals should be rendered; `false` when
   * the "connections only - no byte counts" label must be shown instead. */
  byteCountsAvailable: boolean;
  /** `true` when every process/app on the host is attributed; `false` means
   * some connections may be missing from the table entirely. */
  allProcessesVisible: boolean;
  /** Label to render in place of byte/rate columns, or `null` when real data should be shown. */
  byteCountsLabel: string | null;
  /** Label to render as a caveat banner/badge, or `null` when nothing to caveat. */
  visibilityLabel: string | null;
}

export const BYTE_COUNTS_UNAVAILABLE_LABEL = "connections only - no byte counts";
export const PARTIAL_VISIBILITY_LABEL = "some connections may not be attributed to an app";

/**
 * `capabilities` is `null` while loading/degraded/unknown - in that case
 * byte/rate columns must also render as unavailable (never a fabricated
 * zero), since we don't yet know whether byte counts would be available.
 */
export function deriveNetworkDataAvailability(
  capabilities: NetworkCapabilities | null,
): NetworkDataAvailability {
  if (!capabilities) {
    return {
      byteCountsAvailable: false,
      allProcessesVisible: false,
      byteCountsLabel: BYTE_COUNTS_UNAVAILABLE_LABEL,
      visibilityLabel: null,
    };
  }
  return {
    byteCountsAvailable: capabilities.byte_counts_available,
    allProcessesVisible: capabilities.all_processes_visible,
    byteCountsLabel: capabilities.byte_counts_available ? null : BYTE_COUNTS_UNAVAILABLE_LABEL,
    visibilityLabel: capabilities.all_processes_visible ? null : PARTIAL_VISIBILITY_LABEL,
  };
}

/**
 * Formats a nullable byte/rate value, honouring `deriveNetworkDataAvailability`:
 * never zero-fills when the value is legitimately unknown.
 */
export function formatByteRateValue(
  value: number | null,
  availability: NetworkDataAvailability,
  format: (value: number) => string,
): string {
  if (value === null || !availability.byteCountsAvailable) return "unknown";
  return format(value);
}
