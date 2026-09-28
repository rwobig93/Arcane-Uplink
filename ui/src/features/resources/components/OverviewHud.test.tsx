import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen } from "@testing-library/react";
import { mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ThemeProvider } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { useUiStore } from "../../../app/store/uiStore";
import { OverviewHud } from "./OverviewHud";

type ResourceSnapshot = generated.resources.ResourceSnapshot;
type Command = generated.resources.Command;

/**
 * Captures every `TimeSeries` render's `series`/`yRange` props (item 20-2: every ring must pin
 * `yRange` to `[0, 100]`, never autoscale - see the uPlot gotcha in
 * `.claude/memories/repo/library-gotchas.md`). Mocking the design-system barrel the same way
 * `src/test/setup.ts` mocks `EffectsLayer` - `Gauge`/`Panel` stay real so the existing
 * `getByRole("meter")` assertions are unaffected.
 */
let timeSeriesCalls: Array<{ label: string | undefined; yRange: unknown }> = [];
vi.mock("../../../design", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../../design")>();
  return {
    ...actual,
    TimeSeries: (props: { series?: Array<{ label?: string }>; yRange?: unknown }) => {
      timeSeriesCalls.push({ label: props.series?.[0]?.label, yRange: props.yRange });
      return null;
    },
  };
});

function baseDisk(
  overrides: Partial<generated.resources.DiskStats> = {},
): generated.resources.DiskStats {
  return {
    name: "disk0",
    mount_point: "/",
    total_bytes: 100,
    used_bytes: 50,
    read_bps: null,
    write_bps: null,
    smart: null,
    busy_pct: null,
    is_system: false,
    ...overrides,
  };
}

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
    baseDisk({ name: "C", mount_point: "C:\\", is_system: true, busy_pct: 12 }),
    baseDisk({ name: "D", mount_point: "D:\\", is_system: false, busy_pct: 40 }),
  ],
  interfaces: [
    {
      name: "eth0",
      rx_bps: 10,
      tx_bps: 10,
      rx_total_bytes: 0,
      tx_total_bytes: 0,
      link_speed_bps: 1_000_000_000,
      is_primary: true,
      effective_link_speed: { bps: 1_000_000_000, source: "Reported" },
    },
  ],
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

function renderHud(snapshot: ResourceSnapshot | null = SNAPSHOT) {
  const client = new QueryClient();
  const Wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>
      <ThemeProvider>{children}</ThemeProvider>
    </QueryClientProvider>
  );
  return render(<OverviewHud snapshot={snapshot} />, { wrapper: Wrapper });
}

afterEach(() => {
  timeSeriesCalls = [];
  useUiStore.setState({ overviewDisk: null });
});

describe("OverviewHud", () => {
  it("renders a gauge per ring and issues a history query for every ring with a resolvable series", async () => {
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
    // Item 20-2: disk (busy%, keyed by the system disk's unique name) and network
    // (`NetworkUtilPct`, an agent-recorded aggregate series) now resolve to a real stored series
    // too, unlike the pre-20-2 client-side aggregates that ran live-only.
    expect([...seriesQueried].sort()).toEqual([
      "CpuTotalPct",
      "DiskBusyPct",
      "MemoryUsedBytes",
      "NetworkUtilPct",
    ]);
  });

  it("also queries GpuUtilPct on mount when the snapshot reports a GPU", async () => {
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

    renderHud({
      ...SNAPSHOT,
      gpus: [
        {
          index: 0,
          name: "GPU 0",
          util_pct: 55,
          memory_used_bytes: null,
          memory_total_bytes: null,
          temperature_c: null,
        },
      ],
    });

    expect(screen.getByRole("meter", { name: "GPU" })).toBeInTheDocument();
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(seriesQueried).toContain("GpuUtilPct");
  });

  it("pins every ring's sparkline to a fixed 0-100% y range instead of autoscaling", () => {
    mockIPC((cmd) =>
      cmd === "pillar_request"
        ? { status: "ok", source: "agent", data: { History: { key: null, points: [] } } }
        : undefined,
    );
    renderHud();

    expect(timeSeriesCalls.length).toBeGreaterThan(0);
    for (const call of timeSeriesCalls) {
      expect(call.yRange).toEqual([0, 100]);
    }
  });

  it("derives the disk ring from the system disk's busy% by default", () => {
    mockIPC((cmd) =>
      cmd === "pillar_request"
        ? { status: "ok", source: "agent", data: { History: { key: null, points: [] } } }
        : undefined,
    );
    renderHud();
    expect(screen.getByRole("meter", { name: "Disk" })).toHaveAttribute("aria-valuenow", "12");
  });

  it("derives the disk ring from the uiStore-preferred disk's busy% when one is set", () => {
    useUiStore.setState({ overviewDisk: "D:\\" });
    mockIPC((cmd) =>
      cmd === "pillar_request"
        ? { status: "ok", source: "agent", data: { History: { key: null, points: [] } } }
        : undefined,
    );
    renderHud();
    expect(screen.getByRole("meter", { name: "Disk" })).toHaveAttribute("aria-valuenow", "40");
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
