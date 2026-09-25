import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { ThemeProvider } from "../../../../design";
import type { generated } from "../../../../app/ipc/pillars";
import type { WidgetFeedState, WidgetView } from "../../lib/types";
import { widgetTypes } from "../../registry";
import { PerCoreBody } from "./PerCoreBody";

type ResourceSnapshot = generated.resources.ResourceSnapshot;

const WIDGET: WidgetView = {
  id: "a",
  kind: "per-core",
  mode: "window",
  effectiveMode: "window",
  modeNote: null,
  open: true,
  geometry: { x: null, y: null, width: 360, height: 80 },
  settings: null,
};

function snapshot(perCorePct: number[]): ResourceSnapshot {
  return {
    ts_unix_ms: 1,
    cpu: { total_pct: 10, per_core_pct: perCorePct, frequency_mhz: null },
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
  } as ResourceSnapshot;
}

function feedWith(snap: ResourceSnapshot | null): WidgetFeedState {
  return { snapshot: snap, source: snap ? "agent" : null, problem: null, seed: null };
}

describe("PerCoreBody", () => {
  it("is discovered by the widget type registry (plan step 8)", () => {
    expect(widgetTypes.get("per-core")?.label).toBe("Per-core load");
  });

  it("shows the loading message while the snapshot hasn't arrived yet", () => {
    render(
      <ThemeProvider>
        <PerCoreBody widget={WIDGET} feed={feedWith(null)} />
      </ThemeProvider>,
    );
    expect(screen.getByText("Loading per-core data...")).toBeInTheDocument();
    expect(screen.queryByRole("list")).toBeNull();
  });

  it("renders one cell per core, with the rounded percentage", () => {
    render(
      <ThemeProvider>
        <PerCoreBody widget={WIDGET} feed={feedWith(snapshot([12.4, 88.9, 50]))} />
      </ThemeProvider>,
    );
    const list = screen.getByRole("list", { name: "3 CPU cores" });
    expect(list.children).toHaveLength(3);
    expect(screen.getByText("12%")).toBeInTheDocument();
    expect(screen.getByText("89%")).toBeInTheDocument();
    expect(screen.getByText("50%")).toBeInTheDocument();
  });

  it("renders the unknown glyph, never a fabricated 0%, for a NaN core reading", () => {
    render(
      <ThemeProvider>
        <PerCoreBody widget={WIDGET} feed={feedWith(snapshot([Number.NaN, 40]))} />
      </ThemeProvider>,
    );
    expect(screen.getByText("—")).toBeInTheDocument();
    expect(screen.queryByText("0%")).toBeNull();
  });

  it("re-renders with a new cell count when the core count changes", () => {
    const { rerender } = render(
      <ThemeProvider>
        <PerCoreBody widget={WIDGET} feed={feedWith(snapshot([10, 20]))} />
      </ThemeProvider>,
    );
    expect(screen.getByRole("list", { name: "2 CPU cores" }).children).toHaveLength(2);

    rerender(
      <ThemeProvider>
        <PerCoreBody widget={WIDGET} feed={feedWith(snapshot([10, 20, 30, 40]))} />
      </ThemeProvider>,
    );
    expect(screen.getByRole("list", { name: "4 CPU cores" }).children).toHaveLength(4);
  });
});
