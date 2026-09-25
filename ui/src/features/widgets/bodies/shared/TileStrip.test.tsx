import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { ThemeProvider } from "../../../../design";
import type { generated } from "../../../../app/ipc/pillars";
import type { WidgetFeedState, WidgetView } from "../../lib/types";
import { TileStrip } from "./TileStrip";

type ResourceSnapshot = generated.resources.ResourceSnapshot;

const WIDGET: WidgetView = {
  id: "a",
  kind: "full",
  mode: "window",
  effectiveMode: "window",
  modeNote: null,
  open: true,
  geometry: { x: null, y: null, width: 720, height: 110 },
  settings: null,
};

function snapshot(overrides: Partial<ResourceSnapshot> = {}): ResourceSnapshot {
  return {
    ts_unix_ms: 1,
    cpu: { total_pct: 10, per_core_pct: [], frequency_mhz: null },
    memory: {
      total_bytes: 0,
      used_bytes: 0,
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

function feed(snap: ResourceSnapshot | null): WidgetFeedState {
  return { snapshot: snap, source: snap ? "agent" : null, problem: null, seed: null };
}

function renderStrip(
  widget: WidgetView,
  feedState: WidgetFeedState,
  extra: Pick<
    Parameters<typeof TileStrip>[0],
    "defaultTileIds" | "includeDisks" | "direction" | "tileSize"
  >,
) {
  return render(
    <ThemeProvider>
      <TileStrip widget={widget} feed={feedState} {...extra} />
    </ThemeProvider>,
  );
}

describe("TileStrip", () => {
  it("renders exactly the widget's configured tiles, in order", () => {
    const widget = { ...WIDGET, settings: { tiles: ["memory", "cpu-load"] } };
    renderStrip(widget, feed(snapshot()), {
      defaultTileIds: ["cpu-load"],
      includeDisks: false,
      direction: "row",
      tileSize: "full",
    });
    const labels = screen.getAllByText(/^(Memory|CPU)$/).map((el) => el.textContent);
    expect(labels).toEqual(["Memory", "CPU"]);
  });

  it("falls back to the default tiles plus every current drive when unconfigured", () => {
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
        },
      ],
    });
    renderStrip(WIDGET, feed(withDisk), {
      defaultTileIds: ["cpu-load"],
      includeDisks: true,
      direction: "row",
      tileSize: "full",
    });
    expect(screen.getByText("CPU")).toBeInTheDocument();
    // Unconfigured widgets default to the I/O-utilisation disk tile, not used-space (migration
    // decision) - labelled "(I/O)" so it's never confused with the separate "(space)" tile.
    expect(screen.getByText("C:\\ (I/O)")).toBeInTheDocument();
  });

  it("hides tiles for hardware the snapshot doesn't report", () => {
    renderStrip(WIDGET, feed(snapshot({ gpus: [] })), {
      defaultTileIds: ["cpu-load", "gpu-load"],
      includeDisks: false,
      direction: "row",
      tileSize: "full",
    });
    expect(screen.getByText("CPU")).toBeInTheDocument();
    expect(screen.queryByText("GPU")).toBeNull();
  });

  it("shows a dash, never 0, before any data arrives", () => {
    renderStrip(WIDGET, feed(null), {
      defaultTileIds: ["cpu-load", "memory"],
      includeDisks: false,
      direction: "row",
      tileSize: "full",
    });
    expect(
      screen.getByText("CPU").closest(".au-widget-tile")?.querySelector(".au-widget-tile__value")
        ?.textContent,
    ).toBe("—");
  });

  it("lays tiles out as a row or a column per the `direction` prop", () => {
    const { container: row } = renderStrip(WIDGET, feed(snapshot()), {
      defaultTileIds: ["cpu-load"],
      includeDisks: false,
      direction: "row",
      tileSize: "compact",
    });
    expect(row.querySelector(".au-widget-tiles--row")).not.toBeNull();

    const { container: column } = renderStrip(WIDGET, feed(snapshot()), {
      defaultTileIds: ["cpu-load"],
      includeDisks: false,
      direction: "column",
      tileSize: "compact",
    });
    expect(column.querySelector(".au-widget-tiles--column")).not.toBeNull();
  });
});
