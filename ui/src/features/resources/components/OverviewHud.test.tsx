import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen } from "@testing-library/react";
import { mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { describe, expect, it } from "vitest";

import { ThemeProvider } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { OverviewHud } from "./OverviewHud";

type ResourceSnapshot = generated.resources.ResourceSnapshot;
type Command = generated.resources.Command;

const SNAPSHOT: ResourceSnapshot = {
  ts_unix_ms: 0,
  cpu: { total_pct: 42, per_core_pct: [42], frequency_mhz: null },
  memory: {
    total_bytes: 1000,
    used_bytes: 250,
    available_bytes: 750,
    swap_total_bytes: 0,
    swap_used_bytes: 0,
  },
  disks: [
    {
      name: "disk0",
      mount_point: "/",
      total_bytes: 100,
      used_bytes: 50,
      read_bps: null,
      write_bps: null,
      smart: null,
    },
  ],
  interfaces: [{ name: "eth0", rx_bps: 10, tx_bps: 10, rx_total_bytes: 0, tx_total_bytes: 0 }],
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
};

/** The `ResourceMetric` a history command queries, or `null` for a non-History command. */
function historySeriesMetric(command: Command): string | null {
  if (!("Read" in command)) return null;
  const read = command.Read;
  if (typeof read !== "object" || read === null || !("History" in read)) return null;
  return read.History.series.metric;
}

function renderHud() {
  const client = new QueryClient();
  const Wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>
      <ThemeProvider>{children}</ThemeProvider>
    </QueryClientProvider>
  );
  return render(<OverviewHud snapshot={SNAPSHOT} />, { wrapper: Wrapper });
}

describe("OverviewHud", () => {
  it("renders a gauge per ring and only queries history for rings with a matching series", async () => {
    const seriesQueried: string[] = [];
    mockIPC((cmd, args) => {
      if (cmd !== "pillar_request") return undefined;
      const { command } = args as { command: Command };
      const metric = historySeriesMetric(command);
      if (metric) seriesQueried.push(metric);
      return {
        status: "ok",
        source: "agent",
        data: { History: { key: { metric: "CpuTotalPct", instance: null }, points: [] } },
      };
    });

    renderHud();

    expect(screen.getByRole("meter", { name: "CPU" })).toBeInTheDocument();
    expect(screen.getByRole("meter", { name: "Memory" })).toBeInTheDocument();
    expect(screen.getByRole("meter", { name: "Disk" })).toBeInTheDocument();
    expect(screen.getByRole("meter", { name: "Network" })).toBeInTheDocument();
    // GPU is omitted entirely when the snapshot reports no GPU.
    expect(screen.queryByRole("meter", { name: "GPU" })).not.toBeInTheDocument();

    await new Promise((resolve) => setTimeout(resolve, 0));
    // Only the CPU and Memory rings map to a single stored series - disk/network/GPU are
    // client-side aggregates and run live-only (see OverviewHud's `RingSpec.seriesKey`).
    expect([...seriesQueried].sort()).toEqual(["CpuTotalPct", "MemoryUsedBytes"]);
  });

  // Item 14-11 defect 1: each ring's gauge+sparkline must sit on an opaque `Panel` background, not
  // a bare `div`, so the ambient `EffectsLayer` scene doesn't bleed through behind it.
  it("wraps each ring in an opaque Panel background", () => {
    mockIPC((cmd) =>
      cmd === "pillar_request"
        ? { status: "ok", source: "agent", data: { History: { key: null, points: [] } } }
        : undefined,
    );
    renderHud();

    const cpuMeter = screen.getByRole("meter", { name: "CPU" });
    const panel = cpuMeter.closest(".au-panel");
    expect(panel).not.toBeNull();
    expect(panel).toHaveClass("au-resources__ring-panel");
  });
});
