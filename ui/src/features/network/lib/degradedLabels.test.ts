import { describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import {
  BYTE_COUNTS_UNAVAILABLE_LABEL,
  PARTIAL_VISIBILITY_LABEL,
  deriveNetworkDataAvailability,
  formatByteRateValue,
} from "./degradedLabels";

type NetworkCapabilities = generated.network.NetworkCapabilities;

function capabilities(overrides: Partial<NetworkCapabilities> = {}): NetworkCapabilities {
  return {
    mode: "Full",
    byte_counts_available: true,
    all_processes_visible: true,
    dns_names_available: true,
    service_attribution_available: true,
    events_lost: 0,
    degraded_reason: null,
    ...overrides,
  };
}

describe("deriveNetworkDataAvailability", () => {
  it("shows no labels when capabilities report full visibility/byte counts", () => {
    expect(deriveNetworkDataAvailability(capabilities())).toEqual({
      byteCountsAvailable: true,
      allProcessesVisible: true,
      byteCountsLabel: null,
      visibilityLabel: null,
    });
  });

  it("labels byte counts as unavailable per NetworkCapabilities.byte_counts_available", () => {
    const result = deriveNetworkDataAvailability(
      capabilities({ mode: "ConnectionsOnly", byte_counts_available: false }),
    );
    expect(result.byteCountsAvailable).toBe(false);
    expect(result.byteCountsLabel).toBe(BYTE_COUNTS_UNAVAILABLE_LABEL);
  });

  it("labels partial visibility per NetworkCapabilities.all_processes_visible", () => {
    const result = deriveNetworkDataAvailability(capabilities({ all_processes_visible: false }));
    expect(result.allProcessesVisible).toBe(false);
    expect(result.visibilityLabel).toBe(PARTIAL_VISIBILITY_LABEL);
  });

  it("treats unknown capabilities (null) as byte counts unavailable, never zero-filled", () => {
    const result = deriveNetworkDataAvailability(null);
    expect(result.byteCountsAvailable).toBe(false);
    expect(result.byteCountsLabel).toBe(BYTE_COUNTS_UNAVAILABLE_LABEL);
  });
});

describe("formatByteRateValue", () => {
  const available = deriveNetworkDataAvailability(capabilities());
  const unavailable = deriveNetworkDataAvailability(capabilities({ byte_counts_available: false }));

  it("formats a known value when byte counts are available", () => {
    expect(formatByteRateValue(2048, available, (v) => `${v}B`)).toBe("2048B");
  });

  it("never zero-fills a null value", () => {
    expect(formatByteRateValue(null, available, (v) => `${v}B`)).toBe("unknown");
  });

  it("renders unknown when byte counts are unavailable, even with a numeric value", () => {
    expect(formatByteRateValue(2048, unavailable, (v) => `${v}B`)).toBe("unknown");
  });
});
