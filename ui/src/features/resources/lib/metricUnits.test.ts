import { afterEach, describe, expect, it } from "vitest";

import { useUiStore } from "../../../app/store/uiStore";
import { formatResourceHistoryValue, metricPanelTitle, scaleMetricUnit } from "./metricUnits";

afterEach(() => {
  useUiStore.setState({ networkRateUnit: "bits" });
});

describe("scaleMetricUnit", () => {
  it("scales bytes to MiB using binary maths", () => {
    const result = scaleMetricUnit("bytes", [1024 * 1024, 2 * 1024 * 1024]);
    expect(result.unit).toBe("MiB");
    expect(result.values).toEqual([1, 2]);
  });

  it("scales bytes/s to MiB/s using binary maths", () => {
    const result = scaleMetricUnit("bytes/s", [512 * 1024]);
    expect(result.unit).toBe("MiB/s");
    expect(result.values[0]).toBeCloseTo(0.5);
  });

  it("passes percent through unchanged", () => {
    expect(scaleMetricUnit("%", [55.4])).toEqual({ unit: "%", values: [55.4] });
  });

  it("passes mhz through unchanged", () => {
    expect(scaleMetricUnit("mhz", [3400])).toEqual({ unit: "mhz", values: [3400] });
  });

  it("passes celsius through unchanged", () => {
    expect(scaleMetricUnit("celsius", [62.1])).toEqual({ unit: "celsius", values: [62.1] });
  });

  it("passes load through unchanged", () => {
    expect(scaleMetricUnit("load", [1.25])).toEqual({ unit: "load", values: [1.25] });
  });

  it("passes an undefined unit through unchanged", () => {
    expect(scaleMetricUnit(undefined, [42])).toEqual({ unit: undefined, values: [42] });
  });

  it("leaves an exact zero byte reading at zero", () => {
    const result = scaleMetricUnit("bytes", [0]);
    expect(result.values).toEqual([0]);
  });

  /**
   * Item 17-10: `scaleMetricUnit` is now a pure unit conversion - a tiny non-zero byte count
   * converts to its true fractional MiB value, never clamped up to a "displayable" floor. This
   * test FAILS against 17-4's clamping implementation, which floored any non-zero scaled value at
   * 0.01 (500 bytes would have scaled to 0.01, not its true ~0.000477 MiB) - see the revert-check
   * note in `temp/finished/17-10-timeseries-value-formatter.md`.
   */
  it("converts a very small non-zero byte reading to its true fractional MiB value, not a clamped floor", () => {
    const result = scaleMetricUnit("bytes", [500]);
    expect(result.values[0]).toBeCloseTo(500 / (1024 * 1024));
    expect(result.values[0]).not.toBe(0.01);
  });

  it("converts a very small non-zero bytes/s reading to its true fractional MiB/s value", () => {
    const result = scaleMetricUnit("bytes/s", [10]);
    expect(result.values[0]).toBeCloseTo(10 / (1024 * 1024));
    expect(result.values[0]).not.toBe(0.01);
  });

  it("converts a byte reading already above the old clamp floor at its true magnitude", () => {
    const result = scaleMetricUnit("bytes", [bytesForMib(0.02)]);
    expect(result.values[0]).toBeCloseTo(0.02);
  });

  // Item 20-5: the Network group's two rate metrics opt into the network rate unit preference
  // instead of this function's own fixed MiB/s scaling - disk shares the same "bytes/s" wire unit
  // but stays on MiB/s regardless, since `metric` distinguishes them (not the unit string).
  describe("network rate metrics (20-5)", () => {
    it("scales NetRxBps/NetTxBps to Mbps when the preference is bits (the default)", () => {
      const result = scaleMetricUnit("bytes/s", [125_000, 250_000], "NetRxBps");
      expect(result.unit).toBe("Mbps");
      expect(result.values).toEqual([1, 2]);
    });

    it("scales NetRxBps/NetTxBps to MiB/s when the preference is bytes", () => {
      useUiStore.setState({ networkRateUnit: "bytes" });
      const result = scaleMetricUnit("bytes/s", [1024 * 1024], "NetTxBps");
      expect(result.unit).toBe("MiB/s");
      expect(result.values[0]).toBeCloseTo(1);
    });

    it("leaves disk throughput on the existing MiB/s scaling even though it shares the bytes/s unit", () => {
      const result = scaleMetricUnit("bytes/s", [512 * 1024], "DiskReadBps");
      expect(result.unit).toBe("MiB/s");
      expect(result.values[0]).toBeCloseTo(0.5);
    });

    it("ignores the network preference for a non-network metric passed alongside a plain bytes unit", () => {
      useUiStore.setState({ networkRateUnit: "bytes" });
      const result = scaleMetricUnit("bytes", [1024 * 1024], "MemoryUsedBytes");
      expect(result.unit).toBe("MiB");
      expect(result.values).toEqual([1]);
    });

    it("keeps the 2-arg call site's behaviour unchanged when metric is omitted", () => {
      const result = scaleMetricUnit("bytes/s", [512 * 1024]);
      expect(result.unit).toBe("MiB/s");
      expect(result.values[0]).toBeCloseTo(0.5);
    });
  });
});

