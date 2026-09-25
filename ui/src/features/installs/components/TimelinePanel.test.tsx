import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen } from "@testing-library/react";
import { mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { describe, expect, it, vi } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { ThemeProvider } from "../../../design";
import { TimelinePanel } from "./TimelinePanel";
import type { TimeRangeSelection } from "./TimelineChart";

type InstallsCapabilities = generated.installs.InstallsCapabilities;
type PackageRecord = generated.installs.PackageRecord;

/**
 * `TimelinePanel`'s brush-filtering wiring (plan step 3) is exercised
 * against a stubbed `TimelineChart` rather than a real uPlot drag - jsdom
 * has no canvas/layout to simulate a pixel-accurate drag against, and this
 * still proves the same contract a real brush uses: `onSelectionChange`
 * narrows (and, passed `null`, clears) the rendered event list.
 */
vi.mock("./TimelineChart", () => ({
  TimelineChart: ({
    onSelectionChange,
  }: {
    onSelectionChange: (selection: TimeRangeSelection | null) => void;
  }) => (
    <div>
      <button
        onClick={() =>
          onSelectionChange({ start_unix_ms: Date.now() - 2_000, end_unix_ms: Date.now() })
        }
      >
        brush recent
      </button>
      <button onClick={() => onSelectionChange(null)}>clear selection</button>
    </div>
  ),
}));

const NOW = Date.now();
const RECENT_TS = NOW - 1_000;
const OLD_TS = NOW - 5 * 24 * 60 * 60 * 1000;

const CAPABILITIES: InstallsCapabilities = {
  sources: [],
  other_users_visible: false,
  reliability_available: false,
};

function pkg(name: string): PackageRecord {
  return {
    key: name,
    name,
    version: "1.0.0",
    publisher: "Acme",
    source: "Dpkg",
    attributions: [],
    scope: "System",
    install_location: null,
    installed_at_unix_ms: null,
    managed: true,
    hidden: false,
    app_identity_id: null,
    extra: {},
    size_bytes: null,
    last_updated_unix_ms: null,
  };
}

function renderPanel() {
  mockIPC((cmd, args) => {
    if (cmd !== "pillar_request") return undefined;
    const command = (args as { command: unknown }).command;
    if (command === undefined) return undefined;
    if (typeof command === "object" && command !== null && "Read" in command) {
      const read = (command as { Read: unknown }).Read;
      if (read === "Capabilities") {
        return { status: "ok", source: "agent", data: { Capabilities: CAPABILITIES } };
      }
      if (typeof read === "object" && read !== null && "Events" in read) {
        return {
          status: "ok",
          source: "agent",
          data: {
            Events: [
              {
                package: pkg("RecentPkg"),
                kind: "Installed",
                ts_unix_ms: RECENT_TS,
                precision: "Exact",
                detected_by: "Dpkg",
              },
              {
                package: pkg("OldPkg"),
                kind: "Installed",
                ts_unix_ms: OLD_TS,
                precision: "Exact",
                detected_by: "Dpkg",
              },
            ],
          },
        };
      }
    }
    return undefined;
  });

  const client = new QueryClient();
  const Wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>
      <ThemeProvider>{children}</ThemeProvider>
    </QueryClientProvider>
  );
  return render(<TimelinePanel capabilities={CAPABILITIES} />, { wrapper: Wrapper });
}

describe("TimelinePanel loading state", () => {
  it("shows a chart/list-shaped skeleton, not bare loading text, while install events are still loading", () => {
    // Never resolves for the life of this test, so `events.data` stays
    // `null` with no error - the loading branch (14-12).
    mockIPC(() => new Promise(() => {}));

    const client = new QueryClient();
    const Wrapper = ({ children }: { children: ReactNode }) => (
      <QueryClientProvider client={client}>
        <ThemeProvider>{children}</ThemeProvider>
      </QueryClientProvider>
    );
    render(<TimelinePanel capabilities={CAPABILITIES} />, { wrapper: Wrapper });

    expect(screen.getByLabelText("Loading install events")).toBeInTheDocument();
    expect(screen.queryByText("Loading install events...")).not.toBeInTheDocument();
    expect(screen.queryByText("brush recent")).not.toBeInTheDocument();
  });
});

describe("TimelinePanel brush filtering", () => {
  it("shows every event before any brush selection", async () => {
    renderPanel();
    expect(await screen.findByText("RecentPkg")).toBeInTheDocument();
    expect(screen.getByText("OldPkg")).toBeInTheDocument();
  });

  it("narrows the event list to the brushed range", async () => {
    renderPanel();
    await screen.findByText("OldPkg");

    fireEvent.click(screen.getByText("brush recent"));

    expect(screen.getByText("RecentPkg")).toBeInTheDocument();
    expect(screen.queryByText("OldPkg")).not.toBeInTheDocument();
  });

  it("restores the full list when the selection is cleared", async () => {
    renderPanel();
    await screen.findByText("OldPkg");

    fireEvent.click(screen.getByText("brush recent"));
    expect(screen.queryByText("OldPkg")).not.toBeInTheDocument();

    fireEvent.click(screen.getByText("clear selection"));
    expect(await screen.findByText("OldPkg")).toBeInTheDocument();
    expect(screen.getByText("RecentPkg")).toBeInTheDocument();
  });
});
