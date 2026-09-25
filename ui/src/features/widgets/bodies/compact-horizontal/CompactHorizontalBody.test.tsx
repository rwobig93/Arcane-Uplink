import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { ThemeProvider } from "../../../../design";
import type { generated } from "../../../../app/ipc/pillars";
import type { WidgetFeedState, WidgetView } from "../../lib/types";
import { CompactHorizontalBody } from "./CompactHorizontalBody";

type ResourceSnapshot = generated.resources.ResourceSnapshot;

const WIDGET: WidgetView = {
  id: "a",
  kind: "compact-horizontal",
  mode: "window",
  effectiveMode: "window",
  modeNote: null,
  open: true,
  geometry: { x: null, y: null, width: 320, height: 64 },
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

describe("CompactHorizontalBody", () => {
  it("renders the plan's default compact tiles as a row, without a per-drive tile", () => {
    const feed: WidgetFeedState = {
      snapshot: snapshot(),
      source: "agent",
      problem: null,
      seed: null,
    };
    const { container } = render(
      <ThemeProvider>
        <CompactHorizontalBody widget={WIDGET} feed={feed} />
      </ThemeProvider>,
    );
    expect(container.querySelector(".au-widget-tiles--row")).not.toBeNull();
    expect(screen.getByText("CPU")).toBeInTheDocument();
    expect(screen.getByText("Memory")).toBeInTheDocument();
    expect(screen.getByText("Network In")).toBeInTheDocument();
    expect(screen.queryByText("C:\\ (I/O)")).toBeNull();
    expect(screen.queryByText("C:\\ (space)")).toBeNull();
  });
});
