import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { ThemeProvider } from "../../../../design";
import type { generated } from "../../../../app/ipc/pillars";
import type { WidgetFeedState, WidgetView } from "../../lib/types";
import { CompactVerticalBody } from "./CompactVerticalBody";

type ResourceSnapshot = generated.resources.ResourceSnapshot;

const WIDGET: WidgetView = {
  id: "a",
  kind: "compact-vertical",
  mode: "window",
  effectiveMode: "window",
  modeNote: null,
  open: true,
  geometry: { x: null, y: null, width: 140, height: 260 },
  settings: null,
};

function snapshot(): ResourceSnapshot {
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
  } as ResourceSnapshot;
}

describe("CompactVerticalBody", () => {
  it("renders the same default tiles as compact horizontal, stacked as a column", () => {
    const feed: WidgetFeedState = {
      snapshot: snapshot(),
      source: "agent",
      problem: null,
      seed: null,
    };
    const { container } = render(
      <ThemeProvider>
        <CompactVerticalBody widget={WIDGET} feed={feed} />
      </ThemeProvider>,
    );
    expect(container.querySelector(".au-widget-tiles--column")).not.toBeNull();
    expect(screen.getByText("CPU")).toBeInTheDocument();
    expect(screen.getByText("Memory")).toBeInTheDocument();
    expect(screen.getByText("Network In")).toBeInTheDocument();
  });
});
