import { describe, expect, it } from "vitest";

import { seriesDescriptorsToOptions, seriesName } from "./seriesOptions";

describe("seriesName", () => {
  // Mirrors `series_names_are_pillar_prefixed` in
  // `crates/uplink-proto/src/resources.rs` byte-for-byte.
  it("formats an instance-less series as resources.<metric>", () => {
    expect(seriesName({ metric: "CpuTotalPct", instance: null })).toBe("resources.cpu.total_pct");
  });

  it("formats an instanced series as resources.<metric>[<instance>]", () => {
    expect(seriesName({ metric: "DiskReadBps", instance: "sda" })).toBe(
      "resources.disk.read_bps[sda]",
    );
  });
});

describe("seriesDescriptorsToOptions", () => {
  it("maps each descriptor to a Combobox option keyed by the exact series name, sorted by label", () => {
    const options = seriesDescriptorsToOptions([
      { key: { metric: "MemoryUsedBytes", instance: null }, unit: "bytes" },
      { key: { metric: "CpuTotalPct", instance: null }, unit: "percent" },
      { key: { metric: "DiskReadBps", instance: "sda" }, unit: "bytes/s" },
    ]);

    expect(options).toEqual([
      {
        value: "resources.cpu.total_pct",
        label: "CPU total",
        description: "resources.cpu.total_pct",
      },
      {
        value: "resources.disk.read_bps[sda]",
        label: "Disk read (sda)",
        description: "resources.disk.read_bps[sda]",
      },
      {
        value: "resources.memory.used_bytes",
        label: "Memory used",
        description: "resources.memory.used_bytes",
      },
    ]);
  });
});
