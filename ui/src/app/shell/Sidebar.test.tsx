import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { Channel } from "@tauri-apps/api/core";
import { mockIPC } from "@tauri-apps/api/mocks";
import { MemoryRouter } from "react-router";
import { afterEach, describe, expect, it } from "vitest";

import type { generated, PillarMessage, PillarTypes } from "../ipc/pillars";
import { useUiStore } from "../store/uiStore";
import { Sidebar } from "./Sidebar";

type UpdateStatus = generated.updates.UpdateStatus;
type UpdatesEvent = PillarTypes["updates"]["event"];
type UpdatesMessage = PillarMessage<UpdatesEvent>;
type UpdatesCommand = PillarTypes["updates"]["command"];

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
 * Mocks the `updates` pillar's `Status` subscription plus its `Install`
 * Configure command, mirroring `usePillarSubscription.test.tsx`'s `mockBridge` and
 * `LocalApiSection.test.tsx`'s `mockAgentBridge`.
 */
function mockUpdatesBridge({ denyInstall = false }: { denyInstall?: boolean } = {}) {
  const channels: Channel<UpdatesMessage>[] = [];
  const installCalls: string[] = [];
  mockIPC((cmd, rawArgs) => {
    const args = (rawArgs ?? {}) as Record<string, unknown>;
    if (cmd === "current_platform") return "windows";
    if (cmd === "pillar_subscribe") {
      channels.push(args.onEvent as Channel<UpdatesMessage>);
      return channels.length;
    }
    if (cmd === "pillar_unsubscribe") return true;
    if (cmd === "pillar_request") {
      const command = (args as { pillar: string; command: UpdatesCommand }).command;
      if (
        typeof command === "object" &&
        "Configure" in command &&
        typeof command.Configure === "object" &&
        "Install" in command.Configure
      ) {
        installCalls.push(command.Configure.Install.version);
        if (denyInstall) {
          throw {
            kind: "rejected",
            code: "PermissionDenied",
            message: "this operation requires an elevated administrator token",
          };
        }
        return {
          status: "ok",
          source: "agent",
          data: { Status: makeStatus({ install: { Downloading: { version: "1.2.3" } } }) },
        };
      }
    }
    return undefined;
  });
  const push = (message: UpdatesMessage) =>
    act(() => channels[channels.length - 1].onmessage(message));
  return { channels, push, installCalls };
}

const NAV_LABELS = [
  "Overview",
  "Resources",
  "Installs",
  "Network",
  "Reachability",
  "Alerts",
  "Widgets",
  "Settings",
  "About",
];

function renderSidebar() {
  return render(
    <MemoryRouter>
      <Sidebar />
    </MemoryRouter>,
  );
}

afterEach(() => {
  useUiStore.setState({ sidebarCollapsed: false });
});

describe("Sidebar", () => {
  it("collapsed: every nav link has an accessible name equal to its label", () => {
    useUiStore.setState({ sidebarCollapsed: true });
    renderSidebar();

    for (const label of NAV_LABELS) {
      expect(screen.getByRole("link", { name: label })).toBeInTheDocument();
    }
  });

  it("collapsed: hovering or focusing a nav link shows the tooltip with the entry's label", () => {
    useUiStore.setState({ sidebarCollapsed: true });
    renderSidebar();

    const overviewLink = screen.getByRole("link", { name: "Overview" });
    expect(screen.queryByRole("tooltip")).not.toBeInTheDocument();

    fireEvent.focus(overviewLink);
    expect(screen.getByRole("tooltip")).toHaveTextContent("Overview");
    expect(overviewLink.getAttribute("aria-describedby")).toBe(screen.getByRole("tooltip").id);

    fireEvent.blur(overviewLink);
    expect(screen.queryByRole("tooltip")).not.toBeInTheDocument();

    const resourcesLink = screen.getByRole("link", { name: "Resources" });
    fireEvent.mouseEnter(resourcesLink);
    expect(screen.getByRole("tooltip")).toHaveTextContent("Resources");
  });

  it("expanded: the visible label text is rendered and no tooltip is attached", () => {
    renderSidebar();

    expect(screen.getByText("Overview")).toBeInTheDocument();
    const overviewLink = screen.getByRole("link", { name: "Overview" });

    fireEvent.focus(overviewLink);
    expect(screen.queryByRole("tooltip")).not.toBeInTheDocument();
    expect(overviewLink).not.toHaveAttribute("aria-describedby");
  });
});

