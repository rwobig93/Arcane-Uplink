import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { ThemeProvider } from "../../../../design";
import type { generated } from "../../../../app/ipc/pillars";
import type { TileWidgetSettings } from "../../lib/tiles";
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
});
