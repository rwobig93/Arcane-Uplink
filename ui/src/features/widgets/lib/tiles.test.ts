import { describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import {
  availableTileIds,
  buildTiles,
  COMPACT_DEFAULT_TILE_IDS,
  diskBusyTileId,
  diskTileId,
  FULL_DEFAULT_TILE_IDS,
  isPercentTileId,
  resolveChartScale,
  resolveTileIds,
  tileLabel,
} from "./tiles";

type ResourceSnapshot = generated.resources.ResourceSnapshot;

function snapshot(overrides: Partial<ResourceSnapshot> = {}): ResourceSnapshot {
  return {
    ts_unix_ms: 1,
    cpu: { total_pct: 42.4, per_core_pct: [1, 2, 3, 4], frequency_mhz: null },
    memory: {
      total_bytes: 16 * 1024 ** 3,
      used_bytes: 4 * 1024 ** 3,
      available_bytes: 0,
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
  } as ResourceSnapshot;
}

describe("buildTiles", () => {
  it("maps CPU, memory, GPU and network fields to tile values", () => {
    const snap = snapshot({
      gpus: [
        {
          index: 0,
          name: "GPU 0",
          util_pct: 55,
          memory_used_bytes: 2 * 1024 ** 3,
          memory_total_bytes: 8 * 1024 ** 3,
          temperature_c: 61,
        },
      ],
      interfaces: [
        { name: "eth0", rx_bps: 1024, tx_bps: 512, rx_total_bytes: 0, tx_total_bytes: 0 },
      ],
      temperatures: [{ label: "cpu/Package 0", celsius: 55 }],
    });
    const tiles = buildTiles(snap, [
      "cpu-load",
      "cpu-temp",
      "memory",
      "gpu-load",
      "gpu-vram",
      "gpu-temp",
      "network-in",
      "network-out",
    ]);
    expect(tiles.map((t) => t.id)).toEqual([
      "cpu-load",
      "cpu-temp",
      "memory",
      "gpu-load",
      "gpu-vram",
      "gpu-temp",
      "network-in",
      "network-out",
    ]);
    expect(tiles.find((t) => t.id === "cpu-load")).toMatchObject({
      label: "CPU (4c)",
      value: "42%",
    });
    expect(tiles.find((t) => t.id === "cpu-temp")?.value).toBe("55°C");
    expect(tiles.find((t) => t.id === "memory")?.value).toBe("4.0 / 16.0 GiB");
    expect(tiles.find((t) => t.id === "gpu-load")?.value).toBe("55%");
    expect(tiles.find((t) => t.id === "gpu-vram")?.value).toBe("2.0 / 8.0 GiB");
    expect(tiles.find((t) => t.id === "gpu-temp")?.value).toBe("61°C");
    // Bits is the default network rate unit (20-5): 1024 B/s*8 = 8192 bits/s = 8.2 Kbps;
    // 512 B/s*8 = 4096 bits/s = 4.1 Kbps.
    expect(tiles.find((t) => t.id === "network-in")?.value).toBe("8.2 Kbps");
    expect(tiles.find((t) => t.id === "network-out")?.value).toBe("4.1 Kbps");
  });

  it("hides GPU and drive tiles when the hardware isn't reported", () => {
    const snap = snapshot({ gpus: [], disks: [] });
    const tiles = buildTiles(snap, [
      "cpu-load",
      "gpu-load",
      "gpu-vram",
      "gpu-temp",
      diskTileId("C:"),
    ]);
    expect(tiles.map((t) => t.id)).toEqual(["cpu-load"]);
  });

  it("renders one tile per drive", () => {
    const snap = snapshot({
      disks: [
        {
          name: "C:",
          mount_point: "C:\\",
          total_bytes: 100,
          used_bytes: 25,
          read_bps: null,
          write_bps: null,
          smart: null,
        },
        {
          name: "D:",
          mount_point: "D:\\",
          total_bytes: 200,
          used_bytes: 150,
          read_bps: null,
          write_bps: null,
          smart: null,
        },
      ],
    });
    const tiles = buildTiles(snap, [diskTileId("C:"), diskTileId("D:")]);
    expect(tiles.map((t) => ({ id: t.id, label: t.label, value: t.value }))).toEqual([
      { id: "disk:C:", label: "C:\\ (space)", value: "25%" },
      { id: "disk:D:", label: "D:\\ (space)", value: "75%" },
    ]);
  });

  it("renders a distinct I/O-utilisation tile per drive, independently addressable from the used-space tile", () => {
    const snap = snapshot({
      disks: [
        {
          name: "C:",
          mount_point: "C:\\",
          total_bytes: 100,
          used_bytes: 25,
          read_bps: null,
          write_bps: null,
          smart: null,
          busy_pct: 12,
        },
      ],
    });
    const tiles = buildTiles(snap, [diskTileId("C:"), diskBusyTileId("C:")]);
    expect(tiles.map((t) => ({ id: t.id, label: t.label, value: t.value }))).toEqual([
      { id: "disk:C:", label: "C:\\ (space)", value: "25%" },
      { id: "disk-busy:C:", label: "C:\\ (I/O)", value: "12%" },
    ]);
  });

  it("hides an I/O-utilisation tile - unknown, never a fabricated 0 - when busy_pct is unreported", () => {
    const snap = snapshot({
      disks: [
        {
          name: "C:",
          mount_point: "C:\\",
          total_bytes: 100,
          used_bytes: 25,
          read_bps: null,
          write_bps: null,
          smart: null,
        },
      ],
    });
    const tiles = buildTiles(snap, [diskBusyTileId("C:")]);
    expect(tiles).toHaveLength(1);
    expect(tiles[0].value).toBe("—");
    expect(tiles[0].raw).toBeNull();
  });

  it("shows a dash, never 0, for unknown values", () => {
    const tiles = buildTiles(null, ["cpu-load", "cpu-temp", "memory", "network-in", "network-out"]);
    for (const tile of tiles) {
      expect(tile.value).toBe("—");
      expect(tile.raw).toBeNull();
    }
  });

  it("drops unknown tile ids rather than rendering them", () => {
    expect(buildTiles(snapshot(), ["not-a-real-tile"])).toEqual([]);
  });

  // 20-8: `Tile.tsx`'s `percentYRange` reads `TileValue.isPercent`, not a "%" suffix on `value` -
  // memory and GPU VRAM are percent-shaped (`isPercentTileId` is `true`) but format `value` as a
  // "used / total GiB" pair, which never ends in "%". Asserting `isPercent` directly here, on the
  // actual builder output, is what would fail if a builder stopped setting the flag (or set it from
  // `value`'s suffix again instead of `isPercentTileId`).
  it("sets isPercent from isPercentTileId(id), independent of how value is formatted", () => {
    const snap = snapshot({
      gpus: [
        {
          index: 0,
          name: "GPU 0",
          util_pct: 55,
          memory_used_bytes: 2 * 1024 ** 3,
          memory_total_bytes: 8 * 1024 ** 3,
          temperature_c: 61,
        },
      ],
      disks: [
        {
          name: "C:",
          mount_point: "C:\\",
          total_bytes: 100,
          used_bytes: 25,
          read_bps: null,
          write_bps: null,
          smart: null,
          busy_pct: 12,
        },
      ],
    });
    const tiles = buildTiles(snap, [
      "cpu-load",
      "cpu-temp",
      "memory",
      "gpu-load",
      "gpu-vram",
      "gpu-temp",
      "network-in",
      "network-out",
      diskTileId("C:"),
      diskBusyTileId("C:"),
    ]);
    for (const tile of tiles) {
      expect(tile.isPercent).toBe(isPercentTileId(tile.id));
    }
    // Pin the two cases the plan item exists for: percent-shaped, non-"%" display value.
    const memory = tiles.find((t) => t.id === "memory");
    const vram = tiles.find((t) => t.id === "gpu-vram");
    expect(memory?.value.endsWith("%")).toBe(false);
    expect(memory?.isPercent).toBe(true);
    expect(vram?.value.endsWith("%")).toBe(false);
    expect(vram?.isPercent).toBe(true);
  });
});

describe("resolveTileIds", () => {
  it("falls back to the default set plus every current drive when settings has no explicit tiles", () => {
    const snap = snapshot({
      disks: [
        {
          name: "C:",
          mount_point: null,
          total_bytes: 1,
          used_bytes: 1,
          read_bps: null,
          write_bps: null,
          smart: null,
        },
      ],
    });
    expect(resolveTileIds(FULL_DEFAULT_TILE_IDS, null, snap, true)).toEqual([
      ...FULL_DEFAULT_TILE_IDS,
      "disk-busy:C:",
    ]);
    expect(resolveTileIds(COMPACT_DEFAULT_TILE_IDS, { tiles: null }, snap, false)).toEqual([
      ...COMPACT_DEFAULT_TILE_IDS,
    ]);
  });

  it("uses the widget's own explicit tile order, including an empty selection", () => {
    expect(
      resolveTileIds(FULL_DEFAULT_TILE_IDS, { tiles: ["memory", "cpu-load"] }, null, true),
    ).toEqual(["memory", "cpu-load"]);
    expect(resolveTileIds(FULL_DEFAULT_TILE_IDS, { tiles: [] }, null, true)).toEqual([]);
  });

  it("leaves an existing saved disk:<name> id resolving to the used-space tile, unchanged (migration decision - no silent reinterpretation)", () => {
    expect(resolveTileIds(FULL_DEFAULT_TILE_IDS, { tiles: ["disk:C:"] }, null, true)).toEqual([
      "disk:C:",
    ]);
  });

  it("ignores malformed settings", () => {
    expect(resolveTileIds(FULL_DEFAULT_TILE_IDS, { tiles: "cpu-load" }, null, false)).toEqual([
      ...FULL_DEFAULT_TILE_IDS,
    ]);
    expect(resolveTileIds(FULL_DEFAULT_TILE_IDS, "nonsense", null, false)).toEqual([
      ...FULL_DEFAULT_TILE_IDS,
    ]);
  });
});

describe("resolveChartScale", () => {
  it('accepts undefined, "dynamic" and "absolute", rejecting anything else', () => {
    expect(resolveChartScale({ tiles: null })).toBeUndefined();
    expect(resolveChartScale({ tiles: null, chartScale: "dynamic" })).toBe("dynamic");
    expect(resolveChartScale({ tiles: null, chartScale: "absolute" })).toBe("absolute");
    expect(resolveChartScale({ tiles: null, chartScale: undefined })).toBeUndefined();
  });

  it("falls back to undefined for malformed chartScale values or settings", () => {
    expect(resolveChartScale({ tiles: null, chartScale: "bogus" })).toBeUndefined();
    expect(resolveChartScale({ tiles: null, chartScale: 1 })).toBeUndefined();
    expect(resolveChartScale(null)).toBeUndefined();
    expect(resolveChartScale("nonsense")).toBeUndefined();
  });
});

describe("availableTileIds / tileLabel", () => {
  it("lists every static tile plus both the I/O-utilisation and used-space tile per current drive", () => {
    const snap = snapshot({
      disks: [
        {
          name: "C:",
          mount_point: "C:\\",
          total_bytes: 1,
          used_bytes: 1,
          read_bps: null,
          write_bps: null,
          smart: null,
        },
      ],
    });
    expect(availableTileIds(snap)).toContain("disk:C:");
    expect(availableTileIds(snap)).toContain("disk-busy:C:");
    expect(availableTileIds(null)).not.toContain("disk:C:");
    expect(availableTileIds(null)).not.toContain("disk-busy:C:");
  });

  it("labels a drive tile from the current snapshot, falling back to the raw id once it's gone", () => {
    const snap = snapshot({
      disks: [
        {
          name: "C:",
          mount_point: "C:\\",
          total_bytes: 1,
          used_bytes: 1,
          read_bps: null,
          write_bps: null,
          smart: null,
        },
      ],
    });
    expect(tileLabel("disk:C:", snap)).toBe("C:\\ (space)");
    expect(tileLabel("disk:C:", null)).toBe("C: (space)");
    expect(tileLabel("disk-busy:C:", snap)).toBe("C:\\ (I/O)");
    expect(tileLabel("disk-busy:C:", null)).toBe("C: (I/O)");
    expect(tileLabel("cpu-load", null)).toBe("CPU");
  });
});

describe("isPercentTileId", () => {
  it("is true for every id whose builder computes a bounded 0-100 percentage", () => {
    expect(isPercentTileId("cpu-load")).toBe(true);
    expect(isPercentTileId("memory")).toBe(true);
    expect(isPercentTileId("gpu-load")).toBe(true);
    // `gpu-vram`'s displayed `value` is a "used / total GiB" pair, not a "%" string, but its
    // `raw` (what `GaugesBody` actually plots) is the same used/total percentage as `memory` -
    // proves this reads the tile's real shape, not `value`'s display formatting.
    expect(isPercentTileId("gpu-vram")).toBe(true);
  });

  it("is false for every id whose value is not a bounded percentage", () => {
    expect(isPercentTileId("cpu-temp")).toBe(false);
    expect(isPercentTileId("gpu-temp")).toBe(false);
    expect(isPercentTileId("network-in")).toBe(false);
    expect(isPercentTileId("network-out")).toBe(false);
  });

  it("is true for both drive tile families, for any drive name, independent of hardware presence", () => {
    expect(isPercentTileId(diskTileId("C:"))).toBe(true);
    expect(isPercentTileId(diskBusyTileId("some-drive-not-currently-plugged-in"))).toBe(true);
  });

  it("is false for an unknown id", () => {
    expect(isPercentTileId("not-a-real-tile")).toBe(false);
  });
});
