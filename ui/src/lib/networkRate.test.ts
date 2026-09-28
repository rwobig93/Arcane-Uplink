import { act, renderHook } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import { useUiStore } from "../app/store/uiStore";
import {
  currentNetworkRateUnit,
  DEFAULT_NETWORK_RATE_UNIT,
  formatNetworkRate,
  NetworkRateFormatter,
  scaleNetworkRateSeries,
  useNetworkRateUnit,
} from "./networkRate";

afterEach(() => {
  useUiStore.setState({ networkRateUnit: DEFAULT_NETWORK_RATE_UNIT });
});

describe("formatNetworkRate - bits mode", () => {
  it("defaults to bits per the store", () => {
    expect(DEFAULT_NETWORK_RATE_UNIT).toBe("bits");
  });

  it("reads a true zero as the home unit, Mbps", () => {
    expect(formatNetworkRate(0, "bits")).toBe("0.0 Mbps");
  });

  it("scales below 1 Mbps down to Kbps", () => {
    // 500 bytes/s * 8 = 4000 bits/s = 4.0 Kbps
    expect(formatNetworkRate(500, "bits")).toBe("4.0 Kbps");
  });

  it("reads exactly 1 Mbps (125,000 bytes/s) as Mbps, not Kbps", () => {
    expect(formatNetworkRate(125_000, "bits")).toBe("1.0 Mbps");
  });

  it("stays in Mbps below the Gbps boundary", () => {
    // 62,500,000 bytes/s * 8 = 500,000,000 bits/s = 500.0 Mbps
    expect(formatNetworkRate(62_500_000, "bits")).toBe("500.0 Mbps");
  });

  it("scales up to Gbps at exactly 1,000,000,000 bits/s (125,000,000 bytes/s)", () => {
    expect(formatNetworkRate(125_000_000, "bits")).toBe("1.0 Gbps");
  });

  it("never reads negative for a rate clamped at zero", () => {
    expect(formatNetworkRate(-5, "bits")).toBe("0.0 Mbps");
  });
});

describe("formatNetworkRate - bytes mode", () => {
  it("reads a true zero in the smallest unit, B/s", () => {
    expect(formatNetworkRate(0, "bytes")).toBe("0 B/s");
  });

  it("stays in B/s below 1024", () => {
    expect(formatNetworkRate(512, "bytes")).toBe("512 B/s");
  });

  it("scales to KB/s at exactly 1024", () => {
    expect(formatNetworkRate(1024, "bytes")).toBe("1.0 KB/s");
  });

  it("scales to MB/s at exactly 1024^2", () => {
    expect(formatNetworkRate(1024 ** 2, "bytes")).toBe("1.0 MB/s");
  });

  it("scales to GB/s at exactly 1024^3", () => {
    expect(formatNetworkRate(1024 ** 3, "bytes")).toBe("1.0 GB/s");
  });
});

describe("formatNetworkRate - unknown", () => {
  it("renders null as unknown in both units, never a fabricated 0", () => {
    expect(formatNetworkRate(null, "bits")).toBe("unknown");
    expect(formatNetworkRate(null, "bytes")).toBe("unknown");
  });

  it("renders a non-finite value as unknown", () => {
    expect(formatNetworkRate(Number.NaN, "bits")).toBe("unknown");
    expect(formatNetworkRate(Number.POSITIVE_INFINITY, "bytes")).toBe("unknown");
  });
});

describe("NetworkRateFormatter", () => {
  it("formats every call against the unit it was constructed with", () => {
    const bits = new NetworkRateFormatter("bits");
    const bytes = new NetworkRateFormatter("bytes");
    expect(bits.format(125_000)).toBe("1.0 Mbps");
    expect(bytes.format(1024)).toBe("1.0 KB/s");
    expect(bits.format(null)).toBe("unknown");
  });
});

describe("scaleNetworkRateSeries", () => {
  it("converts a whole series to Mbps in bits mode", () => {
    const result = scaleNetworkRateSeries("bits", [125_000, 250_000]);
    expect(result.unit).toBe("Mbps");
    expect(result.values).toEqual([1, 2]);
  });

  it("converts a whole series to MiB/s in bytes mode", () => {
    const result = scaleNetworkRateSeries("bytes", [1024 * 1024, 2 * 1024 * 1024]);
    expect(result.unit).toBe("MiB/s");
    expect(result.values).toEqual([1, 2]);
  });

  it("leaves an exact zero at zero in both units", () => {
    expect(scaleNetworkRateSeries("bits", [0]).values).toEqual([0]);
    expect(scaleNetworkRateSeries("bytes", [0]).values).toEqual([0]);
  });
});

describe("currentNetworkRateUnit / useNetworkRateUnit", () => {
  it("reads the store's current value outside React", () => {
    expect(currentNetworkRateUnit()).toBe("bits");
    useUiStore.setState({ networkRateUnit: "bytes" });
    expect(currentNetworkRateUnit()).toBe("bytes");
  });

  it("re-renders a hook consumer when the preference changes", () => {
    const { result } = renderHook(() => useNetworkRateUnit());
    expect(result.current).toBe("bits");
    act(() => useUiStore.setState({ networkRateUnit: "bytes" }));
    expect(result.current).toBe("bytes");
  });
});
