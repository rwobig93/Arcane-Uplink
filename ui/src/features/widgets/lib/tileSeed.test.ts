import { describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { TileSeeds, tileSource } from "./tileSeed";
import { buildTiles, diskBusyTileId, diskTileId } from "./tiles";
import type { WidgetSeedSeries } from "./types";

type ResourceSnapshot = generated.resources.ResourceSnapshot;

function snapshot(overrides: Partial<ResourceSnapshot> = {}): ResourceSnapshot {
  return {
    ts_unix_ms: 4_000,
    cpu: { total_pct: 10, per_core_pct: [], frequency_mhz: null },
    memory: {
      total_bytes: 200,
      used_bytes: 100,
      available_bytes: 100,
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
    capabilities: {},
    ...overrides,
  } as ResourceSnapshot;
}

function series(
  metric: generated.resources.ResourceMetric,
  instance: string | null,
  ts: number[],
  values: number[],
): WidgetSeedSeries {
  return { key: { metric, instance }, ts, values };
}

describe("tileSource", () => {
  it("has no stored series for GPU temperature, which is never persisted", () => {
    const gpus = [
      {
        index: 0,
        name: "gpu",
        util_pct: 5,
        memory_used_bytes: 1,
        memory_total_bytes: 4,
        temperature_c: 50,
      },
    ];
    expect(tileSource("gpu-temp", snapshot({ gpus }))).toBeNull();
    expect(tileSource("gpu-load", snapshot({ gpus }))?.metric).toBe("GpuUtilPct");
  });

  it("has no stored series when the total a percentage needs is unknown", () => {
    expect(tileSource("memory", snapshot({ memory: { total_bytes: 0 } as never }))).toBeNull();
    expect(tileSource(diskTileId("C:"), snapshot())).toBeNull();
  });

  it("sources an I/O-utilisation tile from DiskBusyPct at scale 1 - already 0-100, no total involved", () => {
    const snap = snapshot({
      disks: [
        {
          name: "C:",
          mount_point: "C:\\",
          total_bytes: 100,
          used_bytes: 10,
          read_bps: null,
          write_bps: null,
          smart: null,
          busy_pct: 42,
        },
      ],
    });
    expect(tileSource(diskBusyTileId("C:"), snap)).toEqual({
      metric: "DiskBusyPct",
      instance: "C:",
      sum: false,
      scale: 1,
    });
    // The drive no longer reported: no source, same "hidden hardware" contract as `disk:<name>`.
    expect(tileSource(diskBusyTileId("D:"), snap)).toBeNull();
  });

  it("reads history for the same CPU sensor the tile shows", () => {
    const temperatures = [
      { label: "acpitz", celsius: 30 },
      { label: "Package CPU", celsius: 40 },
    ];
    const snap = snapshot({ temperatures });
    const tile = buildTiles(snap, ["cpu-temp"])[0];
    expect(tile.value).toBe("40°C");
    expect(tileSource("cpu-temp", snap)).toEqual({
      metric: "TemperatureCelsius",
      instance: "Package CPU",
      sum: false,
      scale: 1,
    });
  });
});

describe("TileSeeds", () => {
  it("scales stored values onto the tile's own scale", () => {
    const seeds = TileSeeds.build(
      [
        series("CpuTotalPct", null, [1_000, 2_000], [10, 20]),
        series("MemoryUsedBytes", null, [1_000, 2_000], [50, 100]),
      ],
      snapshot(),
      ["cpu-load", "memory"],
    );
    expect(seeds.pointsFor("cpu-load")).toEqual({ ts: [1_000, 2_000], values: [10, 20] });
    // 50 and 100 bytes of a 200-byte total, as the percentages the tile plots.
    expect(seeds.pointsFor("memory")).toEqual({ ts: [1_000, 2_000], values: [25, 50] });
  });

  it("sums every interface per timestamp, like the live network tile does", () => {
    const seeds = TileSeeds.build(
      [
        series("NetRxBps", "eth0", [1_000, 2_000], [10, 20]),
        // `wlan0` only reported at the second timestamp - the first stays eth0's
        // rate alone, exactly what the live tile shows when a rate is unknown.
        series("NetRxBps", "wlan0", [2_000], [5]),
        series("NetTxBps", "eth0", [1_000], [7]),
      ],
      snapshot(),
      ["network-in", "network-out"],
    );
    expect(seeds.pointsFor("network-in")).toEqual({ ts: [1_000, 2_000], values: [10, 25] });
    expect(seeds.pointsFor("network-out")).toEqual({ ts: [1_000], values: [7] });
  });

  it("leaves a tile unseeded when the seed carries no series for it", () => {
    const seeds = TileSeeds.build([series("CpuTotalPct", null, [1_000], [10])], snapshot(), [
      "cpu-load",
      "network-in",
      "cpu-temp",
      "unknown-tile",
    ]);
    expect(seeds.pointsFor("cpu-load")).not.toBeNull();
    for (const id of ["network-in", "cpu-temp", "unknown-tile"]) {
      expect(seeds.pointsFor(id)).toBeNull();
    }
    expect(TileSeeds.build([], snapshot(), ["cpu-load"])).toBe(TileSeeds.EMPTY);
  });

  it("matches a series by instance, never by metric alone", () => {
    const seeds = TileSeeds.build(
      [series("DiskUsedBytes", "D:", [1_000], [25])],
      snapshot({
        disks: [
          {
            name: "C:",
            mount_point: "C:\\",
            total_bytes: 100,
            used_bytes: 10,
            read_bps: null,
            write_bps: null,
            smart: null,
          },
        ],
      }),
      ["disk:C:"],
    );
    expect(seeds.pointsFor("disk:C:")).toBeNull();
  });
});
