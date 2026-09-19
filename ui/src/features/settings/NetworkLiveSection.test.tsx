import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it } from "vitest";

import type { generated } from "../../app/ipc/pillars";
import { ThemeProvider } from "../../design";
import { NetworkLiveSection } from "./NetworkLiveSection";

type Command = generated.network.Command;
type NetworkSettings = generated.network.NetworkSettings;

function ok<T>(data: T) {
  return { status: "ok", source: "agent", data };
}

function mockNetworkBridge(settings: NetworkSettings): { saved: NetworkSettings[] } {
  const calls = { saved: [] as NetworkSettings[] };
  mockIPC((cmd, rawArgs) => {
    if (cmd !== "pillar_request") return undefined;
    const args = rawArgs as { pillar: string; command: Command };
    if (args.pillar !== "network") return { status: "degraded", reason: "not in this test" };
    const command = args.command;
    if ("Read" in command && command.Read === "Settings") return ok({ Settings: settings });
    if ("Configure" in command && "SetSettings" in command.Configure) {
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
  return render(<NetworkLiveSection />, { wrapper: Wrapper });
}

const SETTINGS: NetworkSettings = {
  live_interval_ms: 2000,
  rollup_interval_secs: 30,
  first_connection_events: false,
  bandwidth_thresholds: [{ app_identity_id: null, direction: "Outbound", bps: 1000 }],
  live_idle_prune_secs: 15,
};

describe("NetworkLiveSection", () => {
  afterEach(() => clearMocks());

  it("changes only the idle threshold and keeps every other network setting", async () => {
    const calls = mockNetworkBridge({ ...SETTINGS });
    renderSection();
    const input = await screen.findByLabelText("Remove idle connections after (seconds)");
    await waitFor(() => expect(input).toHaveValue(15));

    fireEvent.change(input, { target: { value: "45" } });
    fireEvent.click(screen.getByRole("button", { name: "Apply" }));

    await screen.findByText("Applied");
    expect(calls.saved).toEqual([{ ...SETTINGS, live_idle_prune_secs: 45 }]);
  });

  it("refuses a threshold outside 5-300 seconds", async () => {
    const calls = mockNetworkBridge({ ...SETTINGS });
    renderSection();
    const input = await screen.findByLabelText("Remove idle connections after (seconds)");
    await waitFor(() => expect(input).toHaveValue(15));

    fireEvent.change(input, { target: { value: "2" } });
    expect(screen.getByText("Must be between 5 and 300 seconds")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Apply" })).toBeDisabled();
    expect(calls.saved).toEqual([]);
  });
});