describe("Sidebar - update entry", () => {
  it("renders nothing while the update status is unknown (no event yet)", () => {
    mockUpdatesBridge();
    renderSidebar();

    expect(screen.queryByText(/Update to v/)).not.toBeInTheDocument();
  });

  it("renders nothing when there is no known newer release", async () => {
    const bridge = mockUpdatesBridge();
    renderSidebar();
    await waitFor(() => expect(bridge.channels).toHaveLength(1));

    bridge.push({ kind: "event", source: "agent", data: { Status: makeStatus({ latest: null }) } });
    expect(screen.queryByText(/Update to v/)).not.toBeInTheDocument();
  });

  it("renders nothing when the latest release equals the running version", async () => {
    const bridge = mockUpdatesBridge();
    renderSidebar();

    await waitFor(() => expect(bridge.channels).toHaveLength(1));

    bridge.push({
      kind: "event",
      source: "agent",
      data: {
        Status: makeStatus({
          current: "1.0.0",
          latest: {
            version: "1.0.0",
            pub_date_unix_ms: null,
            notes: "",
            update_available: false,
            release_page_url: "https://example.invalid/1.0.0",
            asset: null,
          },
        }),
      },
    });
    expect(screen.queryByText(/Update to v/)).not.toBeInTheDocument();
  });

  it("renders nothing when the latest release is older than the running version", async () => {
    const bridge = mockUpdatesBridge();
    renderSidebar();

    await waitFor(() => expect(bridge.channels).toHaveLength(1));

    bridge.push({
      kind: "event",
      source: "agent",
      data: {
        Status: makeStatus({
          current: "2.0.0",
          latest: {
            version: "1.0.0",
            pub_date_unix_ms: null,
            notes: "",
            update_available: false,
            release_page_url: "https://example.invalid/1.0.0",
            asset: null,
          },
        }),
      },
    });
    expect(screen.queryByText(/Update to v/)).not.toBeInTheDocument();
  });

  it('renders "Update to v1.2.3" when a newer release is known', async () => {
    const bridge = mockUpdatesBridge();
    renderSidebar();

    await waitFor(() => expect(bridge.channels).toHaveLength(1));

    bridge.push({
      kind: "event",
      source: "agent",
      data: {
        Status: makeStatus({
          latest: {
            version: "1.2.3",
            pub_date_unix_ms: null,
            notes: "",
            update_available: true,
            release_page_url: "https://example.invalid/1.2.3",
            asset: null,
          },
        }),
      },
    });
    expect(await screen.findByRole("button", { name: "Update to v1.2.3" })).toBeInTheDocument();
  });

  it("shows an indeterminate progress state while downloading", async () => {
    const bridge = mockUpdatesBridge();
    renderSidebar();

    await waitFor(() => expect(bridge.channels).toHaveLength(1));

    bridge.push({
      kind: "event",
      source: "agent",
      data: {
        Status: makeStatus({
          latest: {
            version: "1.2.3",
            pub_date_unix_ms: null,
            notes: "",
            update_available: true,
            release_page_url: "https://example.invalid/1.2.3",
            asset: null,
          },
          install: { Downloading: { version: "1.2.3" } },
        }),
      },
    });
    expect(await screen.findByText("Downloading v1.2.3...")).toBeInTheDocument();
    expect(screen.getByLabelText("Downloading update")).toBeInTheDocument();
  });

  it("shows the installing state", async () => {
    const bridge = mockUpdatesBridge();
    renderSidebar();

    await waitFor(() => expect(bridge.channels).toHaveLength(1));

    bridge.push({
      kind: "event",
      source: "agent",
      data: {
        Status: makeStatus({
          latest: {
            version: "1.2.3",
            pub_date_unix_ms: null,
            notes: "",
            update_available: true,
            release_page_url: "https://example.invalid/1.2.3",
            asset: null,
          },
          install: { Installing: { version: "1.2.3" } },
        }),
      },
    });
    expect(await screen.findByText("Installing v1.2.3...")).toBeInTheDocument();
  });

  it("shows a failure message with a retry button", async () => {
    const bridge = mockUpdatesBridge();
    renderSidebar();

    await waitFor(() => expect(bridge.channels).toHaveLength(1));

    bridge.push({
      kind: "event",
      source: "agent",
      data: {
        Status: makeStatus({
          latest: {
            version: "1.2.3",
            pub_date_unix_ms: null,
            notes: "",
            update_available: true,
            release_page_url: "https://example.invalid/1.2.3",
            asset: null,
          },
          install: { Failed: { version: "1.2.3", reason: "signature check failed" } },
        }),
      },
    });
    expect(
      await screen.findByText("Update to v1.2.3 failed: signature check failed"),
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Retry" })).toBeInTheDocument();
  });

  it("sends the Install command for the known newer version when clicked", async () => {
    const bridge = mockUpdatesBridge();
    renderSidebar();

    await waitFor(() => expect(bridge.channels).toHaveLength(1));

    bridge.push({
      kind: "event",
      source: "agent",
      data: {
        Status: makeStatus({
          latest: {
            version: "1.2.3",
            pub_date_unix_ms: null,
            notes: "",
            update_available: true,
            release_page_url: "https://example.invalid/1.2.3",
            asset: null,
          },
        }),
      },
    });
    fireEvent.click(await screen.findByRole("button", { name: "Update to v1.2.3" }));

    await waitFor(() => expect(bridge.installCalls).toEqual(["1.2.3"]));
  });

  it("surfaces the agent's Install refusal as elevation guidance instead of failing silently", async () => {
    const bridge = mockUpdatesBridge({ denyInstall: true });
    renderSidebar();

    await waitFor(() => expect(bridge.channels).toHaveLength(1));

    bridge.push({
      kind: "event",
      source: "agent",
      data: {
        Status: makeStatus({
          latest: {
            version: "1.2.3",
            pub_date_unix_ms: null,
            notes: "",
            update_available: true,
            release_page_url: "https://example.invalid/1.2.3",
            asset: null,
          },
        }),
      },
    });
    fireEvent.click(await screen.findByRole("button", { name: "Update to v1.2.3" }));

    expect(
      await screen.findByText(/this operation requires an elevated administrator token/),
    ).toBeInTheDocument();
  });
});
