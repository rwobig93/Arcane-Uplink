import { describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { CPU_CORES_SUBGROUP_ID, groupSeries, isNetworkRateMetric } from "./seriesGroups";

type SeriesDescriptor = generated.resources.SeriesDescriptor;

function descriptor(
  metric: generated.resources.ResourceMetric,
  instance: string | null = null,
  unit = "percent",
): SeriesDescriptor {
  return { key: { metric, instance }, unit };
}

describe("groupSeries", () => {
  it("maps each metric's prefix to its group, in CPU/Memory/Disk/Network/GPU/Pressure/Sensors order", () => {
    const groups = groupSeries([
      descriptor("TemperatureCelsius", "cpu"),
      descriptor("PressureCpuSomeAvg10"),
      descriptor("GpuUtilPct", "0"),
      descriptor("NetRxBps", "eth0"),
      descriptor("DiskUsedBytes", "sda"),
      descriptor("SwapUsedBytes"),
      descriptor("MemoryUsedBytes"),
      descriptor("LoadAverage1m"),
      descriptor("CpuTotalPct"),
    ]);

    expect(groups.map((g) => g.id)).toEqual([
      "cpu",
      "memory",
      "disk",
      "network",
      "gpu",
      "pressure",
      "sensors",
    ]);

    const memory = groups.find((g) => g.id === "memory");
    expect(memory?.series.map((d) => d.key.metric).sort()).toEqual(
      ["MemoryUsedBytes", "SwapUsedBytes"].sort(),
    );

    const cpu = groups.find((g) => g.id === "cpu");
    expect(cpu?.series.map((d) => d.key.metric).sort()).toEqual(
      ["CpuTotalPct", "LoadAverage1m"].sort(),
    );
  });

  it("omits groups with no series", () => {
    const groups = groupSeries([descriptor("CpuTotalPct")]);
    expect(groups.map((g) => g.id)).toEqual(["cpu"]);
  });

  it("puts per-core CPU series in a sub-group that starts collapsed", () => {
    const groups = groupSeries([
      descriptor("CpuTotalPct"),
      descriptor("CpuCorePct", "0"),
      descriptor("CpuCorePct", "1"),
    ]);

    const cpu = groups.find((g) => g.id === "cpu");
    expect(cpu?.series.map((d) => d.key.metric)).toEqual(["CpuTotalPct"]);
    expect(cpu?.subgroup?.id).toBe(CPU_CORES_SUBGROUP_ID);
    expect(cpu?.subgroup?.defaultOpen).toBe(false);
    expect(cpu?.subgroup?.series).toHaveLength(2);
  });

  it("has no CPU sub-group when no per-core series are reported", () => {
    const groups = groupSeries([descriptor("CpuTotalPct")]);
    const cpu = groups.find((g) => g.id === "cpu");
    expect(cpu?.subgroup).toBeNull();
  });
});

describe("isNetworkRateMetric", () => {
  it("is true for both network rate metrics", () => {
    expect(isNetworkRateMetric("NetRxBps")).toBe(true);
    expect(isNetworkRateMetric("NetTxBps")).toBe(true);
  });

  it("is false for disk throughput, which shares the bytes/s unit but is not network (20-5: disk stays bytes)", () => {
    expect(isNetworkRateMetric("DiskReadBps")).toBe(false);
    expect(isNetworkRateMetric("DiskWriteBps")).toBe(false);
  });

  it("is false for NetworkUtilPct, which groups under Network but is already a percent, not a bytes/s rate (20-2 regression)", () => {
    expect(isNetworkRateMetric("NetworkUtilPct")).toBe(false);
  });

  it("is false for every other metric", () => {
    expect(isNetworkRateMetric("CpuTotalPct")).toBe(false);
    expect(isNetworkRateMetric("MemoryUsedBytes")).toBe(false);
  });
});
