import { describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import {
  cpuPercent,
  diskBusyPercent,
  diskBusySeriesKey,
  gpuPercent,
  memoryPercent,
  networkRingDetail,
  networkUtilPercent,
  primaryInterface,
  selectedDisk,
} from "./overviewMetrics";

type ResourceSnapshot = generated.resources.ResourceSnapshot;
type DiskStats = generated.resources.DiskStats;
type InterfaceStats = generated.resources.InterfaceStats;
type GpuStats = generated.resources.GpuStats;

function disk(overrides: Partial<DiskStats> = {}): DiskStats {
  return {
    name: "disk0",
    mount_point: "/",
    total_bytes: 1000,
    used_bytes: 500,
    read_bps: null,
    write_bps: null,
    smart: null,
    busy_pct: null,
    is_system: false,
    ...overrides,
  };
}

function iface(overrides: Partial<InterfaceStats> = {}): InterfaceStats {
  return {
    name: "eth0",
    rx_bps: null,
    tx_bps: null,
    rx_total_bytes: 0,
    tx_total_bytes: 0,
    link_speed_bps: null,
    is_primary: false,
    effective_link_speed: null,
    ...overrides,
  };
}

function gpu(overrides: Partial<GpuStats> = {}): GpuStats {
  return {
    index: 0,
    name: "gpu0",
    util_pct: null,
    memory_used_bytes: null,
    memory_total_bytes: null,
    temperature_c: null,
    ...overrides,
  };
}

function snapshot(overrides: Partial<ResourceSnapshot> = {}): ResourceSnapshot {
  return {
    ts_unix_ms: 0,
    cpu: { total_pct: 10, per_core_pct: [10], frequency_mhz: null },
    memory: {
      total_bytes: 1000,
      used_bytes: 250,
      available_bytes: 750,
      swap_total_bytes: 0,
      swap_used_bytes: 0,
    },
    disks: [],
    interfaces: [],
    gpus: [],
    top_processes: [],
    system: { uptime_secs: 0, load_average: null },
    pressure: null,
    temperatures: [],
    capabilities: {
      cpu_frequency_available: false,
      disk_io_available: false,
      gpu_available: false,
      per_process_gpu_available: false,
      pressure_available: false,
      load_average_available: false,
      temperatures_available: false,
      smart_available: false,
      cpu_temps_requires: null,
      cpu_temps_action_url: null,
    },
    ...overrides,
  };
}

describe("cpuPercent / memoryPercent", () => {
  it("reads CPU total pct straight through, unknown on a null snapshot", () => {
    expect(
      cpuPercent(snapshot({ cpu: { total_pct: 55, per_core_pct: [], frequency_mhz: null } })),
    ).toBe(55);
    expect(cpuPercent(null)).toBeNull();
  });

  it("derives memory used% from total/used bytes, unknown when total is unreported", () => {
    expect(memoryPercent(snapshot())).toBe(25);
    expect(
      memoryPercent(
        snapshot({
          memory: {
            total_bytes: 0,
            used_bytes: 0,
            available_bytes: 0,
            swap_total_bytes: 0,
            swap_used_bytes: 0,
          },
        }),
      ),
    ).toBeNull();
  });
});

describe("selectedDisk / diskBusyPercent", () => {
  it("defaults to the system disk when no preference is set", () => {
    const s = snapshot({
      disks: [
        disk({ name: "data", mount_point: "/data" }),
        disk({ name: "os", mount_point: "/", is_system: true }),
      ],
    });
    expect(selectedDisk(s, null)?.name).toBe("os");
  });

  it("uses the uiStore mount-point preference over the system disk when set", () => {
    const s = snapshot({
      disks: [
        disk({ name: "data", mount_point: "/data" }),
        disk({ name: "os", mount_point: "/", is_system: true }),
      ],
    });
    expect(selectedDisk(s, "/data")?.name).toBe("data");
  });

  it("is null when the preferred mount point no longer exists, or no disk is the system disk", () => {
    const s = snapshot({ disks: [disk({ name: "data", mount_point: "/data" })] });
    expect(selectedDisk(s, "/missing")).toBeNull();
    expect(selectedDisk(s, null)).toBeNull();
  });

  it("reads I/O busy%, not capacity used%, from the selected disk", () => {
    const s = snapshot({
      disks: [disk({ is_system: true, used_bytes: 999, total_bytes: 1000, busy_pct: 37.5 })],
    });
    expect(diskBusyPercent(s, null)).toBe(37.5);
  });

  it("is unknown (null), never a fabricated 0, when the selected disk hasn't reported busy% yet", () => {
    const s = snapshot({ disks: [disk({ is_system: true, busy_pct: null })] });
    expect(diskBusyPercent(s, null)).toBeNull();
  });
});

describe("diskBusySeriesKey", () => {
  it("keys the DiskBusyPct series by the selected disk's name when it is unique and non-empty", () => {
    const s = snapshot({
      disks: [disk({ name: "C-drive", mount_point: "/", is_system: true })],
    });
    expect(diskBusySeriesKey(s, null)).toEqual({ metric: "DiskBusyPct", instance: "C-drive" });
  });

  it("falls back to live-only (null) when the selected disk's name is empty (Windows volume label)", () => {
    const s = snapshot({ disks: [disk({ name: "", mount_point: "/", is_system: true })] });
    expect(diskBusySeriesKey(s, null)).toBeNull();
  });

  it("falls back to live-only (null) when the selected disk's name is shared with another disk", () => {
    const s = snapshot({
      disks: [
        disk({ name: "Data", mount_point: "/", is_system: true }),
        disk({ name: "Data", mount_point: "/other" }),
      ],
    });
    expect(diskBusySeriesKey(s, null)).toBeNull();
  });

  it("is null when there is no selected disk at all", () => {
    expect(diskBusySeriesKey(snapshot(), null)).toBeNull();
    expect(diskBusySeriesKey(null, null)).toBeNull();
  });
});

describe("primaryInterface / networkUtilPercent", () => {
  it("is unknown (null) when there is no primary interface", () => {
    const s = snapshot({ interfaces: [iface({ rx_bps: 1, tx_bps: 1 })] });
    expect(primaryInterface(s)).toBeNull();
    expect(networkUtilPercent(s)).toBeNull();
  });

  it("is unknown (null) before the primary interface has reported both rates", () => {
    const s = snapshot({ interfaces: [iface({ is_primary: true, rx_bps: null, tx_bps: null })] });
    expect(networkUtilPercent(s)).toBeNull();
  });

  it("computes (rx+tx)*8/effective speed*100, clamped to 100", () => {
    const s = snapshot({
      interfaces: [
        iface({
          is_primary: true,
          rx_bps: 12_500_000,
          tx_bps: 12_500_000,
          effective_link_speed: { bps: 1_000_000_000, source: "Reported" },
        }),
      ],
    });
    expect(networkUtilPercent(s)).toBeCloseTo(20);

    const saturated = snapshot({
      interfaces: [
        iface({
          is_primary: true,
          rx_bps: 125_000_000,
          tx_bps: 125_000_000,
          effective_link_speed: { bps: 1_000_000_000, source: "Reported" },
        }),
      ],
    });
    expect(networkUtilPercent(saturated)).toBe(100);
  });

  it("measures against the 1 Gbps default when no effective link speed is reported", () => {
    const s = snapshot({
      interfaces: [
        iface({ is_primary: true, rx_bps: 62_500_000, tx_bps: 0, effective_link_speed: null }),
      ],
    });
    expect(networkUtilPercent(s)).toBeCloseTo(50);
  });
});

describe("networkRingDetail", () => {
  it("is null when there is no primary interface", () => {
    expect(networkRingDetail(snapshot())).toBeNull();
  });

  it("shows the interface name and its effective speed with source", () => {
    const s = snapshot({
      interfaces: [
        iface({
          name: "Ethernet",
          is_primary: true,
          effective_link_speed: { bps: 10_000_000_000, source: "Reported" },
        }),
      ],
    });
    expect(networkRingDetail(s)).toBe("Ethernet · 10,000 Mbps (reported)");
  });

  it("labels an override and falls back to the 1 Gbps default label when unreported", () => {
    const overridden = snapshot({
      interfaces: [
        iface({
          name: "eth1",
          is_primary: true,
          effective_link_speed: { bps: 2_000_000_000, source: "Override" },
        }),
      ],
    });
    expect(networkRingDetail(overridden)).toBe("eth1 · 2,000 Mbps (override)");

    const defaulted = snapshot({
      interfaces: [iface({ name: "eth2", is_primary: true, effective_link_speed: null })],
    });
    expect(networkRingDetail(defaulted)).toBe("eth2 · 1,000 Mbps (default)");
  });
});

describe("gpuPercent", () => {
  it("is the busiest reported GPU, matching the agent's max-across-adapters aggregate series", () => {
    const s = snapshot({
      gpus: [gpu({ util_pct: 10 }), gpu({ util_pct: 80 }), gpu({ util_pct: 30 })],
    });
    expect(gpuPercent(s)).toBe(80);
  });

  it("is unknown (null) when there is no GPU or none report utilisation", () => {
    expect(gpuPercent(snapshot({ gpus: [] }))).toBeNull();
    expect(gpuPercent(snapshot({ gpus: [gpu({ util_pct: null })] }))).toBeNull();
  });
});
