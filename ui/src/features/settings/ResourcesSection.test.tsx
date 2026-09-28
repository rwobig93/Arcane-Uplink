import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen } from "@testing-library/react";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it } from "vitest";

import type { generated } from "../../app/ipc/pillars";
import { ThemeProvider } from "../../design";
import { useUiStore } from "../../app/store/uiStore";
import { ResourcesSection } from "./ResourcesSection";

type Command = generated.resources.Command;
type ResourceSnapshot = generated.resources.ResourceSnapshot;

function ok<T>(data: T) {
  return { status: "ok", source: "agent", data };
}

const SNAPSHOT: ResourceSnapshot = {
  ts_unix_ms: 0,
  cpu: { total_pct: 0, per_core_pct: [], frequency_mhz: null },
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
      mount_point: "C:\\",
      total_bytes: 100,
      used_bytes: 50,
      read_bps: null,
      write_bps: null,
      smart: null,
      is_system: true,
    },
    {
      name: "disk1",
      mount_point: "D:\\",
      total_bytes: 100,
      used_bytes: 50,
      read_bps: null,
      write_bps: null,
      smart: null,
    },
    {
      // No mount point reported - must not become a selectable option
      // since `uiStore.overviewDisk` is keyed by mount point.
      name: "disk2",
      mount_point: null,
      total_bytes: 100,
      used_bytes: 50,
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
};

function mockResourcesBridge(): void {
  mockIPC((cmd, rawArgs) => {
    if (cmd !== "pillar_request") return undefined;
    const args = rawArgs as { pillar: string; command: Command };
    if (args.pillar !== "resources") return { status: "degraded", reason: "not in this test" };
    const command = args.command;
    if ("Read" in command && command.Read === "Snapshot") return ok({ Snapshot: SNAPSHOT });
    return { status: "degraded", reason: "unexpected command" };
  });
}

function renderSection() {
  const client = new QueryClient();
  const Wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>
      <ThemeProvider>{children}</ThemeProvider>
    </QueryClientProvider>
  );
  return render(<ResourcesSection />, { wrapper: Wrapper });
}

describe("ResourcesSection", () => {
  afterEach(() => {
    clearMocks();
    useUiStore.setState({ overviewDisk: null });
  });

  it("defaults to the system disk", async () => {
    mockResourcesBridge();
    renderSection();
    const select = await screen.findByLabelText("Disk");
    expect(select).toHaveValue("");
    expect(screen.getByText("System disk (default)")).toBeInTheDocument();
  });

  it("lists only disks with a reported mount point, and persists a choice", async () => {
    mockResourcesBridge();
    renderSection();
    const select = await screen.findByLabelText("Disk");
    await screen.findByText(/D:\\/);
    expect(screen.queryByText(/disk2/)).not.toBeInTheDocument();

    fireEvent.change(select, { target: { value: "D:\\" } });

    expect(useUiStore.getState().overviewDisk).toBe("D:\\");
    expect(select).toHaveValue("D:\\");
  });

  it("reverts to the system disk when the empty option is chosen again", async () => {
    mockResourcesBridge();
    useUiStore.setState({ overviewDisk: "D:\\" });
    renderSection();
    const select = await screen.findByLabelText("Disk");
    await screen.findByText(/D:\\/);
    expect(select).toHaveValue("D:\\");

    fireEvent.change(select, { target: { value: "" } });

    expect(useUiStore.getState().overviewDisk).toBeNull();
  });
});
