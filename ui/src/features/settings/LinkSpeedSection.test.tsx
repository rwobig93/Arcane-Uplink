import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it } from "vitest";

import type { generated } from "../../app/ipc/pillars";
import { ThemeProvider } from "../../design";
import { LinkSpeedSection } from "./LinkSpeedSection";

type Command = generated.resources.Command;
type ResourceSettings = generated.resources.ResourceSettings;
type ResourceSnapshot = generated.resources.ResourceSnapshot;

function ok<T>(data: T) {
  return { status: "ok", source: "agent", data };
}

const CAPABILITIES = {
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
};

function makeSnapshot(): ResourceSnapshot {
  return {
    ts_unix_ms: 0,
    cpu: { total_pct: 0, per_core_pct: [], frequency_mhz: null },
    memory: {
      total_bytes: 1000,
      used_bytes: 250,
      available_bytes: 750,
      swap_total_bytes: 0,
      swap_used_bytes: 0,
    },
    disks: [],
    interfaces: [
      {
        name: "Ethernet",
        rx_bps: 100,
        tx_bps: 100,
        rx_total_bytes: 0,
        tx_total_bytes: 0,
        link_speed_bps: 10_000_000_000,
        is_primary: true,
        effective_link_speed: { bps: 10_000_000_000, source: "Reported" },
      },
      {
        name: "Wi-Fi",
        rx_bps: 0,
        tx_bps: 0,
        rx_total_bytes: 0,
        tx_total_bytes: 0,
        link_speed_bps: null,
        is_primary: false,
        effective_link_speed: { bps: 1_000_000_000, source: "Default" },
      },
    ],
    gpus: [],
    top_processes: [],
    system: { uptime_secs: 0, load_average: null },
    pressure: null,
    temperatures: [],
    capabilities: CAPABILITIES,
  };
}

function makeSettings(overrides: Record<string, number> = {}): ResourceSettings {
  return {
    sample_interval_ms: 1000,
    process_interval_ms: 2000,
    top_n_processes: 10,
    gpu_enabled: true,
    smart_enabled: false,
    link_speed_overrides: overrides,
  };
}

function mockResourcesBridge(
  settings: ResourceSettings,
  { rejectWith }: { rejectWith?: { kind: string; code: string; message: string } } = {},
): { saved: ResourceSettings[] } {
  const snapshot = makeSnapshot();
  const calls = { saved: [] as ResourceSettings[] };
  mockIPC((cmd, rawArgs) => {
    if (cmd !== "pillar_request") return undefined;
    const args = rawArgs as { pillar: string; command: Command };
    if (args.pillar !== "resources") return { status: "degraded", reason: "not in this test" };
    const command = args.command;
    if ("Read" in command && command.Read === "Snapshot") return ok({ Snapshot: snapshot });
    if ("Read" in command && command.Read === "Settings") return ok({ Settings: settings });
    if ("Configure" in command && "SetSettings" in command.Configure) {
      if (rejectWith) throw rejectWith;
      calls.saved.push(command.Configure.SetSettings);
      Object.assign(settings, command.Configure.SetSettings);
      return ok("Ack");
    }
    return { status: "degraded", reason: "unexpected command" };
  });
  return calls;
}

function renderSection() {
  const client = new QueryClient();
  const Wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>
      <ThemeProvider>{children}</ThemeProvider>
    </QueryClientProvider>
  );
  return render(<LinkSpeedSection />, { wrapper: Wrapper });
}

describe("LinkSpeedSection", () => {
  afterEach(() => clearMocks());

  it("shows the reported speed and the primary marker, or 'not reported'", async () => {
    mockResourcesBridge(makeSettings());
    renderSection();

    await screen.findByText("Ethernet");
    expect(screen.getByText("10,000 Mbps")).toBeInTheDocument();
    expect(screen.getByText("Primary")).toBeInTheDocument();
    expect(screen.getByText("not reported")).toBeInTheDocument();
    expect(screen.getByText("1,000 Mbps (default)")).toBeInTheDocument();
  });

  it("saves a positive Mbps override as bits/s, keyed by interface name", async () => {
    const calls = mockResourcesBridge(makeSettings());
    renderSection();

    const input = await screen.findByLabelText("Wi-Fi link speed override (Mbps)");
    fireEvent.change(input, { target: { value: "500" } });
    fireEvent.click(screen.getAllByRole("button", { name: "Apply" })[1]);

    await screen.findByText("Saved");
    expect(calls.saved).toEqual([
      { ...makeSettings(), link_speed_overrides: { "Wi-Fi": 500_000_000 } },
    ]);
  });

  it("refuses a non-positive override", async () => {
    mockResourcesBridge(makeSettings());
    renderSection();

    const input = await screen.findByLabelText("Wi-Fi link speed override (Mbps)");
    fireEvent.change(input, { target: { value: "0" } });

    expect(screen.getByText("Must be a positive number of Mbps.")).toBeInTheDocument();
    const rows = screen.getAllByRole("button", { name: "Apply" });
    expect(rows.every((button) => (button as HTMLButtonElement).disabled)).toBe(true);
  });

  it("clears an existing override back to reported/default", async () => {
    const calls = mockResourcesBridge(makeSettings({ "Wi-Fi": 250_000_000 }));
    renderSection();

    const input = await screen.findByLabelText("Wi-Fi link speed override (Mbps)");
    await waitFor(() => expect(input).toHaveValue(250));

    fireEvent.click(screen.getByRole("button", { name: "Clear" }));

    await waitFor(() => expect(calls.saved).toHaveLength(1));
    expect(calls.saved[0].link_speed_overrides).toEqual({});
  });

  it("surfaces an agent BadRequest error inline", async () => {
    mockResourcesBridge(makeSettings(), {
      rejectWith: { kind: "badRequest", code: "BadRequest", message: "override too large" },
    });
    renderSection();

    const input = await screen.findByLabelText("Wi-Fi link speed override (Mbps)");
    fireEvent.change(input, { target: { value: "500" } });
    fireEvent.click(screen.getAllByRole("button", { name: "Apply" })[1]);

    await screen.findByText("override too large");
    expect(screen.getByText("Failed")).toBeInTheDocument();
  });
});
