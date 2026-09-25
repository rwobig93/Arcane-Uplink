import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { ThemeProvider } from "../../../../design";
import type { generated } from "../../../../app/ipc/pillars";
import {
  diskBusyTileId,
  diskTileId,
  isPercentTileId,
  type TileWidgetSettings,
} from "../../lib/tiles";
import type { WidgetFeedState, WidgetView } from "../../lib/types";
import { widgetTypes } from "../../registry";
import { GaugesBody } from "./GaugesBody";

type ResourceSnapshot = generated.resources.ResourceSnapshot;

function widget(settings: TileWidgetSettings | null = null): WidgetView {
  return {
    id: "a",
    kind: "gauges",
    mode: "window",
    effectiveMode: "window",
    modeNote: null,
    open: true,
    geometry: { x: null, y: null, width: 200, height: 80 },
    settings,
  };
}

function snapshot(overrides: Partial<ResourceSnapshot> = {}): ResourceSnapshot {
  return {
    ts_unix_ms: 1,
    cpu: { total_pct: 42, per_core_pct: [], frequency_mhz: null },
    memory: {
      total_bytes: 100,
      used_bytes: 50,
      available_bytes: 50,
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

function feedWith(snap: ResourceSnapshot | null): WidgetFeedState {
  return { snapshot: snap, source: snap ? "agent" : null, problem: null, seed: null };
}

describe("GaugesBody", () => {
  it("is discovered by the widget type registry (plan step 8)", () => {
    expect(widgetTypes.get("gauges")?.label).toBe("Gauges");
  });

  it("renders CPU and memory gauges, and omits GPU when no GPU is reported", () => {
    render(
      <ThemeProvider>
        <GaugesBody widget={widget()} feed={feedWith(snapshot())} />
      </ThemeProvider>,
    );
    expect(screen.getByRole("meter", { name: "CPU" })).toBeInTheDocument();
    expect(screen.getByRole("meter", { name: "Memory" })).toBeInTheDocument();
    expect(screen.queryByRole("meter", { name: "GPU" })).toBeNull();
  });

  it("renders a GPU gauge once a GPU is reported", () => {
    render(
      <ThemeProvider>
        <GaugesBody
          widget={widget()}
          feed={feedWith(
            snapshot({
              gpus: [
                {
                  index: 0,
                  name: "Test GPU",
                  util_pct: 77,
                  memory_used_bytes: null,
                  memory_total_bytes: null,
                  temperature_c: null,
                },
              ],
            }),
          )}
        />
      </ThemeProvider>,
    );
    expect(screen.getByRole("meter", { name: "GPU" })).toBeInTheDocument();
  });

  it("renders only the settings-restricted subset", () => {
    render(
      <ThemeProvider>
        <GaugesBody widget={widget({ tiles: ["memory"] })} feed={feedWith(snapshot())} />
      </ThemeProvider>,
    );
    expect(screen.getByRole("meter", { name: "Memory" })).toBeInTheDocument();
    expect(screen.queryByRole("meter", { name: "CPU" })).toBeNull();
  });

  it("shows a message when no gauges are selected", () => {
    render(
      <ThemeProvider>
        <GaugesBody widget={widget({ tiles: [] })} feed={feedWith(snapshot())} />
      </ThemeProvider>,
    );
    expect(screen.getByText("No gauges selected.")).toBeInTheDocument();
  });

  // 17-7 Decision 2: `GaugesBody` used to filter every configured tile through a hardcoded
  // three-id whitelist (`cpu-load`, `memory`, `gpu-load`), silently dropping anything else the
  // picker offered - including every `disk-busy:`/`disk:` id from item 14-15. It now renders any
  // tile whose value is percent-shaped (`isPercentTileId`), which a drive tile is.
  //
  // REVERT-CHECK: restoring the old `GAUGE_TILE_IDS` whitelist filter in `GaugesBody.tsx` makes
  // this test fail (`disk-busy:C:` is outside that three-id list) - confirmed manually per the
  // completion report; kept as a plain comment rather than a toggle so the fix can't regress back
  // to a hardcoded list without a code review noticing.
  it("renders a drive gauge - the tile family dropped by the old three-id whitelist", () => {
    const withDisk = snapshot({
      disks: [
        {
          name: "C:",
          mount_point: "C:\\",
          total_bytes: 100,
          used_bytes: 10,
          read_bps: null,
          write_bps: null,
          smart: null,
          busy_pct: 33,
        },
      ],
    });
    render(
      <ThemeProvider>
        <GaugesBody
          widget={widget({ tiles: [diskBusyTileId("C:"), diskTileId("C:")] })}
          feed={feedWith(withDisk)}
        />
      </ThemeProvider>,
    );
    expect(screen.getByRole("meter", { name: "C:\\ (I/O)" })).toBeInTheDocument();
    expect(screen.getByRole("meter", { name: "C:\\ (space)" })).toBeInTheDocument();
  });

  it("never offers/renders a non-percentage tile - the invariant the picker restriction (17-8) relies on", () => {
    // `cpu-temp` is a real, valid tile id (`buildTiles` resolves it fine elsewhere - see
    // `TileStrip`) but its value is a temperature, not a bounded percentage, so a `Gauge` ring
    // cannot draw it. A gauges widget explicitly configured with it must still drop it, proving
    // `isPercentTileId` - not hardware presence - is the thing gating what renders here.
    expect(isPercentTileId("cpu-temp")).toBe(false);
    render(
      <ThemeProvider>
        <GaugesBody
          widget={widget({ tiles: ["cpu-temp", "memory"] })}
          feed={feedWith(snapshot())}
        />
      </ThemeProvider>,
    );
    expect(screen.queryByRole("meter", { name: "CPU Temp" })).toBeNull();
    expect(screen.getByRole("meter", { name: "Memory" })).toBeInTheDocument();
  });
});
