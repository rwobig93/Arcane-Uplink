import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { Channel } from "@tauri-apps/api/core";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it } from "vitest";

import type { generated, PillarMessage, PillarTypes } from "../../app/ipc/pillars";
import { ThemeProvider } from "../../design";
import { UpdatesSection } from "./UpdatesSection";

type UpdateSettings = generated.updates.UpdateSettings;
type UpdateStatus = generated.updates.UpdateStatus;
type UpdatesCommand = PillarTypes["updates"]["command"];
type UpdatesEvent = PillarTypes["updates"]["event"];
type UpdatesMessage = PillarMessage<UpdatesEvent>;

function makeSettings(overrides: Partial<UpdateSettings> = {}): UpdateSettings {
  return {
    check_enabled: true,
    auto_update: false,
    allowed_hours: { enabled: true, start_minute_of_day: 3 * 60, end_minute_of_day: 5 * 60 },
    ...overrides,
  };
}

function makeStatus(overrides: Partial<UpdateStatus> = {}): UpdateStatus {
  return {
    current: "1.0.0",
    latest: null,
    checked_at_unix_ms: null,
    error: null,
    install: "Idle",
    install_supported: true,
    ...overrides,
  };
}

/**
 * Mocks the `updates` pillar's `Settings` read/write plus its `Status`
 * subscription, mirroring `LocalApiSection.test.tsx`'s `mockAgentBridge`
 * and `usePillarSubscription.test.tsx`'s `mockBridge`.
 */
function mockUpdatesBridge(initialSettings: UpdateSettings): {
  channels: Channel<UpdatesMessage>[];
  pushStatus: (status: UpdateStatus) => void;
  setSettingsCalls: UpdateSettings[];
} {
  const channels: Channel<UpdatesMessage>[] = [];
  const setSettingsCalls: UpdateSettings[] = [];
  let settings = initialSettings;

  mockIPC((cmd, rawArgs) => {
    const args = (rawArgs ?? {}) as Record<string, unknown>;
    if (cmd === "current_platform") return "windows";
    if (cmd === "pillar_subscribe") {
      channels.push(args.onEvent as Channel<UpdatesMessage>);
      return channels.length;
    }
    if (cmd === "pillar_unsubscribe") return true;
    if (cmd === "pillar_request") {
      if (args.pillar !== "updates") return { status: "degraded", reason: "not requested" };
      const command = (args as { command: UpdatesCommand }).command;
      if (typeof command === "object" && "Read" in command && command.Read === "Settings") {
        return { status: "ok", source: "agent", data: { Settings: settings } };
      }
      if (typeof command === "object" && "Configure" in command) {
        const configured = command.Configure;
        if (typeof configured === "object" && "SetSettings" in configured) {
          settings = configured.SetSettings;
          setSettingsCalls.push(settings);
          return { status: "ok", source: "agent", data: { Settings: settings } };
        }
        if (configured === "CheckNow") {
          return { status: "ok", source: "agent", data: { Status: makeStatus() } };
        }
      }
    }
    return undefined;
  });

  const pushStatus = (status: UpdateStatus) =>
    act(() =>
      channels[channels.length - 1].onmessage({
        kind: "event",
        source: "agent",
        data: { Status: status },
      }),
    );

  return { channels, pushStatus, setSettingsCalls };
}

function renderSection() {
  const client = new QueryClient();
  const Wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>
      <ThemeProvider>{children}</ThemeProvider>
    </QueryClientProvider>
  );
  return render(<UpdatesSection />, { wrapper: Wrapper });
}

afterEach(() => {
  clearMocks();
});

describe("UpdatesSection", () => {
  it('shows "-" for the last checked time when the agent has never checked', async () => {
    const bridge = mockUpdatesBridge(makeSettings());
    renderSection();
    await waitFor(() => expect(bridge.channels).toHaveLength(1));

    bridge.pushStatus(makeStatus({ checked_at_unix_ms: null }));

    expect(await screen.findByText("Last checked: -")).toBeInTheDocument();
  });

  it("shows the current version and a formatted last-checked time once known", async () => {
    const bridge = mockUpdatesBridge(makeSettings());
    renderSection();
    await waitFor(() => expect(bridge.channels).toHaveLength(1));

    const checkedAt = new Date("2026-01-02T03:04:00Z").getTime();
    bridge.pushStatus(makeStatus({ current: "3.2.1", checked_at_unix_ms: checkedAt }));

    expect(await screen.findByText("Current version: 3.2.1")).toBeInTheDocument();
    expect(
      screen.getByText(`Last checked: ${new Date(checkedAt).toLocaleString()}`),
    ).toBeInTheDocument();
  });

  it("sends SetSettings with the full settings object when a toggle is flipped", async () => {
    const bridge = mockUpdatesBridge(makeSettings({ check_enabled: true, auto_update: false }));
    renderSection();

    // The toggle stays disabled (`disabled={!settings || ...}`) until the
    // `Settings` read query resolves - wait for that before clicking.
    const toggle = await screen.findByLabelText("Install updates automatically");
    await waitFor(() => expect(toggle).not.toBeDisabled());
    fireEvent.click(toggle);

    await waitFor(() =>
      expect(bridge.setSettingsCalls).toEqual([
        makeSettings({ check_enabled: true, auto_update: true }),
      ]),
    );
  });

  it("refuses to save an invalid allowed-hours window and disables the save button", async () => {
    mockUpdatesBridge(makeSettings());
    renderSection();

    const startInput = await screen.findByLabelText("Start");
    fireEvent.change(startInput, { target: { value: "not-a-time" } });

    expect(screen.getByText("Enter valid start and end times.")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Save allowed hours" })).toBeDisabled();
  });

  it("saves a valid edited allowed-hours window as the full settings object", async () => {
    const bridge = mockUpdatesBridge(makeSettings());
    renderSection();

    const startInput = await screen.findByLabelText("Start");
    const endInput = screen.getByLabelText("End");
    fireEvent.change(startInput, { target: { value: "22:00" } });
    fireEvent.change(endInput, { target: { value: "06:00" } });
    fireEvent.click(screen.getByRole("button", { name: "Save allowed hours" }));

    await waitFor(() =>
      expect(bridge.setSettingsCalls).toEqual([
        makeSettings({
          allowed_hours: { enabled: true, start_minute_of_day: 22 * 60, end_minute_of_day: 6 * 60 },
        }),
      ]),
    );
  });

  it("shows elevation guidance when enabling auto-update is refused", async () => {
    mockIPC((cmd, rawArgs) => {
      const args = (rawArgs ?? {}) as Record<string, unknown>;
      if (cmd === "current_platform") return "windows";
      if (cmd === "pillar_subscribe") return 1;
      if (cmd === "pillar_unsubscribe") return true;
      if (cmd === "pillar_request") {
        if (args.pillar !== "updates") return { status: "degraded", reason: "not requested" };
        const command = (args as { command: UpdatesCommand }).command;
        if (typeof command === "object" && "Read" in command && command.Read === "Settings") {
          return { status: "ok", source: "agent", data: { Settings: makeSettings() } };
        }
        if (typeof command === "object" && "Configure" in command) {
          throw {
            kind: "rejected",
            code: "PermissionDenied",
            message: "enabling auto-update requires administrator privileges",
          };
        }
      }
      return undefined;
    });
    renderSection();

    const toggle = await screen.findByLabelText("Install updates automatically");
    await waitFor(() => expect(toggle).not.toBeDisabled());
    fireEvent.click(toggle);

    expect(
      await screen.findByText(/enabling auto-update requires administrator privileges/),
    ).toBeInTheDocument();
  });
});