/** Raw byte count for a given MiB value, named for readability at the call site above. */
function bytesForMib(mib: number): number {
  return mib * 1024 * 1024;
}

describe("formatResourceHistoryValue", () => {
  it("renders an exact zero as an unambiguous bare zero", () => {
    expect(formatResourceHistoryValue(0)).toBe("0");
  });

  /**
   * Deliberate precision rule (judgment call left to the implementer by the brief): the historical
   * `TimeSeries` legend formatting (`toFixed(2)`) would round a genuine 500-byte reading, scaled to
   * ~0.000477 MiB, down to a flat "0.00" - indistinguishable from true idle. Below 0.01 in
   * magnitude, this formatter switches to 2 significant figures (`toPrecision(2)`) instead, so a
   * tiny non-zero reading stays visibly non-zero WITHOUT altering the underlying value - only its
   * displayed string changes. At or above 0.01, it keeps the original compact style so ordinary
   * (non-tiny) resources readings - routinely tens to thousands of MiB - don't grow extra digits.
   */
  it("renders a tiny non-zero value with enough significant digits to read as distinct from zero", () => {
    const scaledFiveHundredBytes = 500 / (1024 * 1024);
    const formatted = formatResourceHistoryValue(scaledFiveHundredBytes);
    expect(formatted).toBe(scaledFiveHundredBytes.toPrecision(2));
    expect(formatted).not.toBe("0.00");
    expect(formatted).not.toBe("0");
  });

  it("renders an extremely tiny value (below toPrecision's fixed-notation range) in exponential form rather than losing it", () => {
    const oneByteInMib = 1 / (1024 * 1024);
    expect(formatResourceHistoryValue(oneByteInMib)).toBe(oneByteInMib.toPrecision(2));
    expect(formatResourceHistoryValue(oneByteInMib)).not.toBe("0.00");
  });

  it("keeps the compact toFixed(2) style for a non-integer value at or above the 0.01 threshold", () => {
    expect(formatResourceHistoryValue(128.4)).toBe("128.40");
    expect(formatResourceHistoryValue(0.01)).toBe("0.01");
  });

  it("keeps whole numbers bare, matching TimeSeries's own default formatting", () => {
    expect(formatResourceHistoryValue(128)).toBe("128");
  });
});

describe("metricPanelTitle", () => {
  it("carries the scaled unit into the panel title", () => {
    const { unit } = scaleMetricUnit("bytes", []);
    expect(metricPanelTitle("Memory used", unit)).toBe("Memory used (MiB)");
  });

  it("carries the scaled bytes/s unit into the panel title", () => {
    const { unit } = scaleMetricUnit("bytes/s", []);
    expect(metricPanelTitle("Disk read", unit)).toBe("Disk read (MiB/s)");
  });

  it("omits the parenthetical when there is no unit", () => {
    expect(metricPanelTitle("CPU total", undefined)).toBe("CPU total");
  });

  it("leaves a pass-through unit's title unchanged", () => {
    const { unit } = scaleMetricUnit("%", []);
    expect(metricPanelTitle("CPU pressure", unit)).toBe("CPU pressure (%)");
  });
});
